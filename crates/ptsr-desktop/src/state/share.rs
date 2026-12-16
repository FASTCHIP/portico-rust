//! The local folder one RDP profile may redirect, as the store last reported it.
//!
//! The window keeps no proposal of its own: `root` is replaced only by an
//! `Event::RdpShare` answer, so a refused write can never leave a folder on
//! screen that the next login would not use. A pending request hides the old
//! value. If confirmation fails, only the last known folder may be shown.
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long the page waits for the store's own answer before it stops calling
/// the read "still on its way".
///
/// The backend answers every grant command on the same bus as everything else,
/// but an answer that never comes — a store that could not be locked, a command
/// dropped before it left — would otherwise leave the page on "Reading the
/// grant…" with the picker, the revoke and the refresh all disabled for the rest
/// of the session. The limit is a page deadline, not a network timeout: the
/// expired answer must not complete a later refresh for the same profile.
pub(crate) const ANSWER_LIMIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Default)]
enum Status {
    #[default]
    Empty,
    Waiting {
        request: u64,
        deadline: Instant,
    },
    Confirmed,
    Unknown,
}

#[derive(Clone, Default)]
pub(crate) struct RdpShare {
    profile: Option<String>,
    pub(crate) access: Option<ptsr_model::rdp::DriveAccess>,
    root: Option<PathBuf>,
    error: Option<String>,
    status: Status,
}

impl RdpShare {
    fn pending(profile: String, request: u64) -> Self {
        Self {
            profile: Some(profile),
            access: None,
            root: None,
            error: None,
            status: Status::Waiting {
                request,
                deadline: Instant::now() + ANSWER_LIMIT,
            },
        }
    }

    pub(crate) fn pending_id(&self) -> Option<u64> {
        match self.status {
            Status::Waiting { request, .. } => Some(request),
            _ => None,
        }
    }

    /// The answer that came back: the store's value and, when the write was
    /// refused, the reason it stayed as it was.
    pub(crate) fn answered(profile: String, root: Option<PathBuf>, error: Option<String>) -> Self {
        Self {
            profile: Some(profile),
            access: root
                .as_ref()
                .map(|_| ptsr_model::rdp::DriveAccess::WritableFolder),
            root,
            error,
            status: Status::Confirmed,
        }
    }

    /// Start a request for `profile`, and report whether the window may send
    /// it. Only one request per profile may be in flight: the backend answers
    /// in whatever order it reaches them, so a second read (a refresh, a
    /// reopened page) or a write racing the first one could have its own, newer
    /// answer dropped as a duplicate — after another window revoked the folder
    /// the page would keep showing a grant that no longer exists. A request for
    /// a different profile is allowed and drops that profile's expectation, so
    /// two profiles never share one answer.
    ///
    /// A request for the profile that is already on screen keeps its folder:
    /// the answer is compared with it afterwards and a refusal must leave that
    /// folder readable. A request for another profile drops it, so nothing of
    /// the profile the page left behind stays visible.
    pub(crate) fn begin(&mut self, profile: String, request: u64) -> bool {
        let same = self.profile.as_deref() == Some(&profile);
        if same && self.pending_id().is_some() {
            return false;
        }
        let mut next = Self::pending(profile, request);
        if same {
            next.root = self.root.take();
            next.access = self.access;
        }
        *self = next;
        true
    }

    pub(crate) fn waiting_for(&self, profile: &str) -> bool {
        self.profile.as_deref() == Some(profile) && self.pending_id().is_some()
    }

    fn expects(&self, request: u64, profile: &str) -> bool {
        self.pending_id() == Some(request) && self.profile.as_deref() == Some(profile)
    }

    pub(crate) fn accept(
        &mut self,
        request: u64,
        profile: String,
        root: Option<PathBuf>,
        error: Option<String>,
    ) -> bool {
        if !self.expects(request, &profile) {
            return false;
        }
        *self = Self::answered(profile, root, error);
        true
    }

    pub(crate) fn unavailable(&mut self, request: u64, profile: &str, error: String) {
        if self.expects(request, profile) {
            self.status = Status::Unknown;
            self.error = Some(error);
        }
    }

    /// A timeout also ends the spinner, but cannot confirm the last known folder.
    pub(crate) fn describes(&self, profile: &str) -> bool {
        matches!(self.status, Status::Confirmed | Status::Unknown)
            && self.profile.as_deref() == Some(profile)
    }

    pub(crate) fn unknown(&self) -> bool {
        matches!(self.status, Status::Unknown)
    }

    pub(crate) fn expire(&mut self, now: Instant, reason: &str) -> bool {
        if !matches!(self.status, Status::Waiting { deadline, .. } if now >= deadline) {
            return false;
        }
        self.status = Status::Unknown;
        self.error = Some(reason.to_owned());
        true
    }

