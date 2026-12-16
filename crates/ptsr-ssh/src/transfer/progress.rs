//! Readout of a running transfer for the pane's transfer row: bytes already on
//! the destination, the announced size, a rolling rate and the time left.
//!
//! The transport reports raw byte offsets; this module decides what the user
//! may be shown and when. It never reads a clock: the caller passes the
//! instant of every observation, so throttling, pause handling and the rate
//! window are deterministic and testable.
use super::speed::Speed;
use std::time::{Duration, Instant};
/// How often a sample may be published. Chunk reports arrive far more often
/// than a row can be repainted, and a busy transfer must not flood the pane.
pub const INTERVAL: Duration = Duration::from_millis(200);
/// Bytes on the destination and the size the server announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}
/// One publishable observation of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferSample {
    pub done: u64,
    pub total: u64,
    pub per_second: u64,
    /// `None` while the rate is unknown or nothing is left.
    pub eta: Option<Duration>,
}
/// Decides which observations become samples. `done` is the file offset that
/// is already written, so a resumed download starts at its verified prefix
/// instead of zero, and bytes re-read to verify that prefix are not counted as
/// new progress.
pub struct Tracker {
    /// Highest offset seen so far; a repeat or a step back is not progress.
    seen: Option<u64>,
    /// A watch notification received during pause is not a displayed sample.
    delivered: Option<u64>,
    /// Offset at the anchor of the current measurement.
    measured: u64,
    total: u64,
    /// When the last sample was published (throttle) and when the current
    /// measurement started (elapsed for the rate window).
    emitted: Option<Instant>,
    anchor: Option<Instant>,
    paused: bool,
    speed: Speed,
}
impl Default for Tracker {
    fn default() -> Self {
        Self::new()
    }
}
impl Tracker {
    pub fn new() -> Self {
        Self {
            seen: None,
            delivered: None,
            measured: 0,
            total: 0,
            emitted: None,
            anchor: None,
            paused: false,
            speed: Speed::new(),
        }
    }
    /// One observation from the transport. `Some` means "publish this".
    pub fn sample(&mut self, done: u64, total: u64, now: Instant) -> Option<TransferSample> {
        // The size is fixed per attempt. Reject stale or contradictory
        // reports. An upload with total=0 may be a real empty file.
        let done = if total == 0 { done } else { done.min(total) };
        self.observe(done, total, now, false)
    }

