//! When to ask the RDP server for a new desktop size.
//!
//! A resize is a session-wide operation over the Display Control channel, so a
//! window drag that produces a hundred sizes must not produce a hundred
//! requests. The planner only asks for a size the pane can actually show, only
//! after the viewport has settled, only once per distinct size, and never more
//! often than the cooldown allows. It never claims the size changed: only a
//! frame of the new size proves that, and that frame comes from the session.

/// MS-RDPEDISP 2.2.2.2.1: the smallest side the protocol allows.
const MIN_SIDE: u32 = 200;
/// Bounds of the shared frame buffer: a larger desktop cannot be presented.
const MAX_WIDTH: u32 = 2048;
const MAX_HEIGHT: u32 = 1536;
/// Movement below this many physical pixels is noise, not a resize intent.
const HYSTERESIS: u32 = 32;
/// The viewport has to hold still for this long before we ask.
const SETTLE: f64 = 0.4;
/// At most one request per this many seconds, even for different sizes.
const COOLDOWN: f64 = 5.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Decision {
    Wait,
    Send(u16, u16),
}

/// The size to ask for, or `None` when the viewport is too small to show a
/// usable desktop. The width is rounded down to an even number, as the channel
/// requires; a viewport wider or taller than the frame buffer is capped.
fn target(width: u32, height: u32) -> Option<(u16, u16)> {
    if width < MIN_SIDE || height < MIN_SIDE {
        return None;
    }
    Some((
        (width.min(MAX_WIDTH) & !1) as u16,
        height.min(MAX_HEIGHT) as u16,
    ))
}

fn near(candidate: (u16, u16), screen: (u16, u16)) -> bool {
    let dx = u32::from(candidate.0.abs_diff(screen.0));
    let dy = u32::from(candidate.1.abs_diff(screen.1));
    dx < HYSTERESIS && dy < HYSTERESIS
}

#[derive(Default)]
pub(crate) struct Planner {
    candidate: Option<(u16, u16)>,
    since: f64,
    last: Option<(u16, u16)>,
    applied: bool,
    sent_at: f64,
}

impl Planner {
    /// A request that never reached the server, because the pane had no live
    /// session to carry it. Forgetting it is the only way the pane can ask for
    /// that size again: after a reconnect the desktop is back at the profile
    /// size, and a remembered "already asked" would keep the viewport letterboxed
    /// for the rest of the session.
    pub(crate) fn lost(&mut self) {
        self.last = None;
        self.applied = false;
        self.candidate = None;
    }

