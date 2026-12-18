//! OS-level confinement (Landlock on Linux), applied under `--sandbox` on top of the in-process checks.
//!
//! It enforces only what the kernel can express reliably: filesystem writes, TCP network
//! and process execution. Reads stay open so the dynamic loader, locale data and input files keep working.
//! Network is all or nothing, since Landlock cannot filter by host.

use std::path::{Path, PathBuf};

/// What the process may still do after confinement.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Policy {
    /// Allow writing anywhere.
    pub write_all: bool,
    /// Directories or files that may be written when `write_all` is false.
    pub write_paths: Vec<PathBuf>,
    /// Allow network access.
    pub net: bool,
    /// Allow executing external programs.
    pub run: bool,
}

impl Policy {
    /// Whether the policy forbids nothing, so applying it can be skipped.
    fn is_unrestricted(&self) -> bool {
        self.write_all && self.net && self.run
    }
}

/// Resolves `path` to an absolute form. A path that does not exist yet resolves through its parent.
fn resolve(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }

    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());

    match (abs.parent().and_then(|p| p.canonicalize().ok()), abs.file_name()) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => abs,
    }
}

/// Confines the current process and every thread and child it creates from now on.
/// Returns a warning when the OS cannot fully enforce the policy. The in-process checks still apply.
pub(crate) fn apply(policy: &Policy) -> Option<String> {
    if policy.is_unrestricted() {
        return None;
    }

    let mut policy = policy.clone();

    policy.write_paths = policy.write_paths.iter().map(|p| resolve(p)).collect();
    #[cfg(target_os = "linux")]
    let result = linux::apply(&policy);
    #[cfg(not(target_os = "linux"))]
    let result = unsupported::apply(&policy);
    result.err()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Policy;
    use landlock::{
        ABI, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, RestrictionStatus, Ruleset,
        RulesetAttr, RulesetCreatedAttr, RulesetStatus,
    };

    pub(super) fn apply(policy: &Policy) -> Result<(), String> {
        let err = |e: &dyn std::fmt::Display| e.to_string();
        let write = AccessFs::from_write(ABI::V3);
        let mut handled = AccessFs::from_write(ABI::V3);

        if !policy.run {
            handled |= AccessFs::Execute;
        }

        let mut ruleset = Ruleset::default()
            .set_compatibility(CompatLevel::BestEffort)
            .handle_access(handled)
            .map_err(|e| err(&e))?;

        if !policy.net {
            ruleset = ruleset
                .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)
                .map_err(|e| err(&e))?;
        }

        let mut created = ruleset.create().map_err(|e| err(&e))?;
        let mut grant: Vec<&std::path::Path> = vec![];

        if policy.write_all {
            grant.push(std::path::Path::new("/"));
        } else {
            grant.push(std::path::Path::new("/dev/null"));
            grant.push(std::path::Path::new("/dev/tty"));
            grant.extend(policy.write_paths.iter().map(|p| p.as_path()));
        }

        for path in grant {
            // A target that does not exist yet (such as a new output file) is covered through its directory.
            let target = if path.exists() { Some(path) } else { path.parent() };
            let Some(Ok(fd)) = target.map(PathFd::new) else {
                continue;
            };
            created = created
                .set_compatibility(CompatLevel::BestEffort)
                .add_rule(PathBeneath::new(fd, write))
                .map_err(|e| err(&e))?;
        }

        let status: RestrictionStatus = created.restrict_self().map_err(|e| err(&e))?;

        match status.ruleset {
            RulesetStatus::NotEnforced => Err("this kernel does not support Landlock".to_string()),
            RulesetStatus::PartiallyEnforced => {
                Err("this kernel only supports part of the Landlock restrictions".to_string())
            }
            RulesetStatus::FullyEnforced => Ok(()),
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod unsupported {
    use super::Policy;

    pub(super) fn apply(_: &Policy) -> Result<(), String> {
        Err("OS-level sandbox is only supported on Linux".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrestricted_policy_is_a_noop() {
        let p = Policy {
            write_all: true,
            net: true,
            run: true,
            ..Default::default()
        };
        assert!(apply(&p).is_none());
    }

    /// Re-runs this test binary as a confined child, because confinement is irreversible.
    #[cfg(target_os = "linux")]
    #[test]
    fn kernel_blocks_write_net_and_exec() {
        const CHILD: &str = "MQ_OS_SANDBOX_TEST_CHILD";
        if let Ok(dir) = std::env::var(CHILD) {
            let dir = PathBuf::from(dir);
            let policy = Policy {
                write_paths: vec![dir.join("allowed")],
                ..Default::default()
            };
            if let Some(e) = apply(&policy) {
                println!("UNSUPPORTED {e}");
                return;
            }
            let allowed = std::fs::write(dir.join("allowed/ok.txt"), "x").is_ok();
            let denied = std::fs::write(dir.join("denied.txt"), "x").is_err();
            let net = std::net::TcpStream::connect("127.0.0.1:9")
                .is_err_and(|e| e.kind() != std::io::ErrorKind::ConnectionRefused);
            let exec = std::process::Command::new("/bin/echo").arg("x").output().is_err();
            println!("RESULT {allowed} {denied} {net} {exec}");
            return;
        }

        let dir = std::env::temp_dir().join(format!("mq-os-sandbox-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("allowed")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "os_sandbox::tests::kernel_blocks_write_net_and_exec",
                "--nocapture",
            ])
            .env(CHILD, &dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let _ = std::fs::remove_dir_all(&dir);
        if stdout.contains("UNSUPPORTED") {
            // Skipping locally is fine, but CI must prove the kernel actually enforces.
            assert!(
                std::env::var_os("CI").is_none(),
                "OS sandbox unsupported on this CI runner: {stdout}"
            );
            return;
        }
        assert!(
            stdout.contains("RESULT true true true true"),
            "unexpected child output: {stdout}"
        );
    }

    /// The in-process checks are fully open here, so only the kernel can stop these calls.
    #[cfg(target_os = "linux")]
    #[test]
    fn kernel_blocks_builtins_when_in_process_checks_are_bypassed() {
        const CHILD: &str = "MQ_OS_SANDBOX_BYPASS_CHILD";
        if let Ok(dir) = std::env::var(CHILD) {
            let dir = PathBuf::from(dir);
            let policy = Policy {
                write_paths: vec![dir.join("allowed")],
                ..Default::default()
            };
            if let Some(e) = apply(&policy) {
                println!("UNSUPPORTED {e}");
                return;
            }
            let mut engine = mq_lang::DefaultEngine::default();
            engine.set_io(mq_syntax::Shared::new(
                mq_lang::SandboxedIo::new(mq_lang::NativeIo::default()).allow_all(),
            ));
            engine.load_builtin_module();
            let mut run = |code: String| engine.eval(&code, std::iter::once(mq_lang::RuntimeValue::NONE)).is_ok();
            let allowed = run(format!(
                r#"write_file("{}", "x")"#,
                dir.join("allowed/ok.txt").display()
            ));
            let denied = !run(format!(r#"write_file("{}", "x")"#, dir.join("denied.txt").display()));
            let exec = !run(r#"system("/bin/echo x")"#.to_string());
            println!("RESULT {allowed} {denied} {exec}");
            return;
        }

        let dir = std::env::temp_dir().join(format!("mq-os-sandbox-bypass-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("allowed")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "os_sandbox::tests::kernel_blocks_builtins_when_in_process_checks_are_bypassed",
                "--nocapture",
            ])
            .env(CHILD, &dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let _ = std::fs::remove_dir_all(&dir);
        if stdout.contains("UNSUPPORTED") {
            assert!(
                std::env::var_os("CI").is_none(),
                "OS sandbox unsupported on this CI runner: {stdout}"
            );
            return;
        }
        assert!(
            stdout.contains("RESULT true true true"),
            "unexpected child output: {stdout}"
        );
    }
}