    fn observe(
        &mut self,
        done: u64,
        total: u64,
        now: Instant,
        finishing: bool,
    ) -> Option<TransferSample> {
        if self.delivered == Some(self.total)
            || self
                .seen
                .is_some_and(|seen| done < seen || self.total != total)
        {
            return None;
        }
        let first = self.seen.is_none();
        self.seen = Some(done);
        self.total = total;
        // Only a successful completion may flush an empty file or a paused
        // offset. Neither supplies a new interval for the speed estimate.
        if finishing && (self.paused || total == 0) {
            self.delivered = Some(done);
            return Some(self.sample_of(done, total));
        }
        if self.paused {
            return None;
        }
        if first {
            self.measured = done;
            self.anchor = Some(now);
            if done == 0 {
                return None;
            }
        }
        if self.delivered.is_some_and(|v| v >= done) || done == 0 {
            return None;
        }
        let complete = total > 0 && done == total;
        if !complete
            && self
                .emitted
                .is_some_and(|last| now.saturating_duration_since(last) < INTERVAL)
        {
            return None;
        }
        self.delivered = Some(done);
        let elapsed = self.anchor.map_or(Duration::ZERO, |anchor| {
            now.saturating_duration_since(anchor)
        });
        if !elapsed.is_zero() && done > self.measured {
            self.speed.record(done - self.measured, elapsed);
        }
        self.measured = done;
        self.anchor = Some(now);
        self.emitted = Some(now);
        Some(self.sample_of(done, total))
    }
    /// Consume the final observation even if no notification reached the UI.
    /// A zero-length transfer has no chunks. Its final offset is still real.
    pub fn finish(&mut self, p: Progress, now: Instant) -> Option<TransferSample> {
        if p.done != p.total {
            return None;
        }
        self.observe(p.done, p.total, now, true)
    }
    /// The user paused the transfer: no sample while paused.
    pub fn pause(&mut self, _now: Instant) {
        self.paused = true;
    }
    /// Resuming drops the bytes that arrived while paused from the rate
    /// window and starts a fresh measurement, so the pause never lowers the
    /// rate the user already saw.
    pub fn resume(&mut self, now: Instant) {
        if !self.paused {
            return;
        }
        self.paused = false;
        self.measured = self.seen.unwrap_or(self.measured);
        self.anchor = Some(now);
        // Hold the throttle for one interval so the row does not flash a
        // sample computed from a single resumed chunk.
        self.emitted = Some(now);
    }
    fn sample_of(&self, done: u64, total: u64) -> TransferSample {
        let rate = self.speed.per_second();
        let left = total.saturating_sub(done);
        TransferSample {
            done,
            total,
            per_second: rate,
            eta: if left == 0 || total == 0 {
                None
            } else {
                self.speed.remaining(left)
            },
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const MS: Duration = Duration::from_millis(1);

    fn at(base: Instant, millis: u64) -> Instant {
        base + MS * u32::try_from(millis).unwrap()
    }

    #[test]
    fn final_offset_during_pause_is_delivered_after_resume_once() {
        let t = Instant::now();
        let mut p = Tracker::new();
        assert!(p.sample(20, 100, t).is_some());
        p.pause(at(t, 15));
        assert_eq!(p.sample(100, 100, at(t, 500)), None);
        p.resume(at(t, 1500));
        let final_sample = p
            .sample(100, 100, at(t, 1501))
            .expect("the final chunk must not disappear during a pause");
        assert_eq!(
            (final_sample.done, final_sample.per_second, final_sample.eta),
            (100, 0, None)
        );
        assert!(p.sample(100, 100, at(t, 1750)).is_none());
    }

    #[test]
    fn first_pause_cannot_turn_a_staged_prefix_into_network_speed() {
        let t = Instant::now();
        let mut p = Tracker::new();
        p.pause(t);
        assert_eq!(p.sample(32768, 65536, at(t, 400)), None);
        p.resume(at(t, 1000));
        let sample = p.sample(65536, 65536, at(t, 1500)).unwrap();
        assert_eq!(sample.per_second, 65536);
    }

    #[test]
    fn final_flush_is_idempotent_for_an_empty_file_or_coalesced_updates() {
        let t = Instant::now();
        for total in [0, 1, 1_048_593, u64::MAX] {
            let mut p = Tracker::new();
            let end = Progress { done: total, total };
            let last = p.finish(end, t).unwrap();
            assert_eq!((last.done, last.total, last.eta), (total, total, None));
            assert!(p.finish(end, t).is_none());
        }
        let mut p = Tracker::new();
        assert!(p.finish(Progress { done: 1, total: 10 }, t).is_none());
        assert!(p.sample(10, 10, t).is_some());
        assert!(
            p.finish(
                Progress {
                    done: 10,
                    total: 10
                },
                t
            )
            .is_none()
        );
    }

    #[test]
    fn final_flush_respects_the_announced_size_and_highest_offset() {
        let t = Instant::now();
        let empty = Progress::default();
        let mut p = Tracker::new();
        assert_eq!(p.sample(0, 8, t), None);
        assert_eq!(p.finish(empty, t), None);
        assert_eq!(p.finish(Progress { done: 8, total: 8 }, t).unwrap().done, 8);
        let mut p = Tracker::new();
        p.pause(t);
        assert_eq!(p.sample(3, 0, t), None);
        assert_eq!(p.finish(empty, t), None);
        p.resume(t);
        assert_eq!(p.sample(3, 0, at(t, 250)).unwrap().done, 3);
    }

    #[test]
    fn final_flush_empty_cannot_be_followed_by_nonempty_progress() {
        let t = Instant::now();
        let mut p = Tracker::new();
        p.pause(t);
        assert_eq!(p.finish(Progress::default(), t).unwrap().done, 0);
        p.resume(t);
        assert_eq!(p.sample(8, 8, t), None);
        assert_eq!(p.sample(8, 0, at(t, 500)), None);
        assert_eq!(p.finish(Progress::default(), t), None);
    }

    #[test]
    fn final_flush_while_paused_keeps_the_last_active_speed() {
        let t = Instant::now();
        let mut p = Tracker::new();
        p.sample(100, 400, t);
        let active = p.sample(200, 400, at(t, 250)).unwrap();
        assert_eq!(active.per_second, 400);
        p.pause(at(t, 300));
        assert_eq!(p.sample(400, 400, at(t, 500)), None);
        assert_eq!(
            p.finish(
                Progress {
                    done: 300,
                    total: 300
                },
                at(t, 900)
            ),
            None
        );
        let end = Progress {
            done: 400,
            total: 400,
        };
        let last = p.finish(end, at(t, 5000)).unwrap();
        assert_eq!(
            (last.done, last.total, last.per_second, last.eta),
            (400, 400, active.per_second, None)
        );
        assert!(p.paused);
        assert_eq!(p.finish(end, at(t, 5100)), None);
        p.resume(at(t, 5200));
        assert_eq!(p.sample(400, 400, at(t, 5300)), None);
    }

    #[test]
    fn zero_offset_publishes_nothing() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert_eq!(tracker.sample(0, 1000, base), None);
        // The first real byte publishes at once, without waiting an interval.
        let sample = tracker.sample(64, 1000, base).expect("first byte");
        assert_eq!((sample.done, sample.total), (64, 1000));
        assert_eq!(sample.per_second, 0);
        assert_eq!(sample.eta, None);
    }

    #[test]
    fn samples_are_throttled_but_the_next_one_averages_the_gap() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert!(tracker.sample(1000, 10_000, base).is_some());
        assert_eq!(tracker.sample(2000, 10_000, at(base, 50)), None);
        assert_eq!(tracker.sample(3000, 10_000, at(base, 100)), None);
        let sample = tracker
            .sample(5000, 10_000, at(base, 250))
            .expect("emitted");
        // 4000 bytes over 250 ms of wall time, not 1500 over a 50 ms window.
        assert_eq!(sample.per_second, 16_000);
    }

