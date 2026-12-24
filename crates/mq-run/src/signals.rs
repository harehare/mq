//! Cleanup on termination signals.

#[cfg(unix)]
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, raise, sigaction};

// Only async-signal-safe calls are allowed here.
#[cfg(unix)]
extern "C" fn kill_commands_and_reraise(signum: nix::libc::c_int) {
    mq_lang::kill_timed_commands();
    // `SA_RESETHAND` restored the default action, so this terminates the process.
    if let Ok(signal) = Signal::try_from(signum) {
        let _ = raise(signal);
    }
    // Linux drops default-action signals sent to PID 1 (a container entrypoint), so the raise
    // above would leave mq running.
    if nix::unistd::getpid().as_raw() == 1 {
        // SAFETY: `_exit` is async-signal-safe.
        unsafe { nix::libc::_exit(128 + signum) };
    }
}

/// Makes `SIGHUP`, `SIGINT`, `SIGQUIT` and `SIGTERM` also kill the commands that `system` is
/// running with a timeout. Ignored signals stay ignored. Does nothing outside Unix.
pub fn install_signal_handlers() {
    #[cfg(unix)]
    {
        let action = SigAction::new(
            SigHandler::Handler(kill_commands_and_reraise),
            SaFlags::SA_RESETHAND,
            SigSet::empty(),
        );
        for signal in [Signal::SIGHUP, Signal::SIGINT, Signal::SIGQUIT, Signal::SIGTERM] {
            // SAFETY: the handler only reads atomics and makes async-signal-safe calls.
            let Ok(previous) = (unsafe { sigaction(signal, &action) }) else {
                continue;
            };
            // `nohup` and background jobs start with signals ignored.
            if matches!(previous.handler(), SigHandler::SigIgn) {
                // SAFETY: restores the action that was just replaced.
                let _ = unsafe { sigaction(signal, &previous) };
            }
        }
    }
}
