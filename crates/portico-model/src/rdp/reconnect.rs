//! Bounded automatic reconnect after a lost graphical session.
//!
//! A lost link is retried a small number of times with a growing pause, and each
//! wait is handed back to the caller so the pane can say what is happening. After
//! the budget is spent the session stays offline: a retry loop that keeps trying
//! silently would hide the loss and burn the server's login attempts. Nothing
//! here decides *how* to reconnect — a retry always means a brand-new connection
//! with a fresh certificate check and a fresh login, never a reused socket.
use std::time::{Duration, Instant};

/// Pause before the first retry.
pub const FIRST: Duration = Duration::from_secs(1);
/// The pause doubles but never grows past this.
pub const LIMIT: Duration = Duration::from_secs(30);

/// What the caller should do after the link went away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Wait this long, then reconnect from the first byte.
    Retry { after: Duration },
    /// The automatic budget is spent; only an explicit request may try again.
    GiveUp,
}

/// Automatic retry budget with a growing pause.
///
/// The pause is only ever handed out once per attempt: a second loss reported
/// while the pause is still running returns the remaining time instead of
/// spending an attempt or doubling the wait. A loss reported after the pause has
/// run out means the retry was already in flight, so it costs the next attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    budget: u32,
    used: u32,
    waiting: Option<(Instant, Duration)>,
}

impl Policy {
    /// `budget` is the number of automatic attempts; zero means "never retry on
    /// its own", which still leaves the explicit request working.
    pub fn new(budget: u32) -> Self {
        Self {
            budget,
            used: 0,
            waiting: None,
        }
    }

    /// Pause in front of attempt number `attempt` (zero-based).
    fn pause(attempt: u32) -> Duration {
        let factor = 1u64.checked_shl(attempt).unwrap_or(u64::MAX);
        FIRST
            .saturating_mul(u32::try_from(factor).unwrap_or(u32::MAX))
            .min(LIMIT)
    }

    /// A loss was observed: either wait and retry, or stop.
    pub fn lost(&mut self, now: Instant) -> Decision {
        if let Some((at, pause)) = self.waiting {
            let deadline = at + pause;
            if now < deadline {
                return Decision::Retry {
                    after: deadline - now,
                };
            }
            // The pause is over, so the retry was already in flight and failed.
            self.waiting = None;
        }
        if self.used >= self.budget {
            return Decision::GiveUp;
        }
        let after = Self::pause(self.used);
        self.used += 1;
        self.waiting = Some((now, after));
        Decision::Retry { after }
    }

    /// A session was established again: the budget starts over.
    pub fn settled(&mut self) {
        self.used = 0;
        self.waiting = None;
    }

    /// The user asked for a retry themselves: try now, spend nothing, and do not
    /// forget how many automatic attempts were already made.
    pub fn manual(&mut self) -> Decision {
        self.waiting = None;
        Decision::Retry {
            after: Duration::ZERO,
        }
    }

    /// Automatic attempts already spent since the last established session.
    pub fn attempts(&self) -> u32 {
        self.used
    }