    /// Feed one drawn frame. `bounds` is the pane viewport in physical pixels,
    /// `screen` the size of the desktop the session currently presents.
    pub(crate) fn observe(&mut self, bounds: (u32, u32), screen: (u16, u16), now: f64) -> Decision {
        if self.last == Some(screen) {
            self.applied = true;
        }
        let Some(candidate) = target(bounds.0, bounds.1) else {
            self.candidate = None;
            return Decision::Wait;
        };
        if near(candidate, screen) || (self.last == Some(candidate) && !self.applied) {
            self.candidate = None;
            return Decision::Wait;
        }
        match self.candidate {
            Some(held) if held == candidate => {
                if now - self.since < SETTLE {
                    return Decision::Wait;
                }
            }
            _ => {
                self.candidate = Some(candidate);
                self.since = now;
                return Decision::Wait;
            }
        }
        // The first request of a session is not delayed by the cooldown: there
        // is nothing to flood yet.
        if self.last.is_some() && now - self.sent_at < COOLDOWN {
            return Decision::Wait;
        }
        self.candidate = None;
        self.last = Some(candidate);
        self.applied = false;
        self.sent_at = now;
        Decision::Send(candidate.0, candidate.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_rounds_down_and_caps_to_what_the_pane_can_show() {
        assert_eq!(target(1024, 768), Some((1024, 768)));
        assert_eq!(target(1001, 769), Some((1000, 769)));
        assert_eq!(target(200, 200), Some((200, 200)));
        assert_eq!(target(199, 768), None);
        assert_eq!(target(1024, 199), None);
        assert_eq!(target(4000, 3000), Some((2048, 1536)));
        assert_eq!(target(2049, 1537), Some((2048, 1536)));
        assert_eq!(target(0, 0), None);
    }

    #[test]
    fn a_settled_viewport_asks_once_and_never_again_for_the_same_size() {
        let mut p = Planner::default();
        assert_eq!(p.observe((800, 600), (1024, 768), 0.0), Decision::Wait);
        assert_eq!(p.observe((800, 600), (1024, 768), 0.39), Decision::Wait);
        assert_eq!(
            p.observe((800, 600), (1024, 768), 0.41),
            Decision::Send(800, 600)
        );
        // The same size is not asked twice, however long the session runs.
        for t in [1.0, 5.0, 60.0, 600.0] {
            assert_eq!(p.observe((800, 600), (1024, 768), t), Decision::Wait);
        }
    }

    #[test]
    fn a_moving_viewport_keeps_restarting_the_settle_timer() {
        let mut p = Planner::default();
        assert_eq!(p.observe((800, 600), (1024, 768), 0.0), Decision::Wait);
        assert_eq!(p.observe((900, 700), (1024, 768), 0.2), Decision::Wait);
        // 0.2 s after the last change is not enough.
        assert_eq!(p.observe((900, 700), (1024, 768), 0.4), Decision::Wait);
        assert_eq!(
            p.observe((900, 700), (1024, 768), 0.61),
            Decision::Send(900, 700)
        );
    }

    #[test]
    fn small_movements_inside_the_hysteresis_are_not_resizes() {
        let mut p = Planner::default();
        for t in [0.0, 0.5, 1.0] {
            assert_eq!(p.observe((1000, 700), (1000, 700), t), Decision::Wait);
            assert_eq!(p.observe((1023, 731), (1000, 700), t), Decision::Wait);
            assert_eq!(p.observe((977, 669), (1000, 700), t), Decision::Wait);
        }
        // 32 px apart is a real intent.
        assert_eq!(p.observe((1032, 700), (1000, 700), 2.0), Decision::Wait);
        assert_eq!(
            p.observe((1032, 700), (1000, 700), 2.5),
            Decision::Send(1032, 700)
        );
    }

    #[test]
    fn the_cooldown_spaces_different_sizes_but_never_delays_the_first() {
        let mut p = Planner::default();
        assert_eq!(p.observe((800, 600), (1024, 768), 0.0), Decision::Wait);
        assert_eq!(
            p.observe((800, 600), (1024, 768), 0.5),
            Decision::Send(800, 600)
        );
        // A different size right away is held back by the cooldown.
        assert_eq!(p.observe((700, 500), (800, 600), 1.0), Decision::Wait);
        assert_eq!(p.observe((700, 500), (800, 600), 2.0), Decision::Wait);
        assert_eq!(
            p.observe((700, 500), (800, 600), 5.6),
            Decision::Send(700, 500)
        );
    }

    #[test]
    fn a_pane_too_small_for_a_desktop_asks_for_nothing() {
        let mut p = Planner::default();
        for t in [0.0, 1.0, 10.0] {
            assert_eq!(p.observe((150, 120), (1024, 768), t), Decision::Wait);
        }
        // Growing back re-arms the planner after the settle time.
        assert_eq!(p.observe((640, 480), (1024, 768), 11.0), Decision::Wait);
        assert_eq!(
            p.observe((640, 480), (1024, 768), 11.5),
            Decision::Send(640, 480)
        );
    }

    #[test]
    fn a_request_that_never_left_is_asked_again_after_the_session_returns() {
        let mut p = Planner::default();
        // The viewport settled on a size the pane cannot show yet.
        assert_eq!(p.observe((1024, 768), (800, 600), 0.0), Decision::Wait);
        assert_eq!(
            p.observe((1024, 768), (800, 600), 0.5),
            Decision::Send(1024, 768)
        );
        // The pane was reconnecting, so nothing was sent: the request is lost.
        p.lost();
        // The very same size is asked again once the session is back, without
        // waiting out a cooldown that protects a server nothing ever reached.
        assert_eq!(p.observe((1024, 768), (800, 600), 0.6), Decision::Wait);
        assert_eq!(
            p.observe((1024, 768), (800, 600), 1.1),
            Decision::Send(1024, 768),
            "a lost request must not silence this size for the whole session"
        );
    }

    #[test]
    fn a_request_the_server_took_is_not_repeated() {
        let mut p = Planner::default();
        assert_eq!(p.observe((800, 600), (1024, 768), 0.0), Decision::Wait);
        assert_eq!(
            p.observe((800, 600), (1024, 768), 0.5),
            Decision::Send(800, 600)
        );
        // Nothing says the request was lost, so the same size stays unsent.
        for t in [1.0, 6.0, 60.0] {
            assert_eq!(p.observe((800, 600), (1024, 768), t), Decision::Wait);
        }
    }

    #[test]
    fn a_desktop_already_at_the_viewport_size_is_left_alone() {
        let mut p = Planner::default();
        // The session already presents exactly this size: nothing to ask for.
        assert_eq!(p.observe((1024, 768), (1024, 768), 0.0), Decision::Wait);
        assert_eq!(p.observe((1024, 768), (1024, 768), 10.0), Decision::Wait);
    }
    #[test]
    fn retry_after_confirmed_resize_and_server_reset() {
        let mut p = Planner::default();
        let bounds = (1280, 800);
        let old = (1024, 768);
        let sent = Decision::Send(1280, 800);
        assert_eq!(p.observe(bounds, old, 0.0), Decision::Wait);
        assert_eq!(p.observe(bounds, old, 0.5), sent);
        assert_eq!(p.observe(bounds, (1280, 800), 1.0), Decision::Wait);
        for t in [1.5, 2.0, 5.4] {
            assert_eq!(p.observe(bounds, old, t), Decision::Wait);
        }
        assert_eq!(p.observe(bounds, old, 5.5), sent);
        for t in [6.0, 11.0, 12.0] {
            assert_eq!(p.observe(bounds, old, t), Decision::Wait);
        }
    }
}
