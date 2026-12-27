//! Cleanup on termination signals.

use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
use signal_hook::iterator::Signals;
use signal_hook::low_level::{emulate_default_handler, exit};
use std::sync::Once;

/// Makes `SIGHUP`, `SIGINT`, `SIGQUIT` and `SIGTERM` also kill the commands that `system` is
/// running with a timeout. This also applies to signals that were ignored, as under `nohup`.
pub(crate) fn install_signal_handlers() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let Ok(mut signals) = Signals::new([SIGHUP, SIGINT, SIGQUIT, SIGTERM]) else {
            return;
        };
        std::thread::spawn(move || {
            if let Some(signal) = signals.forever().next() {
                mq_lang::kill_timed_commands();
                // Linux drops default-action signals sent to PID 1 (a container entrypoint).
                if std::process::id() == 1 {
                    exit(128 + signal);
                }
                let _ = emulate_default_handler(signal);
            }
        });
    });
}
