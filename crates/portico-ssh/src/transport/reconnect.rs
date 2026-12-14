//! Bounded SSH reconnect policy (plan item 6.1).
//!
//! Pure scheduling logic: no sockets, no timers, no tokio. The caller owns the
//! clock and the transport; this module only answers "may another attempt
//! happen, and how long should the user wait first". The schedule is
//! deterministic (exponential backoff without jitter) so tests and logs are
//! reproducible.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

/// Why a reconnect policy could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyError {
    /// `max_attempts` was zero, i.e. reconnect was forbidden.
    NoAttempts,
    /// `base_delay_ms` was zero, which would spin without a pause.
    ZeroDelay,
    /// `max_delay_ms` is smaller than `base_delay_ms`.
    DelayOrder,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::NoAttempts => "max_attempts must be at least 1",
            Self::ZeroDelay => "base_delay_ms must be at least 1",
            Self::DelayOrder => "max_delay_ms must not be below base_delay_ms",
        };
        f.write_str(text)
    }
}

impl std::error::Error for PolicyError {}

/// Limits for automatic reconnection of one pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub max_attempts: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay_ms: 500,
            max_delay_ms: 8_000,
        }
    }
}

impl ReconnectPolicy {
    /// Validates and builds a policy.
    pub fn new(
        max_attempts: u32,
        base_delay_ms: u64,
        max_delay_ms: u64,
    ) -> Result<Self, PolicyError> {
        if max_attempts == 0 {
            return Err(PolicyError::NoAttempts);
        }
        if base_delay_ms == 0 {
            return Err(PolicyError::ZeroDelay);
        }
        if max_delay_ms < base_delay_ms {
            return Err(PolicyError::DelayOrder);
        }
        Ok(Self {
            max_attempts,
            base_delay_ms,
            max_delay_ms,
        })
    }

    /// Delay before attempt number `n` (1-based), capped by `max_delay_ms`.
    fn delay_before(&self, n: u32) -> u64 {
        let mut delay = self.base_delay_ms;
        let mut step = 1;
        while step < n {
            delay = delay.saturating_mul(2).min(self.max_delay_ms);
            if delay >= self.max_delay_ms {
                return self.max_delay_ms;
            }
            step += 1;
        }
        delay.min(self.max_delay_ms)
    }
}

/// Reconnect attempts for a single session, with cancellation.
#[derive(Debug, Clone)]
pub struct Attempts {
    policy: ReconnectPolicy,
    made: u32,
    cancelled: bool,
}

impl Attempts {
    pub fn new(policy: ReconnectPolicy) -> Self {
        Self {
            policy,
            made: 0,
            cancelled: false,
        }
    }

    /// Returns the wait before the next attempt and counts that attempt.
    ///
    /// `None` once the attempts are exhausted or the tracker was cancelled.
    pub fn next_delay(&mut self) -> Option<Duration> {
        if self.cancelled || self.made >= self.policy.max_attempts {
            return None;
        }
        self.made += 1;
        Some(Duration::from_millis(self.policy.delay_before(self.made)))
    }

    /// Forbids any further attempt. Attempts already made stay counted.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Starts over: clears both the counter and the cancellation.
    pub fn reset(&mut self) {
        self.made = 0;
        self.cancelled = false;
    }

    /// A successful connection ends the failure streak: the next failure waits
    /// `base_delay_ms` again. Cancellation, if any, stays in force.
    pub fn record_success(&mut self) {
        self.made = 0;
    }

    pub fn attempts_made(&self) -> u32 {
        self.made
    }

    pub fn remaining(&self) -> u32 {
        if self.cancelled {
            0
        } else {
            self.policy.max_attempts.saturating_sub(self.made)
        }
    }
}

/// Cloneable handle that stops a reconnect sequence from anywhere — the UI
/// thread, a cancelled command — without touching the socket.
// The session command path calls this next; the loopback reconnect test already
// drives it against a real peer.
#[allow(dead_code)]
#[derive(Clone)]
pub struct CancelToken {
    signal: Arc<watch::Sender<bool>>,
}

#[allow(dead_code)]
impl CancelToken {
    pub fn new() -> Self {
        Self {
            signal: Arc::new(watch::channel(false).0),
        }
    }

