//! Rolling transfer-speed estimator for the SFTP two-pane transfer view: the
//! rate over the last few progress samples and the time left for the rest.
//!
//! The estimator never reads a clock itself; the caller passes the elapsed time
//! of each sample, so the arithmetic is deterministic and testable.
/// How many samples the window keeps; the oldest is dropped after that.
const WINDOW: usize = 4;
/// Rolling transfer rate over the last few progress samples.
#[derive(Clone, Debug, Default)]
pub struct Speed {
    /// `(bytes, elapsed_micros)` per retained sample, oldest first.
    samples: Vec<(u64, u64)>,
}
impl Speed {
    /// An estimator with no samples yet.
    pub fn new() -> Self {
        Self {
            samples: Vec::new(),
        }
    }
    /// Add one progress sample: `bytes` transferred during `elapsed`.
    pub fn record(&mut self, bytes: u64, elapsed: std::time::Duration) {
        if self.samples.len() == WINDOW {
            self.samples.remove(0);
        }
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.samples.push((bytes, micros));
    }
    /// Bytes per second over the retained window; `0` when unknown.
    pub fn per_second(&self) -> u64 {
        let (bytes, micros) = self
            .samples
            .iter()
            .fold((0u128, 0u128), |(b, m), &(bytes, micros)| {
                (b + u128::from(bytes), m + u128::from(micros))
            });
        if bytes == 0 || micros == 0 {
            return 0;
        }
        u64::try_from(bytes * 1_000_000 / micros).unwrap_or(u64::MAX)
    }
    /// Estimated time left for `remaining` bytes; `None` when the rate is 0.
    pub fn remaining(&self, remaining: u64) -> Option<std::time::Duration> {
        let rate = self.per_second();
        if rate == 0 {
            return None;
        }
        if remaining == 0 {
            return Some(std::time::Duration::ZERO);
        }
        let micros = u128::from(remaining) * 1_000_000 / u128::from(rate);
        Some(std::time::Duration::from_micros(
            u64::try_from(micros).unwrap_or(u64::MAX),
        ))
    }
    /// Forget every sample, e.g. when the queued file changes.
    pub fn reset(&mut self) {
        self.samples.clear();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn empty_estimator_returns_zero_and_none() {
        let speed = Speed::new();
        assert_eq!(speed.per_second(), 0);
        assert_eq!(speed.remaining(1000), None);
    }

    #[test]
    fn single_sample_computes_rate_and_remaining() {
        let mut speed = Speed::new();
        speed.record(1000, Duration::from_secs(1));
        assert_eq!(speed.per_second(), 1000);
        assert_eq!(speed.remaining(4000), Some(Duration::from_secs(4)));
    }

    #[test]
    fn zero_bytes_gives_zero_rate() {
        let mut speed = Speed::new();
        speed.record(0, Duration::from_secs(1));
        assert_eq!(speed.per_second(), 0);
        assert_eq!(speed.remaining(1), None);
    }

    #[test]
    fn two_samples_average_the_rate() {
        let mut speed = Speed::new();
        speed.record(1000, Duration::from_secs(1));
        speed.record(3000, Duration::from_secs(1));
        assert_eq!(speed.per_second(), 2000);
        assert_eq!(speed.remaining(6000), Some(Duration::from_secs(3)));
    }

    #[test]
    fn zero_elapsed_does_not_panic_and_never_divides_by_zero() {
        let mut speed = Speed::new();
        speed.record(5, Duration::ZERO);
        assert_eq!(speed.per_second(), 0);
        assert_eq!(speed.remaining(1), None);
        // A zero-elapsed sample next to a real one only widens the window.
        speed.record(1000, Duration::from_secs(1));
        assert_eq!(speed.per_second(), 1005);
    }

    #[test]
    fn window_keeps_only_the_last_four_samples() {
        let mut speed = Speed::new();
        for _ in 0..5 {
            speed.record(1000, Duration::from_secs(1));
        }
        assert_eq!(speed.per_second(), 1000);
        assert_eq!(speed.samples.len(), WINDOW);
        let mut second = Speed::new();
        second.record(1_000_000, Duration::from_secs(1));
        for _ in 0..4 {
            second.record(1000, Duration::from_secs(1));
        }
        assert_eq!(second.per_second(), 1000);
        // A distinct last sample shows which samples the window really holds.
        let mut third = Speed::new();
        for _ in 0..4 {
            third.record(1000, Duration::from_secs(1));
        }
        third.record(0, Duration::from_secs(1));
        assert_eq!(third.per_second(), 750);
    }

    #[test]
    fn remaining_zero_with_a_positive_rate_is_zero() {
        let mut speed = Speed::new();
        speed.record(1000, Duration::from_secs(1));
        assert_eq!(speed.remaining(0), Some(Duration::ZERO));
    }

    #[test]
    fn huge_input_does_not_overflow() {
        let mut speed = Speed::new();
        speed.record(u64::MAX, Duration::from_secs(1));
        assert_eq!(speed.per_second(), u64::MAX);
        assert!(speed.remaining(u64::MAX).is_some());
        // The sum of four maximal samples would overflow a `u64` accumulator.
        let mut sum = Speed::new();
        for _ in 0..4 {
            sum.record(u64::MAX, Duration::from_secs(1));
        }
        assert_eq!(sum.per_second(), u64::MAX);
    }

    #[test]
    fn subsecond_sample_computes_bytes_per_second() {
        let mut speed = Speed::new();
        speed.record(500, Duration::from_micros(500));
        assert_eq!(speed.per_second(), 1_000_000);
    }

    #[test]
    fn reset_forgets_every_sample() {
        let mut speed = Speed::new();
        speed.record(1000, Duration::from_secs(1));
        assert_eq!(speed.per_second(), 1000);
        speed.reset();
        assert_eq!(speed.per_second(), 0);
        assert_eq!(speed.remaining(1), None);
    }

    #[test]
    fn very_long_elapsed_gives_zero_rate_instead_of_panicking() {
        let mut speed = Speed::new();
        speed.record(1000, Duration::from_secs(u32::MAX as u64));
        assert_eq!(speed.per_second(), 0);
    }
}
