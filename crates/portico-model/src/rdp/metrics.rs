//! Frame rate and input latency measured from real events, never estimated.
//!
//! A frame here is one published desktop update: the decoder produced a picture
//! whose RGB channels differ from the previous one. Repeated or identical frames
//! are not counted, so the numbers cannot be inflated by a server that resends
//! the same picture.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Only events inside this window take part in the rate.
pub const WINDOW: Duration = Duration::from_secs(2);
/// A rate is reported only after the kept events span at least this long.
pub const SETTLE: Duration = Duration::from_secs(1);
/// And only when at least this many frames were seen: two points are not a rate.
pub const MIN_FRAMES: usize = 4;
/// How many latency samples the median is taken from.
pub const LATENCY_SAMPLES: usize = 8;
/// A frame that arrives later than this is not an answer to the input.
pub const LATENCY_LIMIT: Duration = Duration::from_secs(2);

/// What the last measurement can prove. `None` means "not measured", not zero.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    /// Frames per second over the observed span; `None` until the span is real.
    pub fps: Option<f32>,
    /// Median milliseconds from the latest input to the next frame.
    pub latency_ms: Option<u32>,
    /// Published frames since the session started; always a real count.
    pub frames: u64,
}

impl Reading {
    pub fn measured(&self) -> bool {
        self.fps.is_some() || self.latency_ms.is_some()
    }
}

/// Accumulates frame and input timestamps. Nothing is fabricated: every number
/// it can report comes from an event that actually happened.
#[derive(Debug, Default)]
pub struct Meter {
    frames: u64,
    times: VecDeque<Instant>,
    pending: Option<Instant>,
    latencies: VecDeque<u32>,
}

impl Meter {
    pub fn new() -> Self {
        Self::default()
    }