    /// Asks every waiter to stop. Later calls change nothing.
    pub fn cancel(&self) {
        self.signal.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.signal.borrow()
    }

    /// Resolves once the token is cancelled, immediately if it already was.
    ///
    /// A `watch` channel is used on purpose: with a bare `Notify` a cancel that
    /// lands between the flag check and the first poll would be lost and the
    /// waiter would hang until the next event.
    pub fn cancelled(&self) -> impl std::future::Future<Output = ()> {
        let mut receiver = self.signal.subscribe();
        async move {
            let _ = receiver.wait_for(|cancelled| *cancelled).await;
        }
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// How one reconnect sequence ended.
#[allow(dead_code)]
#[derive(Debug)]
pub enum Outcome<T> {
    Connected(T),
    Exhausted,
    Cancelled,
}

/// Drives one session's reconnect sequence with real timers.
#[allow(dead_code)]
pub struct Supervisor {
    attempt: Attempts,
    token: CancelToken,
}

#[allow(dead_code)]
impl Supervisor {
    pub fn new(policy: ReconnectPolicy) -> Self {
        Self {
            attempt: Attempts::new(policy),
            token: CancelToken::new(),
        }
    }

    /// A handle the caller keeps to stop the sequence.
    pub fn token(&self) -> CancelToken {
        self.token.clone()
    }

    /// Waits with real tokio timers, calls `connect` at most `max_attempts`
    /// times and reports each planned wait through `report(attempt, delay)`
    /// before the wait starts.
    ///
    /// The connector owns the whole attempt — probe, handshake, login — so a
    /// failed step never falls through to a weaker one. Its error type is left
    /// to the caller on purpose: the supervisor only decides whether another
    /// attempt is allowed, and the caller keeps the last real error to report.
    pub async fn run<F, Fut, T, E, R>(&mut self, mut connect: F, mut report: R) -> Outcome<T>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
        R: FnMut(u32, Duration),
    {
        if self.token.is_cancelled() {
            return Outcome::Cancelled;
        }
        loop {
            let Some(delay) = self.attempt.next_delay() else {
                return Outcome::Exhausted;
            };
            report(self.attempt.attempts_made(), delay);
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = self.token.cancelled() => return Outcome::Cancelled,
            }
            if self.token.is_cancelled() {
                return Outcome::Cancelled;
            }
            match connect().await {
                Ok(value) => {
                    self.attempt.record_success();
                    return Outcome::Connected(value);
                }
                Err(_) => continue,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Attempts, CancelToken, Outcome, PolicyError, ReconnectPolicy, Supervisor};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    /// The policy decides retries; the error itself only has to be one of ours.
    fn failed() -> crate::Error {
        crate::Error::Timeout("reconnect test")
    }

    fn policy(max_attempts: u32) -> ReconnectPolicy {
        ReconnectPolicy::new(max_attempts, 500, 8_000).expect("valid policy")
    }

    fn delays(attempts: &mut Attempts) -> Vec<u64> {
        let mut out = Vec::new();
        while let Some(delay) = attempts.next_delay() {
            out.push(delay.as_millis() as u64);
        }
        out
    }

    #[test]
    fn backoff_doubles_then_stops() {
        let mut attempts = Attempts::new(policy(3));
        assert_eq!(delays(&mut attempts), vec![500, 1_000, 2_000]);
        assert_eq!(attempts.next_delay(), None);
        assert_eq!(attempts.attempts_made(), 3);
        assert_eq!(attempts.remaining(), 0);
    }

    #[test]
    fn max_delay_caps_the_growth() {
        let mut attempts =
            Attempts::new(ReconnectPolicy::new(4, 500, 1_200).expect("valid policy"));
        assert_eq!(delays(&mut attempts), vec![500, 1_000, 1_200, 1_200]);
    }

    #[test]
    fn huge_attempt_budget_does_not_overflow() {
        let mut attempts =
            Attempts::new(ReconnectPolicy::new(u32::MAX, 500, 8_000).expect("valid policy"));
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(500)));
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(1_000)));
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(2_000)));
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(4_000)));
        for _ in 0..200 {
            assert_eq!(attempts.next_delay(), Some(Duration::from_millis(8_000)));
        }
        assert_eq!(attempts.attempts_made(), 204);
    }

    #[test]
    fn cancel_blocks_and_keeps_counter() {
        let mut attempts = Attempts::new(policy(3));
        assert!(attempts.next_delay().is_some());
        attempts.cancel();
        assert_eq!(attempts.next_delay(), None);
        assert!(attempts.is_cancelled());
        assert_eq!(attempts.attempts_made(), 1);
        assert_eq!(attempts.remaining(), 0);
    }

    #[test]
    fn reset_clears_counter_and_cancel() {
        let mut attempts = Attempts::new(policy(2));
        assert!(attempts.next_delay().is_some());
        assert!(attempts.next_delay().is_some());
        assert!(attempts.next_delay().is_none());
        attempts.cancel();
        attempts.reset();
        assert!(!attempts.is_cancelled());
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(500)));
    }

    #[test]
    fn success_restarts_backoff_but_keeps_cancel() {
        let mut attempts = Attempts::new(policy(3));
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(500)));
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(1_000)));
        attempts.record_success();
        assert_eq!(attempts.next_delay(), Some(Duration::from_millis(500)));
        attempts.record_success();
        attempts.cancel();
        attempts.record_success();
        assert_eq!(attempts.next_delay(), None);
    }

    #[test]
    fn invalid_policies_are_rejected() {
        assert_eq!(
            ReconnectPolicy::new(0, 500, 8_000),
            Err(PolicyError::NoAttempts)
        );
        assert_eq!(
            ReconnectPolicy::new(3, 0, 8_000),
            Err(PolicyError::ZeroDelay)
        );
        assert_eq!(
            ReconnectPolicy::new(3, 500, 100),
            Err(PolicyError::DelayOrder)
        );
    }

    #[test]
    fn default_is_bounded_and_short() {
        let policy = ReconnectPolicy::default();
        assert_eq!(policy.max_attempts, 3);
        assert_eq!(policy.base_delay_ms, 500);
        assert_eq!(policy.max_delay_ms, 8_000);
        let mut attempts = Attempts::new(policy);
        assert_eq!(delays(&mut attempts), vec![500, 1_000, 2_000]);
    }

    // ---- the supervisor: real timers and cancellation -----------------------

    #[tokio::test]
    async fn a_foreign_error_type_can_drive_the_supervisor() {
        // The session path in `portico-app` reports `anyhow::Error`; the
        // supervisor must only care whether an attempt succeeded.
        #[derive(Debug)]
        struct Lost;
        let mut supervisor = Supervisor::new(ReconnectPolicy::new(2, 1, 4).expect("policy"));
        let calls = AtomicU32::new(0);
        let outcome: Outcome<u8> = supervisor
            .run(
                || {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    async move { if n == 0 { Err(Lost) } else { Ok(7) } }
                },
                |_, _| {},
            )
            .await;
        match outcome {
            Outcome::Connected(value) => assert_eq!(value, 7),
            other => panic!("expected a connection, got {}", describe(&other)),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn supervisor_retries_twice_then_connects() {
        let mut supervisor = Supervisor::new(ReconnectPolicy::new(3, 1, 8).expect("policy"));
        let calls = AtomicU32::new(0);
        let seen = Mutex::new(Vec::new());
        let outcome = supervisor
            .run(
                || {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if n < 2 {
                            Err(failed())
                        } else {
                            Ok(Some("connected"))
                        }
                    }
                },
                |attempt, delay| {
                    if let Ok(mut log) = seen.lock() {
                        log.push((attempt, delay.as_millis() as u64));
                    }
                },
            )
            .await;
        match outcome {
            Outcome::Connected(value) => assert_eq!(value, Some("connected")),
            other => panic!("expected a connection, got {}", describe(&other)),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let seen = seen.lock().map(|log| log.clone()).unwrap_or_default();
        assert_eq!(seen, vec![(1, 1), (2, 2), (3, 4)]);
    }

    #[tokio::test]
    async fn supervisor_stops_after_the_allowed_attempts() {
        let mut supervisor = Supervisor::new(ReconnectPolicy::new(2, 1, 4).expect("policy"));
        let calls = AtomicU32::new(0);
        let outcome: Outcome<()> = supervisor
            .run(
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Err(failed()) }
                },
                |_, _| {},
            )
            .await;
        assert!(
            matches!(outcome, Outcome::Exhausted),
            "{}",
            describe(&outcome)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancel_during_the_wait_returns_at_once_without_connecting() {
        let mut supervisor =
            Supervisor::new(ReconnectPolicy::new(3, 5_000, 8_000).expect("policy"));
        let token = supervisor.token();
        let calls = AtomicU32::new(0);
        let started = std::time::Instant::now();
        let outcome: Outcome<()> = {
            let run = supervisor.run(
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok::<(), crate::Error>(()) }
                },
                |_, _| {},
            );
            let cancel = async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                token.cancel();
            };
            let (outcome, ()) = tokio::join!(run, cancel);
            outcome
        };
        assert!(
            matches!(outcome, Outcome::Cancelled),
            "{}",
            describe(&outcome)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(
            started.elapsed() < Duration::from_millis(1_000),
            "cancellation waited {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_pre_cancelled_token_never_calls_the_connector() {
        let mut supervisor = Supervisor::new(ReconnectPolicy::new(3, 1, 8).expect("policy"));
        supervisor.token().cancel();
        let calls = AtomicU32::new(0);
        let outcome: Outcome<()> = supervisor
            .run(
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok::<(), crate::Error>(()) }
                },
                |_, _| {},
            )
            .await;
        assert!(
            matches!(outcome, Outcome::Cancelled),
            "{}",
            describe(&outcome)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cancelling_one_supervisor_does_not_stop_another() {
        let mut first = Supervisor::new(ReconnectPolicy::new(3, 5_000, 8_000).expect("policy"));
        let mut second = Supervisor::new(ReconnectPolicy::new(3, 1, 8).expect("policy"));
        let first_token = first.token();
        let (first_outcome, second_outcome) = tokio::join!(
            first.run(|| async { Ok::<u32, crate::Error>(1) }, |_, _| {}),
            async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                first_token.cancel();
                second
                    .run(|| async { Ok::<u32, crate::Error>(2) }, |_, _| {})
                    .await
            },
        );
        assert!(matches!(first_outcome, Outcome::Cancelled));
        match second_outcome {
            Outcome::Connected(value) => assert_eq!(value, 2),
            other => panic!("second supervisor must connect, got {}", describe(&other)),
        }
    }

    #[tokio::test]
    async fn a_success_restarts_the_backoff() {
        let mut supervisor = Supervisor::new(ReconnectPolicy::new(2, 5, 20).expect("policy"));
        let seen = Mutex::new(Vec::new());
        let mut log_delay = |attempt: u32, delay: Duration| {
            if let Ok(mut log) = seen.lock() {
                log.push((attempt, delay.as_millis() as u64));
            }
        };
        let calls = AtomicU32::new(0);
        // fail, then succeed: the success must zero the counter.
        let first: Outcome<()> = supervisor
            .run(
                || {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    async move { if n == 1 { Ok(()) } else { Err(failed()) } }
                },
                &mut log_delay,
            )
            .await;
        assert!(matches!(first, Outcome::Connected(_)));
        // the next failure streak starts again from the base delay.
        let second: Outcome<()> = supervisor
            .run(|| async { Err(failed()) }, &mut log_delay)
            .await;
        assert!(matches!(second, Outcome::Exhausted));
        let seen = seen.lock().map(|log| log.clone()).unwrap_or_default();
        assert_eq!(seen, vec![(1, 5), (2, 10), (1, 5), (2, 10)]);
    }

    #[test]
    fn a_token_can_be_cancelled_from_a_clone() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(!token.is_cancelled());
        clone.cancel();
        assert!(token.is_cancelled());
        assert_eq!(format!("{token:?}"), "CancelToken { cancelled: true }");
    }

    fn describe<T>(outcome: &Outcome<T>) -> &'static str {
        match outcome {
            Outcome::Connected(_) => "Connected",
            Outcome::Exhausted => "Exhausted",
            Outcome::Cancelled => "Cancelled",
        }
    }
}
