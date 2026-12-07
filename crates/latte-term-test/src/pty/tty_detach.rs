//! One-time detachment of the test process from its controlling terminal.

use std::io;
use std::sync::OnceLock;

use nix::errno::Errno;
use nix::unistd::{Pid, setsid};

/// Error text shown when the test binary leads its own process group.
const PROCESS_GROUP_LEADER: &str = "this test binary leads its own process group, so it cannot \
    start a new session and leave the controlling terminal; run it through `cargo test`, or pass \
    `PtyOptions { isolate_tty: false, .. }` when the spawned program never opens /dev/tty";

/// Outcome of the single detachment attempt each process gets, latched in [`TTY_DETACH`].
#[derive(Debug)]
enum TtyDetach {
    /// The process has no controlling terminal, so children cannot inherit one.
    NotAttached,
    Detached,
    Refused(String),
}

impl TtyDetach {
    fn result(&self) -> io::Result<()> {
        match self {
            Self::NotAttached | Self::Detached => Ok(()),
            Self::Refused(reason) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                reason.clone(),
            )),
        }
    }
}

static TTY_DETACH: OnceLock<TtyDetach> = OnceLock::new();

/// Detaches the test process from its controlling terminal, at most once per process.
///
/// Children inherit their controlling terminal, and Crossterm-style TUI stacks open `/dev/tty` in
/// preference to stdout. Detaching is what keeps a PTY-spawned program on its test PTY instead of
/// the caller's terminal. See `PtyOptions::isolate_tty` for the process-wide consequences.
pub(crate) fn detach_from_controlling_terminal() -> io::Result<()> {
    TTY_DETACH
        .get_or_init(|| decide_detachment(has_controlling_terminal, setsid))
        .result()
}

/// Returns `true` when opening `/dev/tty` would reach a controlling terminal.
fn has_controlling_terminal() -> bool {
    // Opening the device never assigns a controlling terminal, and the descriptor is dropped at once.
    std::fs::File::open("/dev/tty").is_ok()
}

/// Decision table for one detachment attempt, split from the process-wide latch so it can be tested.
fn decide_detachment(
    attached: impl FnOnce() -> bool,
    detach: impl FnOnce() -> Result<Pid, Errno>,
) -> TtyDetach {
    if !attached() {
        return TtyDetach::NotAttached;
    }
    match detach() {
        Ok(_) => TtyDetach::Detached,
        // Only a process-group leader gets `EPERM`: it already leads the group it would have to leave.
        Err(Errno::EPERM) => TtyDetach::Refused(PROCESS_GROUP_LEADER.to_owned()),
        Err(errno) => TtyDetach::Refused(format!(
            "setsid failed while leaving the controlling terminal: {errno}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{TtyDetach, decide_detachment};
    use nix::errno::Errno;
    use nix::unistd::Pid;

    #[test]
    fn skips_detachment_without_a_controlling_terminal() {
        let outcome = decide_detachment(
            || false,
            || panic!("a process without a terminal must not detach"),
        );
        assert!(matches!(outcome, TtyDetach::NotAttached));
        assert!(outcome.result().is_ok());
    }

    #[test]
    fn refuses_a_process_group_leader_instead_of_failing_silently() {
        let outcome = decide_detachment(|| true, || Err(Errno::EPERM));
        let error = outcome
            .result()
            .expect_err("a process-group leader must be refused");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("isolate_tty"), "{error}");
    }

    #[test]
    fn detaches_once_when_a_terminal_is_attached() {
        let outcome = decide_detachment(|| true, || Ok(Pid::this()));
        assert!(matches!(outcome, TtyDetach::Detached));
        assert!(outcome.result().is_ok());
    }
}
