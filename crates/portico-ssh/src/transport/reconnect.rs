//! Bounded SSH reconnect policy (plan item 6.1).
//!
//! Pure scheduling logic: no sockets, no timers, no tokio. The caller owns the
//! clock and the transport; this module only answers "may another attempt
//! happen, and how long should the user wait first". The schedule is
//! deterministic (exponential backoff without jitter) so tests and logs are
//! reproducible.

use std::time::Duration;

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

#[cfg(test)]
mod tests {
    use super::{Attempts, PolicyError, ReconnectPolicy};
    use std::time::Duration;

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
}
