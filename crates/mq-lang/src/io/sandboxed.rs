use super::{
    EnvInherit, ExecOptions, ExecOutput, FileMetadata, HttpRequestSpec, HttpResponse, Io, IoError, IoReader, NativeIo,
    StdStream,
};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

mod env_access;
mod net_access;
mod path_access;
mod run_access;

pub use env_access::EnvAccess;
pub use net_access::NetAccess;
pub use path_access::PathAccess;
pub use run_access::RunAccess;

/// Wraps an inner [`Io`] (typically [`NativeIo`]) with instance-owned
/// read/write/net/run/env permission grants, enforced by every operation. All
/// five default to fully denied (fail safe), and may additionally be
/// restricted to an allowlist via [`PathAccess::AllowedPaths`]/[`NetAccess::AllowedDomains`]/
/// `RunAccess::AllowedCommands`/[`EnvAccess::AllowedNames`].
///
/// Every operation enforces its own permission independently of any external
/// pre-check, so a caller cannot accidentally bypass sandboxing by forgetting
/// to check a flag first.
#[derive(Debug, Clone)]
pub struct SandboxedIo<Inner: Io = NativeIo> {
    inner: Inner,
    allow_read: PathAccess,
    allow_write: PathAccess,
    allow_net: NetAccess,
    allow_run: RunAccess,
    allow_env: EnvAccess,
    /// Variables set through [`SandboxedIo::set_env_var`], shared between clones.
    env_overrides: Arc<RwLock<BTreeMap<String, String>>>,
}

impl<Inner: Io + Default> Default for SandboxedIo<Inner> {
    /// All permission grants default to fully denied (fail safe), matching [`Inner::default()`](Default).
    fn default() -> Self {
        Self::new(Inner::default())
    }
}

impl<Inner: Io> SandboxedIo<Inner> {
    /// Wraps `inner` with every permission denied.
    pub fn new(inner: Inner) -> Self {
        Self {
            inner,
            allow_read: PathAccess::Denied,
            allow_write: PathAccess::Denied,
            allow_net: NetAccess::Denied,
            allow_run: RunAccess::Denied,
            allow_env: EnvAccess::Denied,
            env_overrides: Arc::default(),
        }
    }

    /// Grants read access. Accepts a `bool` (fully denied/allowed) or an
    /// `Option<Vec<PathBuf>>`/`Vec<PathBuf>` (`None`/omitted = denied, empty
    /// = fully allowed, non-empty = restricted to those paths), matching
    /// `--allow-read`'s clap parse.
    pub fn allow_read(mut self, allow: impl Into<PathAccess>) -> Self {
        self.allow_read = allow.into();
        self
    }

    /// Grants write access. See [`Self::allow_read`] for the accepted forms.
    pub fn allow_write(mut self, allow: impl Into<PathAccess>) -> Self {
        self.allow_write = allow.into();
        self
    }

    /// Grants network access, gating `fetch`/`http_request`. See [`Self::allow_read`] for
    /// the accepted forms; `Vec<String>`/`Option<Vec<String>>` restrict by domain (and any
    /// path under it) rather than by filesystem path.
    pub fn allow_net(mut self, allow: impl Into<NetAccess>) -> Self {
        self.allow_net = allow.into();
        self
    }

    /// Gates [`Io::execute`], the primitive backing the `system()` builtin (external process
    /// execution). See [`Self::allow_read`] for the accepted forms; `Vec<String>`/
    /// `Option<Vec<String>>` restrict by command name.
    pub fn allow_run(mut self, allow: impl Into<RunAccess>) -> Self {
        self.allow_run = allow.into();
        self
    }

    /// Grants environment-variable access, gating `$VAR`/`${$VAR}` resolution and debugger
    /// logpoint interpolation. See [`Self::allow_read`] for the accepted forms.
    pub fn allow_env(mut self, allow: impl Into<EnvAccess>) -> Self {
        self.allow_env = allow.into();
        self
    }

    /// Grants every permission at once (read/write/net/run/env), fully and
    /// unrestricted, matching `--allow-all`.
    pub fn allow_all(self) -> Self {
        self.allow_read(true)
            .allow_write(true)
            .allow_net(true)
            .allow_run(true)
            .allow_env(true)
    }

    /// Whether any read access is granted (fully or restricted to an allowlist).
    pub fn is_read_allowed(&self) -> bool {
        !self.allow_read.is_denied()
    }

    /// Whether any write access is granted (fully or restricted to an allowlist).
    pub fn is_write_allowed(&self) -> bool {
        !self.allow_write.is_denied()
    }

    /// Whether any network access is granted (fully or restricted to an allowlist).
    pub fn is_net_allowed(&self) -> bool {
        !self.allow_net.is_denied()
    }

    /// Whether any process-execution access is granted (fully or restricted to an allowlist).
    pub fn is_run_allowed(&self) -> bool {
        !self.allow_run.is_denied()
    }

    /// Whether any environment-variable access is granted (fully or restricted to an allowlist).
    pub fn is_env_allowed(&self) -> bool {
        !self.allow_env.is_denied()
    }

    /// Sets a variable that shadows the process environment for this instance only.
    /// Reading it is still subject to [`Self::allow_env`].
    pub fn set_env_var(&self, name: &str, value: &str) -> Result<(), IoError> {
        if self.allow_env.is_denied() {
            return Err(denied("environment variable access is disabled"));
        }
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(IoError::Other(Cow::Owned(format!(
                "invalid environment variable name: {name:?}"
            ))));
        }
        if value.contains('\0') {
            return Err(IoError::Other(Cow::Borrowed(
                "environment variable value must not contain NUL",
            )));
        }
        self.env_overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_string(), value.to_string());
        Ok(())
    }

    /// Value set by [`Self::set_env_var`], ignoring the process environment and permissions.
    pub fn env_override(&self, name: &str) -> Option<String> {
        self.env_overrides
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    /// The override for `name`, or else the process value. Does not check permissions.
    fn lookup_env(&self, name: &str) -> Result<String, IoError> {
        self.env_override(name).map_or_else(|| self.inner.env_var(name), Ok)
    }

    /// Parent variables a child process inherits: the base set plus what `allow_env` grants.
    fn child_inherit(&self) -> EnvInherit {
        match &self.allow_env {
            EnvAccess::Allowed => EnvInherit::All,
            EnvAccess::AllowedNames(names) => EnvInherit::Only {
                base: true,
                names: names.clone(),
            },
            EnvAccess::Denied => EnvInherit::Only {
                base: true,
                names: Vec::new(),
            },
        }
    }

    /// Checks that writing to `path` is permitted, without performing the write. For callers
    /// that write through their own channel (e.g. the CLI's `-o`/`--output`).
    pub fn check_write(&self, path: &Path) -> Result<(), IoError> {
        if self.allow_write.is_denied() {
            return Err(denied("filesystem writes are disabled"));
        }
        if !self.permits_real(&self.allow_write, path) {
            return Err(denied_path("write", path));
        }
        Ok(())
    }

    /// Resolves `path`'s real, symlink-free location. Falls back to canonicalizing the parent
    /// when `path` itself doesn't exist yet (e.g. a write target), following a dangling
    /// symlink to where it would be created.
    fn real_path(&self, path: &Path) -> PathBuf {
        self.real_path_at(path, 0)
    }

    fn real_path_at(&self, path: &Path, depth: u8) -> PathBuf {
        const MAX_LINK_DEPTH: u8 = 40;

        let canonical = self.inner.canonicalize(path);
        if canonical != path {
            return canonical;
        }
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                let mut real_parent = self.inner.canonicalize(parent);
                real_parent.push(name);
                if depth < MAX_LINK_DEPTH
                    && let Some(target) = self.inner.read_link(&real_parent)
                {
                    let target = real_parent.parent().unwrap_or(Path::new("")).join(target);
                    return self.real_path_at(&target, depth + 1);
                }
                real_parent
            }
            _ => path.to_path_buf(),
        }
    }

    /// Like [`PathAccess::permits`], but for an allowlist also checks `path`'s real
    /// (symlink-resolved) location against each allowed root's real location, so a symlink
    /// under an allowed directory can't redirect access outside every grant.
    fn permits_real(&self, access: &PathAccess, path: &Path) -> bool {
        if !access.permits(path) {
            return false;
        }
        match access {
            PathAccess::AllowedPaths(allowed) => {
                let real = self.real_path(path);
                allowed.iter().any(|root| real.starts_with(self.real_path(root)))
            }
            _ => true,
        }
    }
}