    /// Whether a pause is currently running.
    pub fn waiting(&self) -> bool {
        self.waiting.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn the_first_loss_waits_one_second_and_spends_one_attempt() {
        let mut p = Policy::new(3);
        let now = Instant::now();
        assert_eq!(
            p.lost(now),
            Decision::Retry {
                after: Duration::from_secs(1)
            }
        );
        assert_eq!(p.attempts(), 1);
        assert!(p.waiting());
    }

    #[test]
    fn a_loss_after_the_pause_costs_the_next_attempt() {
        let mut p = Policy::new(3);
        let now = Instant::now();
        let _ = p.lost(now);
        assert_eq!(
            p.lost(at(now, 1_000)),
            Decision::Retry {
                after: Duration::from_secs(2)
            }
        );
        assert_eq!(p.attempts(), 2);
    }

    #[test]
    fn a_second_loss_inside_the_pause_returns_the_remainder_without_doubling() {
        let mut p = Policy::new(3);
        let now = Instant::now();
        let _ = p.lost(now);
        assert_eq!(
            p.lost(at(now, 300)),
            Decision::Retry {
                after: Duration::from_millis(700)
            }
        );
        assert_eq!(
            p.attempts(),
            1,
            "a report inside the pause is not an attempt"
        );
        // Repeating it still does not double the wait.
        assert_eq!(
            p.lost(at(now, 900)),
            Decision::Retry {
                after: Duration::from_millis(100)
            }
        );
        assert_eq!(p.attempts(), 1);
    }

    #[test]
    fn the_pause_doubles_one_two_four_eight_sixteen() {
        let mut p = Policy::new(8);
        let now = Instant::now();
        let mut t = now;
        let mut seen = Vec::new();
        for _ in 0..5 {
            match p.lost(t) {
                Decision::Retry { after } => {
                    seen.push(after.as_secs());
                    t += after;
                }
                Decision::GiveUp => panic!("budget of 8 must not give up at 5"),
            }
        }
        assert_eq!(seen, vec![1, 2, 4, 8, 16]);
    }

    #[test]
    fn the_pause_is_capped_at_thirty_seconds_not_at_powers_of_two() {
        let mut p = Policy::new(10);
        let now = Instant::now();
        let mut t = now;
        let mut seen = Vec::new();
        for _ in 0..8 {
            match p.lost(t) {
                Decision::Retry { after } => {
                    seen.push(after.as_secs());
                    t += after;
                }
                Decision::GiveUp => panic!("budget of 10 must not give up at 8"),
            }
        }
        assert_eq!(seen, vec![1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn the_budget_is_a_hard_limit() {
        let mut p = Policy::new(2);
        let now = Instant::now();
        let _ = p.lost(now);
        let _ = p.lost(at(now, 1_000));
        assert_eq!(p.lost(at(now, 3_000)), Decision::GiveUp);
        assert_eq!(p.attempts(), 2);
    }

    #[test]
    fn give_up_stays_after_any_amount_of_time() {
        let mut p = Policy::new(1);
        let now = Instant::now();
        let _ = p.lost(now);
        assert_eq!(p.lost(at(now, 1_000)), Decision::GiveUp);
        assert_eq!(p.lost(at(now, 60 * 60 * 1_000)), Decision::GiveUp);
    }

    #[test]
    fn zero_budget_never_retries_on_its_own() {
        let mut p = Policy::new(0);
        let now = Instant::now();
        assert_eq!(p.lost(now), Decision::GiveUp);
        assert_eq!(p.attempts(), 0);
        assert!(!p.waiting());
    }

    #[test]
    fn an_established_session_starts_the_budget_over() {
        let mut p = Policy::new(3);
        let now = Instant::now();
        let _ = p.lost(now);
        let _ = p.lost(at(now, 1_000));
        p.settled();
        assert_eq!(p.attempts(), 0);
        assert!(!p.waiting());
        assert_eq!(
            p.lost(at(now, 1_500)),
            Decision::Retry {
                after: Duration::from_secs(1)
            }
        );
    }

    #[test]
    fn settling_after_give_up_restores_the_budget() {
        let mut p = Policy::new(1);
        let now = Instant::now();
        let _ = p.lost(now);
        assert_eq!(p.lost(at(now, 1_000)), Decision::GiveUp);
        p.settled();
        assert_eq!(
            p.lost(at(now, 2_000)),
            Decision::Retry {
                after: Duration::from_secs(1)
            }
        );
    }

    #[test]
    fn a_manual_retry_is_immediate_and_spends_no_budget() {
        let mut p = Policy::new(3);
        let now = Instant::now();
        let _ = p.lost(now);
        assert_eq!(
            p.manual(),
            Decision::Retry {
                after: Duration::ZERO
            }
        );
        assert_eq!(
            p.attempts(),
            1,
            "an explicit request is not an automatic attempt"
        );
        assert!(!p.waiting());
    }

    #[test]
    fn a_manual_retry_does_not_reset_the_automatic_counter() {
        let mut p = Policy::new(2);
        let now = Instant::now();
        let _ = p.lost(now);
        let _ = p.manual();
        // The next automatic loss spends the second attempt, not the first.
        assert_eq!(
            p.lost(at(now, 5)),
            Decision::Retry {
                after: Duration::from_secs(2)
            }
        );
        assert_eq!(p.attempts(), 2);
        assert_eq!(p.lost(at(now, 10_000)), Decision::GiveUp);
    }

    #[test]
    fn a_manual_retry_is_allowed_even_after_give_up() {
        let mut p = Policy::new(1);
        let now = Instant::now();
        let _ = p.lost(now);
        assert_eq!(p.lost(at(now, 1_000)), Decision::GiveUp);
        assert_eq!(
            p.manual(),
            Decision::Retry {
                after: Duration::ZERO
            }
        );
        // And the automatic budget is still spent: no silent extra attempt.
        assert_eq!(p.lost(at(now, 1_001)), Decision::GiveUp);
    }

    #[test]
    fn a_loss_exactly_at_the_deadline_is_the_next_attempt_not_a_zero_wait() {
        let mut p = Policy::new(3);
        let now = Instant::now();
        let _ = p.lost(now);
        assert_eq!(
            p.lost(at(now, 1_000)),
            Decision::Retry {
                after: Duration::from_secs(2)
            }
        );
        assert_eq!(p.attempts(), 2);
    }

    #[test]
    fn the_pause_saturates_instead_of_overflowing_on_a_huge_budget() {
        assert_eq!(Policy::pause(0), Duration::from_secs(1));
        assert_eq!(Policy::pause(4), Duration::from_secs(16));
        assert_eq!(Policy::pause(5), LIMIT);
        assert_eq!(Policy::pause(63), LIMIT);
        assert_eq!(Policy::pause(u32::MAX), LIMIT);
    }
}