    pub(crate) fn root(&self) -> Option<&PathBuf> {
        self.root.as_ref()
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// What the last session of one profile did with its drive channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DriveOutcome {
    Attached,
    Unconfirmed(String),
}

/// The measured drive-channel outcome of one profile, together with the folder
/// the session actually redirected. Kept apart from the grant: the store says
/// which folder would be redirected, this says whether the server confirmed the
/// channel, and only a session that really ran can set it. The folder travels
/// with the verdict, so a verdict can only ever be shown for the grant it was
/// measured with — after a revoke, another folder or a grant that changed in
/// another window it simply stops matching instead of being displayed.
#[derive(Default)]
pub(crate) struct RdpDrive {
    by_profile: std::collections::BTreeMap<String, (PathBuf, DriveOutcome)>,
}

impl RdpDrive {
    /// Record one outcome for `profile`, replacing any older one: a reconnect
    /// starts a new session, and only its own answer describes it.
    pub(crate) fn record(&mut self, profile: String, folder: PathBuf, state: Option<String>) {
        let outcome = match state {
            None => DriveOutcome::Attached,
            Some(state) => DriveOutcome::Unconfirmed(state),
        };
        self.by_profile.insert(profile, (folder, outcome));
    }

    /// The outcome of the last session of `profile`, but only when that session
    /// redirected exactly the folder that is in effect now. `folder` is what the
    /// page is about to show: when the grant was revoked or replaced, the old
    /// measurement describes nothing and is not returned.
    pub(crate) fn outcome(&self, profile: &str, folder: Option<&PathBuf>) -> Option<&DriveOutcome> {
        let (measured, outcome) = self.by_profile.get(profile)?;
        folder.filter(|shown| *shown == measured).map(|_| outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_in_flight_describes_nothing_yet() {
        let share = RdpShare::pending("p1".into(), 1);
        assert!(!share.describes("p1"));
        assert_eq!(share.root(), None);
    }

    #[test]
    fn an_answer_describes_only_its_own_profile() {
        let share = RdpShare::answered("p1".into(), Some(PathBuf::from("C:/shared")), None);
        assert!(share.describes("p1"));
        assert!(!share.describes("p2"));
        assert_eq!(share.root(), Some(&PathBuf::from("C:/shared")));
        assert_eq!(share.error(), None);
    }

    #[test]
    fn a_refused_write_keeps_the_folder_that_is_still_in_effect() {
        let share = RdpShare::answered(
            "p1".into(),
            Some(PathBuf::from("C:/kept")),
            Some("RDP share path".into()),
        );
        assert!(share.describes("p1"));
        assert_eq!(share.root(), Some(&PathBuf::from("C:/kept")));
        assert_eq!(share.error(), Some("RDP share path"));
    }

    #[test]
    fn a_late_answer_for_another_profile_changes_nothing() {
        let mut share = RdpShare::pending("p2".into(), 1);
        assert!(!share.accept(1, "p1".into(), Some(PathBuf::from("C:/old")), None));
        assert!(!share.describes("p2"), "still waiting for p2");
        assert_eq!(share.root(), None);
        assert!(
            share.accept(1, "p2".into(), Some(PathBuf::from("C:/new")), None),
            "taken for the profile that was waiting"
        );
        assert_eq!(share.root(), Some(&PathBuf::from("C:/new")));
    }

    #[test]
    fn a_duplicate_answer_cannot_replace_the_first() {
        let mut share = RdpShare::answered("p1".into(), Some(PathBuf::from("C:/kept")), None);
        assert!(!share.accept(1, "p1".into(), None, Some("late".into())));
        assert_eq!(share.root(), Some(&PathBuf::from("C:/kept")));
        assert_eq!(share.error(), None);
    }

    #[test]
    fn a_request_keeps_its_own_profiles_folder_and_drops_a_foreign_one() {
        let mut share = RdpShare::answered("p1".into(), Some(PathBuf::from("C:/kept")), None);
        share.begin("p1".into(), 1);
        assert!(!share.describes("p1"), "reading, not answered");
        assert_eq!(
            share.root(),
            Some(&PathBuf::from("C:/kept")),
            "a refusal has to leave the folder in effect readable"
        );
        share.begin("p2".into(), 2);
        assert_eq!(share.root(), None, "p2 has no answer yet");
    }

    #[test]
    fn an_accepted_answer_replaces_the_folder_and_a_refused_one_keeps_it() {
        let mut share = RdpShare::answered("p1".into(), Some(PathBuf::from("C:/kept")), None);
        share.begin("p1".into(), 1);
        assert!(
            share.accept(1, "p1".into(), None, None),
            "the answer to the request that was waiting is taken"
        );
        assert_eq!(share.root(), None);
        assert!(share.describes("p1"));
    }

    #[test]
    fn a_second_begin_for_the_same_profile_is_refused_until_the_answer() {
        let mut share = RdpShare::pending("p1".into(), 1);
        assert!(
            !share.begin("p1".into(), 1),
            "one request per profile at a time"
        );
        assert!(
            share.begin("p2".into(), 2),
            "another profile is not a duplicate"
        );
        assert!(share.begin("p1".into(), 3), "back to p1 after leaving it");
        assert!(!share.accept(1, "p1".into(), Some("old".into()), None));
        share.unavailable(2, "p2", "stale".into());
        assert_eq!(share.pending_id(), Some(3));
        share.unavailable(3, "p1", "read failed".into());
        assert!(share.unknown());
        assert_eq!(share.error(), Some("read failed"));
        assert!(!share.accept(3, "p1".into(), None, None));
    }

    /// A read whose answer never comes must not leave the page "reading" with
    /// every control disabled: past the deadline the record turns into an answer
    /// that keeps the folder still in effect, says why, and admits a new read.
    #[test]
    fn a_read_that_gets_no_answer_stops_waiting_and_keeps_the_folder() {
        let mut share = RdpShare::answered("p1".into(), Some(PathBuf::from("C:/kept")), None);
        assert!(share.begin("p1".into(), 1));
        assert!(!share.describes("p1"), "the answer is still on its way");
        assert!(
            !share.expire(Instant::now(), "no answer"),
            "the deadline has not passed yet"
        );
        assert!(!share.describes("p1"), "still reading, not answered");

        let late = Instant::now() + ANSWER_LIMIT + Duration::from_secs(1);
        assert!(
            share.expire(late, "no answer"),
            "the deadline releases the page"
        );
        assert!(share.describes("p1"), "the page has something to show");
        assert_eq!(
            share.root(),
            Some(&PathBuf::from("C:/kept")),
            "a refusal-like answer never hides the folder in effect"
        );
        assert_eq!(share.error(), Some("no answer"));
        assert!(!share.expire(late, "no answer"), "one expiry per request");
        assert!(
            share.begin("p1".into(), 2),
            "the next read is allowed again instead of waiting forever"
        );
    }

    /// A record that is not waiting has no deadline and is never expired.
    #[test]
    fn an_answered_record_is_never_expired() {
        let mut share = RdpShare::answered("p1".into(), None, None);
        let late = Instant::now() + ANSWER_LIMIT + Duration::from_secs(1);
        assert!(!share.expire(late, "no answer"));
        assert!(share.error().is_none(), "no false reason on a real answer");
        assert!(!RdpShare::default().expire(late, "no answer"));
    }

    #[test]
    fn a_session_outcome_describes_only_its_own_profile() {
        let folder = PathBuf::from("C:/p1");
        let mut drive = RdpDrive::default();
        assert_eq!(drive.outcome("p1", Some(&folder)), None, "nothing ran yet");
        drive.record("p1".into(), folder.clone(), None);
        assert_eq!(
            drive.outcome("p1", Some(&folder)),
            Some(&DriveOutcome::Attached)
        );
        assert_eq!(
            drive.outcome("p2", Some(&folder)),
            None,
            "another profile keeps silence"
        );
    }

    #[test]
    fn a_verdict_belongs_to_the_folder_it_measured() {
        let (measured, other) = (PathBuf::from("C:/measured"), PathBuf::from("C:/other"));
        let mut drive = RdpDrive::default();
        drive.record("p1".into(), measured.clone(), None);
        assert_eq!(
            drive.outcome("p1", Some(&measured)),
            Some(&DriveOutcome::Attached)
        );
        assert_eq!(
            drive.outcome("p1", Some(&other)),
            None,
            "another folder was never measured, so it has no verdict"
        );
        assert_eq!(
            drive.outcome("p1", None),
            None,
            "a revoked grant cannot be described by a session that ran with it"
        );
    }

    #[test]
    fn a_reconnect_replaces_the_older_outcome() {
        let folder = PathBuf::from("C:/p1");
        let mut drive = RdpDrive::default();
        drive.record(
            "p1".into(),
            folder.clone(),
            Some("wait-capabilities".into()),
        );
        assert_eq!(
            drive.outcome("p1", Some(&folder)),
            Some(&DriveOutcome::Unconfirmed("wait-capabilities".into()))
        );
        drive.record("p1".into(), folder.clone(), None);
        assert_eq!(
            drive.outcome("p1", Some(&folder)),
            Some(&DriveOutcome::Attached)
        );
    }

    #[test]
    fn an_unconfirmed_channel_keeps_the_state_name_the_server_gave() {
        let folder = PathBuf::from("C:/p1");
        let mut drive = RdpDrive::default();
        drive.record("p1".into(), folder.clone(), Some("wait-announce".into()));
        match drive.outcome("p1", Some(&folder)) {
            Some(DriveOutcome::Unconfirmed(name)) => assert_eq!(name, "wait-announce"),
            other => panic!("expected an unconfirmed channel, got {other:?}"),
        }
    }

    #[test]
    fn another_profiles_session_cannot_erase_this_one() {
        let (first, second) = (PathBuf::from("C:/p1"), PathBuf::from("C:/p2"));
        let mut drive = RdpDrive::default();
        drive.record("p1".into(), first.clone(), None);
        drive.record(
            "p2".into(),
            second.clone(),
            Some("wait-capabilities".into()),
        );
        assert_eq!(
            drive.outcome("p1", Some(&first)),
            Some(&DriveOutcome::Attached)
        );
        assert_eq!(
            drive.outcome("p2", Some(&second)),
            Some(&DriveOutcome::Unconfirmed("wait-capabilities".into()))
        );
    }
}