    /// One published frame. Callers pass `Instant::now()` when they published it.
    pub fn frame(&mut self, at: Instant) {
        self.frames += 1;
        self.times.push_back(at);
        self.expire(at);
        if let Some(sent) = self.pending.take() {
            let elapsed = at.saturating_duration_since(sent);
            if elapsed <= LATENCY_LIMIT {
                self.latencies
                    .push_back(u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX));
                while self.latencies.len() > LATENCY_SAMPLES {
                    self.latencies.pop_front();
                }
            }
        }
    }

    /// One input event that reached the socket. Only the latest one waits for a
    /// frame: an earlier input is not answered by a frame that follows a later one.
    pub fn input(&mut self, at: Instant) {
        self.pending = Some(at);
    }

    fn expire(&mut self, at: Instant) {
        while self
            .times
            .front()
            .is_some_and(|first| at.saturating_duration_since(*first) > WINDOW)
        {
            self.times.pop_front();
        }
    }

    /// Advance the rate window on a timer tick, even during a static desktop.
    pub fn reading_at(&mut self, at: Instant) -> Reading {
        self.expire(at);
        self.reading()
    }

    /// Snapshot as of the last frame or timer tick, without advancing time.
    pub fn reading(&self) -> Reading {
        let span = match (self.times.front(), self.times.back()) {
            (Some(first), Some(last)) => last.saturating_duration_since(*first),
            _ => Duration::ZERO,
        };
        let fps = (self.times.len() >= MIN_FRAMES && span >= SETTLE).then(|| {
            // The span is measured between the first and the last kept frame, so
            // the intervals between them are what the rate describes.
            let intervals = u32::try_from(self.times.len() - 1).unwrap_or(u32::MAX);
            intervals as f32 / span.as_secs_f32()
        });
        let latency_ms = self.median();
        Reading {
            fps,
            latency_ms,
            frames: self.frames,
        }
    }

    fn median(&self) -> Option<u32> {
        if self.latencies.is_empty() {
            return None;
        }
        let mut sorted: Vec<u32> = self.latencies.iter().copied().collect();
        sorted.sort_unstable();
        let mid = sorted.len() / 2;
        Some(if sorted.len().is_multiple_of(2) {
            sorted[mid - 1].midpoint(sorted[mid])
        } else {
            sorted[mid]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[test]
    fn nothing_is_reported_before_the_first_frame() {
        let meter = Meter::new();
        assert_eq!(
            meter.reading(),
            Reading {
                fps: None,
                latency_ms: None,
                frames: 0
            }
        );
        assert!(!meter.reading().measured());
    }

    #[test]
    fn a_short_burst_is_not_a_rate() {
        let mut meter = Meter::new();
        for ms in [0, 10, 20, 30] {
            meter.frame(t(ms));
        }
        // Four frames in 30 ms cannot prove one second of behaviour.
        assert_eq!(meter.reading().fps, None);
        assert_eq!(meter.reading().frames, 4);
    }

    #[test]
    fn a_settled_window_reports_the_measured_rate() {
        let mut meter = Meter::new();
        for step in 0..=10u64 {
            meter.frame(t(step * 100));
        }
        let fps = meter.reading().fps.unwrap();
        // 10 intervals over 1000 ms is 10 frames per second.
        assert!((fps - 10.0).abs() < 0.01, "{fps}");
    }

    #[test]
    fn polling_expires_only_frames_outside_the_inclusive_window() {
        let mut meter = Meter::new();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for ms in [0, 500, 1000, 1500] {
            meter.frame(at(ms));
        }
        assert_eq!(meter.reading_at(at(2000)).fps, Some(2.0));
        assert_eq!(meter.reading_at(at(2001)).fps, None);
        assert_eq!(meter.times.len(), 3);
        assert_eq!(meter.reading_at(at(3501)).frames, 4);
        assert!(meter.times.is_empty());
    }

    #[test]
    fn frames_older_than_the_window_stop_counting() {
        let mut meter = Meter::new();
        for step in 0..=10u64 {
            meter.frame(t(step * 100));
        }
        for step in 0..=10u64 {
            meter.frame(t(1500 + step * 100));
        }
        let reading = meter.reading();
        // Only the last 2 s are kept: 11 recent frames, older ones dropped.
        assert_eq!(reading.frames, 22);
        assert!(reading.fps.unwrap() <= 10.5, "{:?}", reading.fps);
    }

    #[test]
    fn one_input_is_answered_by_one_frame_only() {
        let mut meter = Meter::new();
        meter.input(t(0));
        meter.frame(t(40));
        meter.frame(t(140));
        assert_eq!(meter.reading().latency_ms, Some(40));
        // The second frame did not answer the same input again; one sample only.
        assert_eq!(meter.latencies.len(), 1);
    }

    #[test]
    fn the_latest_input_wins_when_several_arrive_before_a_frame() {
        let mut meter = Meter::new();
        meter.input(t(0));
        meter.input(t(50));
        meter.frame(t(80));
        assert_eq!(meter.reading().latency_ms, Some(30));
    }

    #[test]
    fn a_frame_after_the_limit_is_not_counted_as_latency() {
        let mut meter = Meter::new();
        meter.input(t(0));
        meter.frame(t(5_000));
        let reading = meter.reading();
        assert_eq!(reading.latency_ms, None);
        assert_eq!(reading.frames, 1);
    }

    #[test]
    fn latency_median_uses_both_middle_samples() {
        let mut meter = Meter::new();
        let start = Instant::now();
        for (i, ms) in [9, 1, 4, 7, 2, 8, 3, 6].into_iter().enumerate() {
            let at = start + Duration::from_secs(i as u64);
            meter.input(at);
            meter.frame(at + Duration::from_millis(ms));
            assert_eq!(
                meter.reading().latency_ms,
                Some([9, 5, 4, 5, 4, 5, 4, 5][i])
            );
        }
        meter.latencies = [u32::MAX, u32::MAX - 1].into();
        assert_eq!(meter.reading().latency_ms, Some(u32::MAX - 1));
    }

    #[test]
    fn the_median_ignores_a_single_outlier() {
        let mut meter = Meter::new();
        for (i, ms) in [10u64, 12, 11, 900, 13].into_iter().enumerate() {
            meter.input(t(u64::try_from(i).unwrap() * 1_000));
            meter.frame(t(u64::try_from(i).unwrap() * 1_000 + ms));
        }
        assert_eq!(meter.reading().latency_ms, Some(12));
    }

    #[test]
    fn at_most_the_configured_number_of_samples_is_kept() {
        let mut meter = Meter::new();
        for i in 0..(LATENCY_SAMPLES + 4) {
            let base = u64::try_from(i).unwrap() * 1_000;
            meter.input(t(base));
            meter.frame(t(base + 20));
        }
        assert_eq!(meter.latencies.len(), LATENCY_SAMPLES);
        assert_eq!(meter.reading().latency_ms, Some(20));
    }

    #[test]
    fn an_input_without_any_frame_stays_unmeasured() {
        let mut meter = Meter::new();
        meter.input(t(0));
        assert_eq!(meter.reading().latency_ms, None);
        assert_eq!(meter.reading().fps, None);
    }
}