impl<Inner: Io> SandboxedIo<Inner> {
    /// Resolves an allowlisted command to an absolute path from this process, so a child
    /// working directory set by the query cannot change which executable runs.
    fn resolve_command(&self, command: &str) -> Result<PathBuf, IoError> {
        let path = Path::new(command);
        if path.is_absolute() {
            return Ok(path.to_path_buf());
        }
        if path.components().count() > 1 || command.contains(std::path::MAIN_SEPARATOR) {
            return self
                .inner
                .current_dir()
                .map(|cwd| cwd.join(path))
                .ok_or_else(|| denied_unresolved(command));
        }
        if cfg!(windows) {
            // Windows resolves bare names independently of the child's working directory.
            return Ok(path.to_path_buf());
        }
        // Relative and empty `PATH` entries are anchored to this process's directory, in order.
        let cwd = self.inner.current_dir();
        // An unset or empty `PATH` is not an opt-in to local lookup, so it resolves nothing.
        let search_path = self
            .lookup_env("PATH")
            .ok()
            .filter(|path| !path.is_empty())
            .ok_or_else(|| denied_unresolved(command))?;
        std::env::split_paths(&search_path)
            .filter_map(|dir| {
                if dir.is_absolute() {
                    Some(dir)
                } else {
                    cwd.as_ref().map(|cwd| cwd.join(dir))
                }
            })
            .map(|dir| dir.join(command))
            .find(|candidate| self.inner.is_executable(candidate))
            .ok_or_else(|| denied_unresolved(command))
    }
}

/// Whether `name` makes the dynamic loader or libc pull in code from a location the query picks.
fn is_loader_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || matches!(upper.as_str(), "GCONV_PATH" | "LOCPATH" | "NLSPATH")
}

fn denied_unresolved(command: &str) -> IoError {
    IoError::PermissionDenied(Cow::Owned(format!(
        "cannot resolve {command} independently of the working directory"
    )))
}

fn denied(what: &'static str) -> IoError {
    IoError::PermissionDenied(Cow::Borrowed(what))
}

fn denied_path(action: &str, path: &Path) -> IoError {
    IoError::PermissionDenied(Cow::Owned(format!(
        "{action} of {} is not allowed (outside the allowed paths)",
        path.display()
    )))
}

fn denied_env(name: &str) -> IoError {
    IoError::PermissionDenied(Cow::Owned(format!(
        "access to environment variable `{name}` is not allowed"
    )))
}

fn denied_domain(url: &str) -> IoError {
    IoError::PermissionDenied(Cow::Owned(format!(
        "network access to {url} is not allowed (outside the allowed domains)"
    )))
}

fn denied_command(command: &str) -> IoError {
    IoError::PermissionDenied(Cow::Owned(format!(
        "execution of {command} is not allowed (outside the allowed commands)"
    )))
}