    #[test]
    fn repeated_or_lower_offsets_are_not_progress() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert!(tracker.sample(100, 1000, base).is_some());
        assert_eq!(tracker.sample(100, 1000, at(base, 500)), None);
        assert_eq!(tracker.sample(40, 1000, at(base, 600)), None);
    }

    #[test]
    fn the_last_byte_is_published_inside_the_interval() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert!(tracker.sample(1000, 1000, base).is_some());
        let sample = tracker.sample(1000, 1000, at(base, 10));
        assert_eq!(sample, None, "no new bytes");
        let mut second = Tracker::new();
        assert!(second.sample(500, 1000, base).is_some());
        let sample = second.sample(1000, 1000, at(base, 20)).expect("complete");
        assert_eq!((sample.done, sample.total), (1000, 1000));
        // Nothing left, so no estimate of time left.
        assert_eq!(sample.eta, None);
    }

    #[test]
    fn pause_excludes_the_paused_interval_from_the_rate() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert!(tracker.sample(1000, 100_000, base).is_some());
        // 1000 bytes per 200 ms while running.
        assert!(tracker.sample(2000, 100_000, at(base, 200)).is_some());
        tracker.pause(at(base, 220));
        // Bytes keep arriving while the request in flight finishes; no sample.
        assert_eq!(tracker.sample(3000, 100_000, at(base, 5_000)), None);
        tracker.resume(at(base, 5_000));
        // The throttle holds for one interval after the resume.
        assert_eq!(tracker.sample(3500, 100_000, at(base, 5_100)), None);
        // Only the 1000 real bytes over 300 ms after the resume count: counting
        // the bytes that arrived during the pause would drag the rate down to
        // ~600 B/s, and a stale anchor would double the counted delta.
        let sample = tracker
            .sample(4000, 100_000, at(base, 5_300))
            .expect("after resume");
        assert_eq!(sample.done, 4000);
        assert_eq!(sample.per_second, 4_000);
    }

    #[test]
    fn paused_transfer_never_publishes() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert!(tracker.sample(100, 1000, base).is_some());
        tracker.pause(at(base, 10));
        for step in 1..10 {
            assert_eq!(
                tracker.sample(100 + step * 50, 1000, at(base, 10 + step)),
                None
            );
        }
    }

    #[test]
    fn zero_total_and_huge_values_do_not_panic() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        let sample = tracker.sample(10, 0, base).expect("first");
        assert_eq!(sample.eta, None);
        assert_eq!(sample.total, 0);
        let mut huge = Tracker::new();
        assert!(huge.sample(u64::MAX / 2, u64::MAX, base).is_some());
        let sample = huge
            .sample(u64::MAX, u64::MAX, at(base, 300))
            .expect("last");
        assert_eq!(sample.done, u64::MAX);
        assert_eq!(sample.eta, None);
    }

    #[test]
    fn a_clock_that_steps_back_drops_the_sample_instead_of_inverting_it() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert!(tracker.sample(1000, 10_000, base).is_some());
        // `Instant` is monotonic on every platform we target, but a caller can
        // still pass a stale value. Reaching the announced size bypasses the
        // throttle, so this is the case that would underflow.
        let sample = tracker.sample(10_000, 10_000, base - MS).expect("emitted");
        assert_eq!(sample.done, 10_000);
        assert_eq!(sample.per_second, 0);
        assert_eq!(sample.eta, None);
    }

    #[test]
    fn resumed_download_starts_at_its_verified_prefix() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        // The transport reports the offset already on disk, not the fetched
        // bytes, so a resumed file shows its real position immediately.
        let sample = tracker.sample(60, 100, base).expect("first");
        assert_eq!(sample.done, 60);
        let sample = tracker.sample(70, 100, at(base, 200)).expect("second");
        assert_eq!(sample.per_second, 50);
        assert_eq!(sample.eta, Some(Duration::from_millis(600)));
    }
}
