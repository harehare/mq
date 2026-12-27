//! Process groups of running timed commands, so that they can be killed when the process exits.

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use std::sync::{Mutex, MutexGuard, PoisonError};

static GROUPS: Mutex<Vec<Pid>> = Mutex::new(Vec::new());

fn groups() -> MutexGuard<'static, Vec<Pid>> {
    GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps a process group registered until dropped.
pub(crate) struct TimedGroup(Pid);

impl TimedGroup {
    pub(crate) fn register(pgid: Pid) -> Self {
        groups().push(pgid);
        Self(pgid)
    }
}

impl Drop for TimedGroup {
    fn drop(&mut self) {
        groups().retain(|pgid| *pgid != self.0);
    }
}

/// Kills the commands that `system` is running with a timeout. They lead their own process
/// groups, so a signal such as Ctrl-C does not reach them. Call this before exiting on one, but
/// not from a signal handler, since it takes a lock.
pub fn kill_timed_commands() {
    for pgid in groups().iter() {
        let _ = killpg(*pgid, Signal::SIGKILL);
    }
}
