//! Process groups of running timed commands, so that a signal handler can kill them.

#[cfg(unix)]
mod unix {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// Lock-free because a signal handler reads it. `0` marks a free slot.
    static GROUPS: [AtomicI32; 1024] = [const { AtomicI32::new(0) }; 1024];

    /// Keeps a process group registered until dropped.
    pub(crate) struct TimedGroup(Option<&'static AtomicI32>);

    impl TimedGroup {
        pub(crate) fn register(pgid: u32) -> Self {
            Self(i32::try_from(pgid).ok().and_then(|pgid| {
                GROUPS.iter().find(|slot| {
                    slot.compare_exchange(0, pgid, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                })
            }))
        }
    }

    impl Drop for TimedGroup {
        fn drop(&mut self) {
            if let Some(slot) = self.0 {
                slot.store(0, Ordering::SeqCst);
            }
        }
    }

    pub(super) fn kill_all() {
        for slot in &GROUPS {
            let pgid = slot.load(Ordering::SeqCst);
            if pgid > 0 {
                let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
            }
        }
    }
}

#[cfg(unix)]
pub(crate) use unix::TimedGroup;

/// Kills the commands that `system` is running with a timeout. On Unix they lead their own
/// process groups, so a signal such as Ctrl-C does not reach them. Call this before exiting on
/// one. It is async-signal-safe. Does nothing outside Unix.
pub fn kill_timed_commands() {
    #[cfg(unix)]
    unix::kill_all();
}
