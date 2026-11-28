//! OS-level confinement (`--os-sandbox`), applied on top of the in-process permission checks.
//!
//! It enforces only what the kernel can express reliably: filesystem writes, outbound network
//! and process execution. Reads stay open so the dynamic loader, locale data and input files keep working.

use miette::miette;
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
/// Fails closed: an unsupported platform or kernel is an error, never a silent no-op.
pub(crate) fn apply(policy: &Policy) -> miette::Result<()> {
    if policy.is_unrestricted() {
        return Ok(());
    }
    let mut policy = policy.clone();
    policy.write_paths = policy.write_paths.iter().map(|p| resolve(p)).collect();
    imp::apply(&policy).map_err(|e| miette!("--os-sandbox could not be enabled: {e}"))
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Policy;
    use std::ffi::{CStr, CString, c_char, c_int};

    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
        fn sandbox_free_error(errorbuf: *mut c_char);
    }

    fn quote(path: &std::path::Path) -> String {
        let s = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{s}\"")
    }

    /// Renders a Seatbelt profile. The last matching rule wins, so allows follow the denies.
    pub(super) fn profile(policy: &Policy) -> String {
        let mut out = String::from("(version 1)\n(allow default)\n");
        if !policy.net {
            out.push_str("(deny network*)\n");
        }
        if !policy.run {
            out.push_str("(deny process-exec*)\n");
        }
        if !policy.write_all {
            out.push_str("(deny file-write*)\n");
            out.push_str("(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\"))\n");
            for p in &policy.write_paths {
                out.push_str(&format!("(allow file-write* (subpath {}))\n", quote(p)));
            }
        }
        out
    }

    pub(super) fn apply(policy: &Policy) -> Result<(), String> {
        let profile = CString::new(profile(policy)).map_err(|e| e.to_string())?;
        let mut err: *mut c_char = std::ptr::null_mut();
        // SAFETY: `profile` is a valid NUL-terminated string and `err` is a valid out-pointer.
        // flags = 0 means `profile` is the profile text itself.
        let rc = unsafe { sandbox_init(profile.as_ptr(), 0, &mut err) };
        if rc == 0 {
            return Ok(());
        }
        let msg = if err.is_null() {
            "sandbox_init failed".to_string()
        } else {
            // SAFETY: on failure `err` points to a NUL-terminated message owned by libsandbox.
            let m = unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned();
            unsafe { sandbox_free_error(err) };
            m
        };
        Err(msg)
    }
}

#[cfg(target_os = "linux")]
mod imp {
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
        // Filesystem rights degrade gracefully on older kernels. Network rights are required.
        let mut ruleset = Ruleset::default()
            .set_compatibility(CompatLevel::BestEffort)
            .handle_access(handled)
            .map_err(|e| err(&e))?;
        if !policy.net {
            ruleset = ruleset
                .set_compatibility(CompatLevel::HardRequirement)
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
        if status.ruleset == RulesetStatus::NotEnforced {
            return Err("this kernel does not support Landlock".to_string());
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::Policy;

    pub(super) fn apply(_: &Policy) -> Result<(), String> {
        Err("only supported on Linux and macOS".to_string())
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
        assert!(apply(&p).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn profile_denies_what_is_not_granted() {
        let p = Policy {
            write_paths: vec![PathBuf::from("/tmp/a\"b")],
            ..Default::default()
        };
        let s = imp::profile(&p);
        assert!(s.contains("(deny network*)"));
        assert!(s.contains("(deny process-exec*)"));
        assert!(s.contains("(allow file-write* (subpath \"/tmp/a\\\"b\"))"));
        let all = imp::profile(&Policy {
            write_all: true,
            net: true,
            run: true,
            ..Default::default()
        });
        assert!(!all.contains("deny"));
    }

    /// Re-runs this test binary as a confined child, because confinement is irreversible.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn kernel_blocks_write_net_and_exec() {
        const CHILD: &str = "MQ_OS_SANDBOX_TEST_CHILD";
        if let Ok(dir) = std::env::var(CHILD) {
            let dir = PathBuf::from(dir);
            let policy = Policy {
                write_paths: vec![dir.join("allowed")],
                ..Default::default()
            };
            if let Err(e) = apply(&policy) {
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
}