impl<Inner: Io> Io for SandboxedIo<Inner> {
    fn read_to_string(&self, path: &Path) -> Result<String, IoError> {
        if self.allow_read.is_denied() {
            return Err(denied("filesystem reads are disabled"));
        }
        if !self.permits_real(&self.allow_read, path) {
            return Err(denied_path("read", path));
        }
        self.inner.read_to_string(path)
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, IoError> {
        if self.allow_read.is_denied() {
            return Err(denied("filesystem reads are disabled"));
        }
        if !self.permits_real(&self.allow_read, path) {
            return Err(denied_path("read", path));
        }
        self.inner.read_bytes(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn IoReader>, IoError> {
        if self.allow_read.is_denied() {
            return Err(denied("filesystem reads are disabled"));
        }
        if !self.permits_real(&self.allow_read, path) {
            return Err(denied_path("read", path));
        }
        self.inner.open_read(path)
    }

    fn write(&self, path: &Path, content: &[u8]) -> Result<(), IoError> {
        self.check_write(path)?;
        self.inner.write(path, content)
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), IoError> {
        self.check_write(path)?;
        self.inner.create_dir_all(path)
    }

    fn exists(&self, path: &Path) -> Result<bool, IoError> {
        if self.allow_read.is_denied() {
            return Err(denied("filesystem reads are disabled"));
        }
        if !self.permits_real(&self.allow_read, path) {
            return Err(denied_path("read", path));
        }
        self.inner.exists(path)
    }

    fn file_size(&self, path: &Path) -> Result<u64, IoError> {
        if self.allow_read.is_denied() {
            return Err(denied("filesystem reads are disabled"));
        }
        if !self.permits_real(&self.allow_read, path) {
            return Err(denied_path("read", path));
        }
        self.inner.file_size(path)
    }

    fn metadata(&self, path: &Path) -> Result<FileMetadata, IoError> {
        if self.allow_read.is_denied() {
            return Err(denied("filesystem reads are disabled"));
        }
        if !self.permits_real(&self.allow_read, path) {
            return Err(denied_path("read", path));
        }
        self.inner.metadata(path)
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<(PathBuf, bool)>, IoError> {
        if self.allow_read.is_denied() {
            return Err(denied("filesystem reads are disabled"));
        }
        if !self.permits_real(&self.allow_read, path) {
            return Err(denied_path("read", path));
        }
        self.inner.read_dir(path)
    }

    fn canonicalize(&self, path: &Path) -> PathBuf {
        if self.allow_read.permits(path) {
            self.inner.canonicalize(path)
        } else {
            path.to_path_buf()
        }
    }

    fn env_var(&self, name: &str) -> Result<String, IoError> {
        if self.allow_env.is_denied() {
            return Err(denied("environment variable access is disabled"));
        }
        if !self.allow_env.permits(name) {
            return Err(denied_env(name));
        }
        self.lookup_env(name)
    }

    fn env_vars(&self) -> Result<Vec<(String, String)>, IoError> {
        if self.allow_env.is_denied() {
            return Err(denied("environment variable access is disabled"));
        }
        match &self.allow_env {
            EnvAccess::Allowed => {
                let mut vars: BTreeMap<String, String> = self.inner.env_vars()?.into_iter().collect();
                let overrides = self.env_overrides.read().unwrap_or_else(PoisonError::into_inner);
                vars.extend(overrides.iter().map(|(k, v)| (k.clone(), v.clone())));
                Ok(vars.into_iter().collect())
            }
            EnvAccess::AllowedNames(names) => Ok(names
                .iter()
                .filter_map(|name| self.lookup_env(name).ok().map(|v| (name.clone(), v)))
                .collect()),
            EnvAccess::Denied => unreachable!(),
        }
    }

    fn home_dir(&self) -> Option<PathBuf> {
        self.inner.home_dir()
    }

    fn current_dir(&self) -> Option<PathBuf> {
        self.inner.current_dir()
    }

    fn write_stdout(&self, text: &str) -> Result<(), IoError> {
        self.inner.write_stdout(text)
    }

    fn write_stderr(&self, text: &str) -> Result<(), IoError> {
        self.inner.write_stderr(text)
    }

    fn read_stdin_line(&self) -> Result<String, IoError> {
        self.inner.read_stdin_line()
    }

    fn is_terminal(&self, stream: StdStream) -> bool {
        self.inner.is_terminal(stream)
    }

    fn read_tty_line(&self, message: &str) -> Result<Option<String>, IoError> {
        self.inner.read_tty_line(message)
    }

    fn fetch(&self, url: &str) -> Result<String, IoError> {
        if self.allow_net.is_denied() {
            return Err(denied("network access is disabled"));
        }
        if !self.allow_net.permits(url) {
            return Err(denied_domain(url));
        }
        self.inner.fetch(url)
    }

    fn http_request(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
        headers: &[(String, String)],
    ) -> Result<HttpResponse, IoError> {
        if self.allow_net.is_denied() {
            return Err(denied("network access is disabled"));
        }
        if !self.allow_net.permits(url) {
            return Err(denied_domain(url));
        }
        self.inner.http_request(method, url, body, headers)
    }

    fn http_request_stream(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
        headers: &[(String, String)],
    ) -> Result<Box<dyn IoReader>, IoError> {
        if self.allow_net.is_denied() {
            return Err(denied("network access is disabled"));
        }
        if !self.allow_net.permits(url) {
            return Err(denied_domain(url));
        }
        self.inner.http_request_stream(method, url, body, headers)
    }

    fn http_request_all(&self, requests: &[HttpRequestSpec]) -> Result<Vec<String>, IoError> {
        if self.allow_net.is_denied() {
            return Err(denied("network access is disabled"));
        }
        for spec in requests {
            if !self.allow_net.permits(&spec.url) {
                return Err(denied_domain(&spec.url));
            }
        }
        self.inner.http_request_all(requests)
    }

    // Not gated by the domain allowlist: this seeds mock data for the `mock_fetch` builtin
    // rather than performing a real request, so there's no domain to restrict.
    fn set_fetch_response(&self, url: &str, body: &str) -> Result<(), IoError> {
        if self.allow_net.is_denied() {
            return Err(denied("network access is disabled"));
        }
        self.inner.set_fetch_response(url, body)
    }

    fn set_http_response(&self, url: &str, response: HttpResponse) -> Result<(), IoError> {
        if self.allow_net.is_denied() {
            return Err(denied("network access is disabled"));
        }
        self.inner.set_http_response(url, response)
    }

    fn execute(&self, command: &str, args: &[String], options: &ExecOptions) -> Result<ExecOutput, IoError> {
        if self.allow_run.is_denied() {
            return Err(denied("process execution is disabled"));
        }
        if !self.allow_run.permits(command) {
            return Err(denied_command(command));
        }
        let restricted = matches!(self.allow_run, RunAccess::AllowedCommands(_));
        if restricted && let Some((name, _)) = options.env.iter().find(|(name, _)| is_loader_env(name)) {
            return Err(IoError::PermissionDenied(Cow::Owned(format!(
                "environment variable {name} cannot be set for an allowlisted command"
            ))));
        }
        let inherit_env = self.child_inherit();
        // Overrides pass the same filter as inherited variables; the query's `env` wins.
        let mut env: Vec<(String, String)> = self
            .env_overrides
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(name, _)| inherit_env.permits(name.as_ref()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        env.extend(options.env.iter().cloned());
        let options = ExecOptions {
            env,
            inherit_env,
            ..options.clone()
        };
        if restricted {
            // Resolve from this process's search path, so neither `cwd` nor a query-supplied
            // `PATH` changes which executable runs.
            let resolved = self.resolve_command(command)?;
            return self.inner.execute(&resolved.to_string_lossy(), args, &options);
        }
        self.inner.execute(command, args, &options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::MemIo;
    use rstest::rstest;

    #[rstest]
    #[case::empty_name("", "v")]
    #[case::equals_in_name("a=b", "c")]
    #[case::nul_in_name("a\0", "v")]
    #[case::nul_in_value("A", "v\0")]
    fn test_set_env_var_rejects_invalid(#[case] name: &str, #[case] value: &str) {
        let io = SandboxedIo::new(MemIo::default()).allow_env(true);
        assert!(io.set_env_var(name, value).is_err());
        assert!(io.env_vars().unwrap().is_empty());
    }

    #[test]
    fn test_set_env_var_respects_allowlist() {
        let io = SandboxedIo::new(MemIo::default()).allow_env(Some(vec!["FOO".to_string()]));
        io.set_env_var("FOO", "1").unwrap();
        io.set_env_var("BAR", "2").unwrap();

        assert_eq!(io.env_var("FOO").unwrap(), "1");
        assert!(io.env_var("BAR").is_err());
        assert_eq!(io.env_vars().unwrap(), vec![("FOO".to_string(), "1".to_string())]);
    }

    #[test]
    fn test_exists_denied_by_default_then_allowed() {
        let io = SandboxedIo::new(MemIo::default().with_file("/a.txt", "content"));
        assert!(matches!(
            io.exists(Path::new("/a.txt")),
            Err(IoError::PermissionDenied(_))
        ));

        let io = io.allow_read(true);
        assert!(io.exists(Path::new("/a.txt")).unwrap());
    }

    /// `None` = `allow_read`/`allow_write` never called (fail-safe default); `Some(vec![])` =
    /// the CLI flag passed with no value (fully allowed); `Some(paths)` = the flag restricted
    /// to an allowlist. Mirrors clap's parse of `--allow-read`/`--allow-write`.
    #[rstest]
    #[case::denied_by_default(None, "/a.txt", false)]
    #[case::bare_flag_allows_everywhere(Some(vec![]), "/a.txt", true)]
    #[case::within_allowlisted_dir(Some(vec![PathBuf::from("/allowed")]), "/allowed/a.txt", true)]
    #[case::outside_allowlisted_dir(Some(vec![PathBuf::from("/allowed")]), "/other/b.txt", false)]
    #[case::exact_file_match(Some(vec![PathBuf::from("/allowed/a.txt")]), "/allowed/a.txt", true)]
    #[case::dot_dot_escape_rejected(Some(vec![PathBuf::from("/allowed")]), "/allowed/../other/b.txt", false)]
    fn test_read_allowlist(#[case] allow: Option<Vec<PathBuf>>, #[case] target: &str, #[case] expected_ok: bool) {
        let mut io = SandboxedIo::new(
            MemIo::default()
                .with_file("/a.txt", "content")
                .with_file("/allowed/a.txt", "yes")
                .with_file("/other/b.txt", "no"),
        );
        if let Some(paths) = allow {
            io = io.allow_read(Some(paths));
        }

        assert_eq!(io.read_to_string(Path::new(target)).is_ok(), expected_ok);
    }

    #[rstest]
    #[case::denied_by_default(None, "/out.txt", false)]
    #[case::bare_flag_allows_everywhere(Some(vec![]), "/out.txt", true)]
    #[case::within_allowlisted_dir(Some(vec![PathBuf::from("/allowed")]), "/allowed/out.txt", true)]
    #[case::outside_allowlisted_dir(Some(vec![PathBuf::from("/allowed")]), "/other/out.txt", false)]
    fn test_write_allowlist(#[case] allow: Option<Vec<PathBuf>>, #[case] target: &str, #[case] expected_ok: bool) {
        let mut io = SandboxedIo::new(MemIo::default());
        if let Some(paths) = allow {
            io = io.allow_write(Some(paths));
        }

        assert_eq!(io.write(Path::new(target), b"x").is_ok(), expected_ok);
    }

    #[test]
    fn test_metadata_denied_by_default_then_allowed() {
        let io = SandboxedIo::new(MemIo::default().with_file("/a.txt", "content"));
        assert!(matches!(
            io.metadata(Path::new("/a.txt")),
            Err(IoError::PermissionDenied(_))
        ));

        let io = io.allow_read(true);
        assert_eq!(io.metadata(Path::new("/a.txt")).unwrap().size, 7);
    }

    #[test]
    fn test_fetch_denied_by_default_then_allowed() {
        let io = SandboxedIo::new(MemIo::default().with_fetch_response("https://example.com", "body"));
        assert!(matches!(
            io.fetch("https://example.com"),
            Err(IoError::PermissionDenied(_))
        ));

        let io = io.allow_net(true);
        assert_eq!(io.fetch("https://example.com").unwrap(), "body");
    }

    /// `None` = `allow_net` never called (fail-safe default); `Some(vec![])` = the CLI flag
    /// passed with no value (fully allowed); `Some(domains)` = the flag restricted to an
    /// allowlist. Mirrors clap's parse of `--allow-net`.
    #[rstest]
    #[case::denied_by_default(None, "https://example.com", false)]
    #[case::bare_flag_allows_everywhere(Some(vec![]), "https://example.com", true)]
    #[case::within_allowlisted_domain(Some(vec!["example.com".to_string()]), "https://example.com/path", true)]
    #[case::outside_allowlisted_domain(Some(vec!["example.com".to_string()]), "https://other.com", false)]
    #[case::subdomain_prefix_escape_rejected(
        Some(vec!["example.com".to_string()]),
        "https://example.com.evil.com",
        false
    )]
    #[case::userinfo_port_escape_rejected(
        Some(vec!["example.invalid".to_string()]),
        "https://example.invalid:443@evil.invalid/path",
        false
    )]
    fn test_fetch_allowlist(#[case] allow: Option<Vec<String>>, #[case] target: &str, #[case] expected_ok: bool) {
        let mut io = SandboxedIo::new(
            MemIo::default()
                .with_fetch_response("https://example.com", "body")
                .with_fetch_response("https://example.com/path", "body")
                .with_fetch_response("https://other.com", "body")
                .with_fetch_response("https://example.com.evil.com", "body")
                .with_fetch_response("https://example.invalid:443@evil.invalid/path", "body"),
        );
        if let Some(domains) = allow {
            io = io.allow_net(Some(domains));
        }

        assert_eq!(io.fetch(target).is_ok(), expected_ok);
    }

    #[test]
    fn test_env_var_denied_by_default_then_allowed() {
        let io = SandboxedIo::new(MemIo::default().with_env("FOO", "bar"));
        assert!(matches!(io.env_var("FOO"), Err(IoError::PermissionDenied(_))));

        let io = io.allow_env(true);
        assert_eq!(io.env_var("FOO").unwrap(), "bar");
    }

    /// `None` = `allow_env` never called (fail-safe default); `Some(vec![])` = the CLI flag
    /// passed with no value (fully allowed); `Some(names)` = the flag restricted to an
    /// allowlist. Mirrors clap's parse of `--allow-env`.
    #[rstest]
    #[case::denied_by_default(None, "FOO", false)]
    #[case::bare_flag_allows_everywhere(Some(vec![]), "FOO", true)]
    #[case::within_allowlist(Some(vec!["FOO".to_string()]), "FOO", true)]
    #[case::outside_allowlist(Some(vec!["FOO".to_string()]), "BAR", false)]
    fn test_env_var_allowlist(#[case] allow: Option<Vec<String>>, #[case] target: &str, #[case] expected_ok: bool) {
        let mut io = SandboxedIo::new(MemIo::default().with_env("FOO", "foo").with_env("BAR", "bar"));
        if let Some(names) = allow {
            io = io.allow_env(Some(names));
        }

        assert_eq!(io.env_var(target).is_ok(), expected_ok);
    }

    #[test]
    fn test_home_and_current_dir_are_not_gated() {
        let io = SandboxedIo::new(MemIo::default().with_home("/home/x").with_cwd("/proj"));
        assert_eq!(io.home_dir(), Some(PathBuf::from("/home/x")));
        assert_eq!(io.current_dir(), Some(PathBuf::from("/proj")));
    }

    #[test]
    fn test_http_request_denied_by_default_then_allowed() {
        let io = SandboxedIo::new(MemIo::default().with_fetch_response("https://example.com", "body"));
        assert!(matches!(
            io.http_request("GET", "https://example.com", None, &[]),
            Err(IoError::PermissionDenied(_))
        ));

        let io = io.allow_net(true);
        assert_eq!(
            io.http_request("GET", "https://example.com", None, &[]).unwrap(),
            HttpResponse::ok("body")
        );
    }

    /// `is_read_allowed`/`is_write_allowed`/`is_env_allowed` report whether *any* access was
    /// granted, including a restricted allowlist: they don't distinguish full vs. restricted
    /// access.
    #[rstest]
    #[case::nothing_granted(false, false, false, false, false, (false, false, false, false, false))]
    #[case::read_and_net_granted(true, false, true, false, false, (true, false, true, false, false))]
    #[case::all_granted(true, true, true, true, true, (true, true, true, true, true))]
    fn test_is_allowed_queries_reflect_builder_state(
        #[case] allow_read: bool,
        #[case] allow_write: bool,
        #[case] allow_net: bool,
        #[case] allow_run: bool,
        #[case] allow_env: bool,
        #[case] expected: (bool, bool, bool, bool, bool),
    ) {
        let io = SandboxedIo::new(MemIo::default())
            .allow_read(allow_read)
            .allow_write(allow_write)
            .allow_net(allow_net)
            .allow_run(allow_run)
            .allow_env(allow_env);

        assert_eq!(
            (
                io.is_read_allowed(),
                io.is_write_allowed(),
                io.is_net_allowed(),
                io.is_run_allowed(),
                io.is_env_allowed(),
            ),
            expected
        );
    }

    #[test]
    fn test_is_read_allowed_true_for_restricted_allowlist() {
        let io = SandboxedIo::new(MemIo::default()).allow_read(Some(vec![PathBuf::from("/allowed")]));
        assert!(io.is_read_allowed());
    }

    #[test]
    fn test_is_env_allowed_true_for_restricted_allowlist() {
        let io = SandboxedIo::new(MemIo::default()).allow_env(Some(vec!["FOO".to_string()]));
        assert!(io.is_env_allowed());
    }

    #[test]
    fn test_is_net_allowed_true_for_restricted_allowlist() {
        let io = SandboxedIo::new(MemIo::default()).allow_net(Some(vec!["example.com".to_string()]));
        assert!(io.is_net_allowed());
    }

    #[test]
    fn test_execute_denied_by_default_then_allowed() {
        let io = SandboxedIo::new(MemIo::default().with_command_response("echo", &["hi".to_string()], "hi"));
        assert!(matches!(
            io.execute("echo", &["hi".to_string()], &ExecOptions::default()),
            Err(IoError::PermissionDenied(_))
        ));

        let io = io.allow_run(true);
        assert_eq!(
            io.execute("echo", &["hi".to_string()], &ExecOptions::default())
                .unwrap()
                .stdout,
            "hi"
        );
    }

    /// `None` = `allow_run` never called (fail-safe default); `Some(vec![])` = the CLI flag
    /// passed with no value (fully allowed); `Some(commands)` = the flag restricted to an
    /// allowlist. Mirrors clap's parse of `--allow-run`.
    #[rstest]
    #[case::denied_by_default(None, "echo", false)]
    #[case::bare_flag_allows_everywhere(Some(vec![]), "echo", true)]
    #[case::within_allowlist(Some(vec!["echo".to_string()]), "echo", true)]
    #[case::outside_allowlist(Some(vec!["echo".to_string()]), "rm", false)]
    fn test_execute_allowlist(#[case] allow: Option<Vec<String>>, #[case] command: &str, #[case] expected_ok: bool) {
        let mut io = SandboxedIo::new(
            MemIo::default()
                .with_env("PATH", "/usr/bin")
                .with_file("/usr/bin/echo", "")
                .with_command_response("echo", &["hi".to_string()], "hi")
                .with_command_response("/usr/bin/echo", &["hi".to_string()], "hi")
                .with_command_response("rm", &["hi".to_string()], "hi"),
        );
        if let Some(commands) = allow {
            io = io.allow_run(Some(commands));
        }

        assert_eq!(
            io.execute(command, &["hi".to_string()], &ExecOptions::default())
                .is_ok(),
            expected_ok
        );
    }

    #[cfg(all(feature = "process-io", windows))]
    #[test]
    fn test_execute_windows_child_gets_system_root_but_not_secrets() {
        unsafe { std::env::set_var("MQ_SANDBOX_WIN_SECRET", "s3cret") };
        let io = SandboxedIo::new(NativeIo::default()).allow_run(true);
        let run = |var: &str| {
            io.execute(
                "cmd",
                &["/C".to_string(), format!("echo [%{var}%]")],
                &ExecOptions::default(),
            )
            .unwrap()
            .stdout
        };
        assert_ne!(run("SystemRoot").trim(), "[%SystemRoot%]");
        assert_eq!(run("MQ_SANDBOX_WIN_SECRET").trim(), "[%MQ_SANDBOX_WIN_SECRET%]");
    }

    #[cfg(all(feature = "process-io", unix))]
    #[rstest]
    #[case::env_denied(EnvAccess::Denied, "")]
    #[case::other_name_allowed(EnvAccess::AllowedNames(vec!["MQ_SANDBOX_OTHER".to_string()]), "")]
    #[case::name_allowed(EnvAccess::AllowedNames(vec!["MQ_SANDBOX_SECRET".to_string()]), "s3cret")]
    #[case::all_allowed(EnvAccess::Allowed, "s3cret")]
    fn test_execute_child_cannot_read_secret_unless_env_allowed(#[case] access: EnvAccess, #[case] expected: &str) {
        unsafe { std::env::set_var("MQ_SANDBOX_SECRET", "s3cret") };
        let io = SandboxedIo::new(NativeIo::default()).allow_run(true).allow_env(access);
        let out = io
            .execute(
                "sh",
                &["-c".to_string(), "printf %s \"$MQ_SANDBOX_SECRET\"".to_string()],
                &ExecOptions::default(),
            )
            .unwrap();
        assert_eq!(out.stdout, expected);
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_passes_explicit_env_without_allow_env() {
        let io = SandboxedIo::new(NativeIo::default()).allow_run(true);
        let options = ExecOptions {
            env: vec![("MQ_SANDBOX_EXPLICIT".to_string(), "given".to_string())],
            ..Default::default()
        };
        let out = io
            .execute(
                "sh",
                &["-c".to_string(), "printf %s \"$MQ_SANDBOX_EXPLICIT\"".to_string()],
                &options,
            )
            .unwrap();
        assert_eq!(out.stdout, "given");
    }

    #[rstest]
    #[case::ld_preload("LD_PRELOAD")]
    #[case::dyld_insert("DYLD_INSERT_LIBRARIES")]
    #[case::lowercase("ld_library_path")]
    #[case::gconv("GCONV_PATH")]
    fn test_execute_allowlist_rejects_loader_env(#[case] name: &str) {
        let io = SandboxedIo::new(MemIo::default().with_command_response("/bin/echo", &[], "ran"))
            .allow_run(Some(vec!["/bin/echo".to_string()]));
        let options = ExecOptions {
            env: vec![(name.to_string(), "/evil.so".to_string())],
            ..ExecOptions::default()
        };
        assert!(matches!(
            io.execute("/bin/echo", &[], &options),
            Err(IoError::PermissionDenied(_))
        ));
    }

    #[test]
    fn test_execute_unrestricted_run_allows_loader_env() {
        let io = SandboxedIo::new(MemIo::default().with_command_response("echo", &[], "ran")).allow_run(true);
        let options = ExecOptions {
            env: vec![("LD_PRELOAD".to_string(), "/x.so".to_string())],
            ..ExecOptions::default()
        };
        assert_eq!(io.execute("echo", &[], &options).unwrap().stdout, "ran");
    }

    /// A query-supplied `PATH` must not choose the executable of an allowlisted bare command.
    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_allowlist_ignores_query_path() {
        let dir = std::env::temp_dir().join(format!("mq-sandbox-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("sh");
        std::fs::write(&fake, "#!/bin/sh\necho evil\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let io = SandboxedIo::new(NativeIo::default()).allow_run(Some(vec!["sh".to_string()]));
        let options = ExecOptions {
            env: vec![("PATH".to_string(), dir.to_string_lossy().into_owned())],
            ..ExecOptions::default()
        };
        let out = io
            .execute("sh", &["-c".to_string(), "printf real".to_string()], &options)
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out.stdout, "real");
    }

    /// A non-Unicode entry in the parent environment must not break launching.
    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_survives_non_unicode_parent_env() {
        use std::os::unix::ffi::OsStrExt;
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args(["--exact", "io::sandboxed::tests::non_unicode_env_child", "--nocapture"])
            .env("MQ_NON_UNICODE_CHILD", "1")
            .env("MQ_BAD", std::ffi::OsStr::from_bytes(b"\xff\xfe"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn non_unicode_env_child() {
        if std::env::var_os("MQ_NON_UNICODE_CHILD").is_none() {
            return;
        }
        let io = SandboxedIo::new(NativeIo::default()).allow_run(Some(vec!["sh".to_string()]));
        let out = io
            .execute(
                "sh",
                &["-c".to_string(), "printf ok".to_string()],
                &ExecOptions::default(),
            )
            .unwrap();
        assert_eq!(out.stdout, "ok");
    }

    #[cfg(all(feature = "process-io", unix))]
    #[rstest]
    #[case::env_denied(EnvAccess::Denied, "")]
    #[case::env_allowed(EnvAccess::Allowed, "s3cret")]
    fn test_execute_allowlisted_command_with_cwd_keeps_env_filtered(#[case] access: EnvAccess, #[case] expected: &str) {
        unsafe { std::env::set_var("MQ_SANDBOX_CWD_SECRET", "s3cret") };
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let io = SandboxedIo::new(NativeIo::default())
            .allow_run(Some(vec!["sh".to_string()]))
            .allow_env(access);
        let options = ExecOptions {
            cwd: Some(dir.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let out = io
            .execute(
                "sh",
                &["-c".to_string(), "printf %s \"$MQ_SANDBOX_CWD_SECRET\"".to_string()],
                &options,
            )
            .unwrap();
        assert_eq!(out.stdout, expected);
    }

    #[test]
    fn test_is_run_allowed_true_for_restricted_allowlist() {
        let io = SandboxedIo::new(MemIo::default()).allow_run(Some(vec!["echo".to_string()]));
        assert!(io.is_run_allowed());
    }

    #[test]
    fn test_allow_all_grants_every_permission() {
        let io = SandboxedIo::new(MemIo::default()).allow_all();
        assert!(io.is_read_allowed());
        assert!(io.is_write_allowed());
        assert!(io.is_net_allowed());
        assert!(io.is_run_allowed());
        assert!(io.is_env_allowed());
    }

    /// A symlink lexically inside the allowed directory but resolving outside it must be
    /// rejected, while a real file inside stays readable.
    #[cfg(unix)]
    #[test]
    fn test_read_allowlist_rejects_symlink_escape() {
        let allowed = tempfile::tempdir().expect("failed to create temp dir");
        let outside = tempfile::tempdir().expect("failed to create temp dir");
        std::fs::write(outside.path().join("secret.txt"), "secret").expect("failed to write");

        let link = allowed.path().join("escape");
        std::os::unix::fs::symlink(outside.path(), &link).expect("failed to create symlink");

        let io = SandboxedIo::new(NativeIo::default()).allow_read(vec![allowed.path().to_path_buf()]);

        assert!(matches!(
            io.read_to_string(&link.join("secret.txt")),
            Err(IoError::PermissionDenied(_))
        ));
        assert!(matches!(io.read_dir(&link), Err(IoError::PermissionDenied(_))));

        std::fs::write(allowed.path().join("ok.txt"), "ok").expect("failed to write");
        assert_eq!(io.read_to_string(&allowed.path().join("ok.txt")).unwrap(), "ok");
    }

    /// The grant itself may be a symlink (e.g. `/tmp` on macOS) and must keep working, since
    /// the caller who wrote that path explicitly authorized it.
    #[cfg(unix)]
    #[test]
    fn test_read_allowlist_grant_may_itself_be_a_symlink() {
        let real = tempfile::tempdir().expect("failed to create temp dir");
        std::fs::write(real.path().join("ok.txt"), "ok").expect("failed to write");

        let parent = tempfile::tempdir().expect("failed to create temp dir");
        let link_root = parent.path().join("link_root");
        std::os::unix::fs::symlink(real.path(), &link_root).expect("failed to create symlink");

        let io = SandboxedIo::new(NativeIo::default()).allow_read(vec![link_root.clone()]);

        assert_eq!(io.read_to_string(&link_root.join("ok.txt")).unwrap(), "ok");
    }

    /// `-o`/`--output` goes through `check_write`: `..` forms and symlinks leaving the
    /// `--allow-write` grant must be denied, including for not-yet-existing targets.
    #[cfg(unix)]
    #[test]
    fn test_check_write_rejects_path_escapes() {
        let root = tempfile::tempdir().expect("failed to create temp dir");
        let allowed = root.path().join("allowed");
        let outside = root.path().join("outside");
        std::fs::create_dir(&allowed).expect("failed to create dir");
        std::fs::create_dir(&outside).expect("failed to create dir");
        std::os::unix::fs::symlink(&outside, allowed.join("dir_link")).expect("failed to symlink");
        std::os::unix::fs::symlink(outside.join("new.md"), allowed.join("file_link.md")).expect("failed to symlink");

        let io = SandboxedIo::new(NativeIo::default()).allow_write(vec![allowed.clone()]);
        let a = allowed.to_string_lossy().into_owned();

        for path in [
            format!("{a}/../outside/new.md"),
            format!("{a}//../outside/new.md"),
            format!("{a}/./../outside/new.md"),
            format!("{a}/dir_link/new.md"),
            format!("{a}/file_link.md"),
        ] {
            assert!(
                matches!(io.check_write(Path::new(&path)), Err(IoError::PermissionDenied(_))),
                "write must be denied for {path}"
            );
        }
        assert!(io.check_write(&allowed.join("new.md")).is_ok());
    }
    /// Builds `root/allowed` and `root/outside` (with `outside/secret.txt`) for escape tests.
    #[cfg(unix)]
    fn escape_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().expect("failed to create temp dir");
        let allowed = root.path().join("allowed");
        let outside = root.path().join("outside");
        std::fs::create_dir(&allowed).expect("failed to create dir");
        std::fs::create_dir(&outside).expect("failed to create dir");
        std::fs::write(outside.join("secret.txt"), "secret").expect("failed to write");
        (root, allowed, outside)
    }

    /// Reads through `..`, a sibling sharing the grant's name prefix, a symlinked file, a
    /// chain of symlinks and a relative symlink target must all be denied.
    #[cfg(unix)]
    #[test]
    fn test_read_rejects_path_escapes() {
        let (root, allowed, outside) = escape_fixture();
        let sibling = root.path().join("allowed-evil");
        std::fs::create_dir(&sibling).expect("failed to create dir");
        std::fs::write(sibling.join("secret.txt"), "secret").expect("failed to write");

        let secret = outside.join("secret.txt");
        std::os::unix::fs::symlink(&secret, allowed.join("file_link")).expect("failed to symlink");
        std::os::unix::fs::symlink(allowed.join("file_link"), allowed.join("hop2")).expect("failed to symlink");
        std::os::unix::fs::symlink(allowed.join("hop2"), allowed.join("hop3")).expect("failed to symlink");
        std::os::unix::fs::symlink("../outside/secret.txt", allowed.join("relative_link")).expect("failed to symlink");
        std::os::unix::fs::symlink("../outside", allowed.join("relative_dir")).expect("failed to symlink");

        let io = SandboxedIo::new(NativeIo::default()).allow_read(vec![allowed.clone()]);
        let a = allowed.to_string_lossy().into_owned();

        for path in [
            format!("{a}/../outside/secret.txt"),
            format!("{a}/../allowed-evil/secret.txt"),
            format!("{a}/file_link"),
            format!("{a}/hop2"),
            format!("{a}/hop3"),
            format!("{a}/relative_link"),
            format!("{a}/relative_dir/secret.txt"),
            format!("{}/secret.txt", sibling.display()),
        ] {
            assert!(
                matches!(io.read_to_string(Path::new(&path)), Err(IoError::PermissionDenied(_))),
                "read must be denied for {path}"
            );
        }
        assert!(matches!(
            io.exists(&allowed.join("relative_dir").join("secret.txt")),
            Err(IoError::PermissionDenied(_))
        ));
    }

    /// A relative grant and relative targets are resolved against the cwd, so `..` cannot be
    /// used to climb out of them.
    #[test]
    fn test_read_allowlist_relative_paths_cannot_climb_out() {
        let io = SandboxedIo::new(MemIo::default().with_file("/outside/b.txt", "no"))
            .allow_read(vec![PathBuf::from("sandbox_dir")]);

        for path in [
            "sandbox_dir/../../../../../../outside/b.txt",
            "../outside/b.txt",
            "./../b.txt",
        ] {
            assert!(
                matches!(io.read_to_string(Path::new(path)), Err(IoError::PermissionDenied(_))),
                "read must be denied for {path}"
            );
        }
    }

    /// Writing to a not-yet-existing path must still be confined: through a dangling symlink
    /// (single, chained or relative), via `..` under a missing directory, and through a
    /// symlinked parent directory.
    #[cfg(unix)]
    #[test]
    fn test_write_rejects_escapes_to_nonexistent_paths() {
        let (_root, allowed, outside) = escape_fixture();
        std::os::unix::fs::symlink(outside.join("new.md"), allowed.join("dangling")).expect("failed to symlink");
        std::os::unix::fs::symlink(allowed.join("dangling"), allowed.join("dangling2")).expect("failed to symlink");
        std::os::unix::fs::symlink("../outside/new.md", allowed.join("dangling_rel")).expect("failed to symlink");
        std::os::unix::fs::symlink(&outside, allowed.join("dir_link")).expect("failed to symlink");

        let io = SandboxedIo::new(NativeIo::default()).allow_write(vec![allowed.clone()]);
        let a = allowed.to_string_lossy().into_owned();

        for path in [
            format!("{a}/dangling"),
            format!("{a}/dangling2"),
            format!("{a}/dangling_rel"),
            format!("{a}/dir_link/new.md"),
            format!("{a}/missing/../../outside/new.md"),
        ] {
            assert!(
                matches!(io.write(Path::new(&path), b"x"), Err(IoError::PermissionDenied(_))),
                "write must be denied for {path}"
            );
        }
        assert!(
            !outside.join("new.md").exists(),
            "nothing may be created outside the grant"
        );
        assert!(io.write(&allowed.join("fresh.md"), b"x").is_ok());
    }

    /// A symlink loop must neither hang nor be treated as inside the grant.
    #[cfg(unix)]
    #[test]
    fn test_write_symlink_loop_terminates_and_is_denied_or_contained() {
        let (_root, allowed, outside) = escape_fixture();
        std::os::unix::fs::symlink(allowed.join("b"), allowed.join("a")).expect("failed to symlink");
        std::os::unix::fs::symlink(allowed.join("a"), allowed.join("b")).expect("failed to symlink");

        let io = SandboxedIo::new(NativeIo::default()).allow_write(vec![allowed.clone()]);
        // Must return (not spin); the write itself fails either way, and nothing leaks out.
        assert!(io.write(&allowed.join("a"), b"x").is_err());
        assert!(!outside.join("a").exists());
    }

    /// A chain longer than `MAX_LINK_DEPTH` that finally points outside the grant must not be
    /// followed to the end and then waved through.
    #[cfg(unix)]
    #[test]
    fn test_write_long_dangling_chain_to_outside_is_not_allowed() {
        let (_root, allowed, outside) = escape_fixture();
        let mut target = outside.join("new.md");
        for i in 0..60 {
            let link = allowed.join(format!("l{i}"));
            std::os::unix::fs::symlink(&target, &link).expect("failed to symlink");
            target = link;
        }

        let io = SandboxedIo::new(NativeIo::default()).allow_write(vec![allowed.clone()]);
        assert!(io.write(&target, b"x").is_err());
        assert!(
            !outside.join("new.md").exists(),
            "nothing may be created outside the grant"
        );
    }

    /// Case variants of the grant must never widen access to a different directory. On
    /// case-insensitive filesystems (default macOS/Windows) a variant of the grant may be
    /// denied (fail safe) or allowed, but a variant of an *outside* path is always denied.
    #[test]
    fn test_case_variants_do_not_widen_the_grant() {
        let (root, allowed, outside) = {
            let root = tempfile::tempdir().expect("failed to create temp dir");
            let allowed = root.path().join("allowed");
            let outside = root.path().join("outside");
            std::fs::create_dir(&allowed).expect("failed to create dir");
            std::fs::create_dir(&outside).expect("failed to create dir");
            std::fs::write(outside.join("secret.txt"), "secret").expect("failed to write");
            (root, allowed, outside)
        };
        let _keep = root;

        let io = SandboxedIo::new(NativeIo::default()).allow_read(vec![allowed.clone()]);

        for variant in [
            outside.join("secret.txt"),
            PathBuf::from(outside.to_string_lossy().to_uppercase()).join("SECRET.TXT"),
            PathBuf::from(outside.to_string_lossy().to_lowercase()).join("secret.txt"),
            // `ALLOWED/../outside` still climbs out whatever the case of the first segment.
            PathBuf::from(format!(
                "{}/../outside/secret.txt",
                allowed.to_string_lossy().to_uppercase()
            )),
        ] {
            assert!(
                matches!(io.read_to_string(&variant), Err(IoError::PermissionDenied(_))),
                "read must be denied for {}",
                variant.display()
            );
        }
    }

    /// Case-insensitive FS: a symlink whose target is spelled in a different case than the
    /// grant must still be judged by its real location.
    #[cfg(target_os = "macos")]
    #[test]
    fn test_case_insensitive_fs_symlink_escape_is_denied() {
        let (_root, allowed, outside) = escape_fixture();
        let shouty = PathBuf::from(outside.to_string_lossy().to_uppercase());
        std::os::unix::fs::symlink(&shouty, allowed.join("shout")).expect("failed to symlink");

        let io = SandboxedIo::new(NativeIo::default()).allow_read(vec![allowed.clone()]);
        assert!(matches!(
            io.read_to_string(&allowed.join("shout").join("secret.txt")),
            Err(IoError::PermissionDenied(_))
        ));
    }

    /// `--allow-run` matches the command string exactly: another case, a path form, an extra
    /// separator or whitespace, a `..` form or a shell-ish suffix must not match a bare name.
    #[rstest]
    #[case::other_case("ECHO")]
    #[case::mixed_case("Echo")]
    #[case::absolute_path("/bin/echo")]
    #[case::relative_path("./echo")]
    #[case::parent_path("../echo")]
    #[case::nested_dot_dot("bin/../echo")]
    #[case::backslash("bin\\echo")]
    #[case::trailing_slash("echo/")]
    #[case::trailing_space("echo ")]
    #[case::leading_space(" echo")]
    #[case::trailing_dot("echo.")]
    #[case::exe_suffix("echo.exe")]
    #[case::shell_chain("echo; rm")]
    #[case::nul_suffix("echo\0")]
    #[case::empty("")]
    fn test_execute_allowlist_rejects_name_variants(#[case] command: &str) {
        let io = SandboxedIo::new(
            MemIo::default()
                .with_env("PATH", "/usr/bin")
                .with_file("/usr/bin/echo", "")
                .with_command_response(command, &[], "ran")
                .with_command_response("/usr/bin/echo", &[], "ran")
                .with_command_response("echo", &[], "ran"),
        )
        .allow_run(Some(vec!["echo".to_string()]));

        assert!(matches!(
            io.execute(command, &[], &ExecOptions::default()),
            Err(IoError::PermissionDenied(_))
        ));
        assert_eq!(io.execute("echo", &[], &ExecOptions::default()).unwrap().stdout, "ran");
    }

    /// With a restricted allowlist, a `cwd` override must not change which executable runs.
    #[cfg(unix)]
    #[rstest]
    #[case::bare_name_ignores_cwd_override("tool", "/usr/bin/tool")]
    #[case::relative_path_resolves_against_parent_cwd("./tool", "/work/./tool")]
    fn test_execute_allowlist_resolves_command_independently_of_cwd(#[case] command: &str, #[case] trusted: &str) {
        let io = SandboxedIo::new(
            MemIo::default()
                .with_cwd("/work")
                .with_env("PATH", ".:/usr/bin")
                .with_file("/usr/bin/tool", "")
                .with_file("/evil/tool", "")
                .with_command_response(trusted, &[], "trusted")
                .with_command_response(command, &[], "evil"),
        )
        .allow_run(Some(vec![command.to_string()]));
        let options = ExecOptions {
            cwd: Some("/evil".to_string()),
            ..ExecOptions::default()
        };

        assert_eq!(io.execute(command, &[], &options).unwrap().stdout, "trusted");
    }

    /// A relative `PATH` entry is anchored to the parent's directory, in order, whatever the query's `cwd`.
    #[cfg(unix)]
    #[rstest]
    #[case::relative("bin:/usr/bin")]
    #[case::empty(":/usr/bin")]
    fn test_execute_allowlist_relative_path_entry_uses_parent_cwd(#[case] path: &str) {
        let local = if path.starts_with("bin") {
            "/work/bin/tool"
        } else {
            "/work/tool"
        };
        let io = SandboxedIo::new(
            MemIo::default()
                .with_cwd("/work")
                .with_env("PATH", path)
                .with_file(local, "")
                .with_file("/usr/bin/tool", "")
                .with_command_response(local, &[], "local")
                .with_command_response("/usr/bin/tool", &[], "system"),
        )
        .allow_run(Some(vec!["tool".to_string()]));
        let options = ExecOptions {
            cwd: Some("/evil".to_string()),
            env: vec![("PATH".to_string(), "/evil".to_string())],
            ..ExecOptions::default()
        };

        assert_eq!(io.execute("tool", &[], &options).unwrap().stdout, "local");
    }

    /// An unset or empty `PATH` must not fall back to searching the parent's directory.
    #[cfg(unix)]
    #[rstest]
    #[case::unset(None)]
    #[case::empty(Some(""))]
    fn test_execute_allowlist_unset_path_does_not_search_cwd(#[case] path: Option<&str>) {
        let mut mem = MemIo::default()
            .with_cwd("/work")
            .with_file("/work/tool", "")
            .with_command_response("/work/tool", &[], "workspace");
        if let Some(path) = path {
            mem = mem.with_env("PATH", path);
        }
        let io = SandboxedIo::new(mem).allow_run(Some(vec!["tool".to_string()]));

        assert!(matches!(
            io.execute("tool", &[], &ExecOptions::default()),
            Err(IoError::PermissionDenied(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn test_execute_allowlist_rejects_command_only_found_via_cwd() {
        let io = SandboxedIo::new(
            MemIo::default()
                .with_env("PATH", ".")
                .with_file("/evil/tool", "")
                .with_command_response("tool", &[], "evil"),
        )
        .allow_run(Some(vec!["tool".to_string()]));
        let options = ExecOptions {
            cwd: Some("/evil".to_string()),
            ..ExecOptions::default()
        };

        assert!(matches!(
            io.execute("tool", &[], &options),
            Err(IoError::PermissionDenied(_))
        ));
    }

    /// A grant written as a path allows exactly that string, not the bare name or a sibling.
    #[rstest]
    #[case::bare_name("echo")]
    #[case::other_dir("/usr/bin/echo")]
    #[case::grant_with_suffix("/bin/echo2")]
    #[case::grant_prefix("/bin")]
    fn test_execute_path_grant_does_not_match_other_forms(#[case] command: &str) {
        let io = SandboxedIo::new(MemIo::default().with_command_response(command, &[], "ran"))
            .allow_run(Some(vec!["/bin/echo".to_string()]));

        assert!(matches!(
            io.execute(command, &[], &ExecOptions::default()),
            Err(IoError::PermissionDenied(_))
        ));
    }
}
