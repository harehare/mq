//! Termination signals and timed `system` commands.
#![cfg(unix)]

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use nix::sys::signal::kill;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;

const QUERY: &str = r#"system("sh", ["-c", "(touch ready; sleep 1; touch marker) & wait"], {timeout: 10})"#;

/// Waits for the command in `QUERY` to start.
fn wait_until_ready(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.join("ready").exists() {
        assert!(Instant::now() < deadline, "command did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Runs `QUERY` through `shell_setup`, then signals `mq`'s process group as a terminal would.
fn signal_mq(shell_setup: &str, signal: Signal) -> (ExitStatus, bool) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut child = Command::new("sh")
        .args(["-c", &format!(r#"{shell_setup} exec "$0" "$@""#)])
        .arg(assert_cmd::cargo::cargo_bin!("mq"))
        .args(["-I", "null", "--allow-run=sh", QUERY])
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();

    wait_until_ready(dir.path());
    killpg(Pid::from_raw(i32::try_from(child.id()).unwrap()), signal).unwrap();
    let status = child.wait().unwrap();
    std::thread::sleep(Duration::from_millis(1500));

    (status, dir.path().join("marker").exists())
}

#[rstest::rstest]
#[case::hangup(Signal::SIGHUP)]
#[case::interrupt(Signal::SIGINT)]
#[case::quit(Signal::SIGQUIT)]
#[case::terminate(Signal::SIGTERM)]
fn test_signal_kills_timed_command(#[case] signal: Signal) {
    let (status, marker) = signal_mq("ulimit -c 0;", signal);

    assert_eq!(status.signal(), Some(signal as i32));
    assert!(!marker, "the command outlived mq");
}

#[test]
fn test_ignored_signal_stays_ignored() {
    let (status, marker) = signal_mq("trap '' INT;", Signal::SIGINT);

    assert!(status.success(), "{status}");
    assert!(marker);
}

/// As a container entrypoint `mq` is PID 1, where the re-raised signal is dropped. Skipped when
/// a PID namespace cannot be created.
#[cfg(target_os = "linux")]
#[rstest::rstest]
#[case::interrupt(Signal::SIGINT)]
#[case::terminate(Signal::SIGTERM)]
fn test_signal_stops_pid_1(#[case] signal: Signal) {
    const UNSHARE: [&str; 4] = ["--user", "--map-root-user", "--pid", "--fork"];

    let probe = Command::new("unshare").args(UNSHARE).arg("true").output();
    if !probe.is_ok_and(|output| output.status.success()) {
        eprintln!("skipped: cannot create a PID namespace");
        return;
    }

    let dir = tempfile::TempDir::new().unwrap();
    let mut unshare = Command::new("unshare")
        .args(UNSHARE)
        .arg("--kill-child")
        .arg(assert_cmd::cargo::cargo_bin!("mq"))
        .args(["-I", "null", "--allow-run=sh", QUERY])
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();

    wait_until_ready(dir.path());
    // `unshare` forks once, and that child is `mq`.
    let children = std::fs::read_to_string(format!("/proc/{0}/task/{0}/children", unshare.id())).unwrap();
    kill(Pid::from_raw(children.trim().parse().unwrap()), signal).unwrap();

    assert_eq!(unshare.wait().unwrap().code(), Some(128 + signal as i32));
}
