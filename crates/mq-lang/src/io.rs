//! Abstracts every environment-dependent operation the mq engine needs (file
//! read/write, environment-variable access, network fetch, and external
//! process execution) behind a single trait, so the core evaluator, parser,
//! and module resolvers never call `std::fs`/`std::env`/a network
//! client/`std::process::Command` directly. Concrete implementations are
//! injected per [`Engine`](crate::Engine) instance.
//!
//! See [`NativeIo`] for a real filesystem/environment/network/process-backed
//! implementation, and [`SandboxedIo`] for a decorator that enforces
//! per-instance read/write/net/run permissions. The ambient instance active
//! during an [`Engine::eval`](crate::Engine::eval) call is reachable from
//! builtins via [`crate::runtime::builtin::io_context::current`].
//!
//! `LocalFsModuleResolver` (local module resolution) routes through this
//! trait; `HttpModuleResolver`/`UreqFetcher` (HTTP module imports) do not yet
//! that unification, including relocating `UreqFetcher`'s on-disk
//! cache/lockfile logic into `NativeIo`, is left for a follow-up.

mod error;
#[cfg(any(test, feature = "mock-io"))]
mod mem;
#[allow(clippy::disallowed_methods)]
mod native;
mod sandboxed;
pub(crate) mod url_allowlist;

pub use error::IoError;
pub use native::NativeIo;
pub use sandboxed::{EnvAccess, NetAccess, PathAccess, SandboxedIo};

/// `pub` here (rather than gated by the `mock-io` feature) would still not leak `MemIo`
/// externally, since the `io` module itself is private to the crate (see `mod io;` in
/// `lib.rs`), but it's gated anyway so the "unused" build (neither `test` nor `mock-io`)
/// doesn't warn. The crate-root re-export in `lib.rs` is what actually governs external
/// visibility, since [`MemIo`] and the `mock_fetch` builtin are opt-in, testing-focused surface.
#[cfg(any(test, feature = "mock-io"))]
pub use mem::MemIo;

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Marker supertrait carrying the `Send + Sync` bound for [`Io`] only when the
/// `sync` feature is enabled, mirroring the `Rc`/`Arc` split of
/// [`crate::Shared`]. WASM/single-threaded embeddings (e.g. `mq-wasm`'s
/// `Rc<RefCell<..>>`-backed fetch cache) cannot satisfy `Send + Sync`, so the
/// bound must not be unconditional.
#[cfg(feature = "sync")]
pub trait IoSyncBound: Send + Sync {}
#[cfg(feature = "sync")]
impl<T: Send + Sync> IoSyncBound for T {}

#[cfg(not(feature = "sync"))]
pub trait IoSyncBound {}
#[cfg(not(feature = "sync"))]
impl<T> IoSyncBound for T {}

/// Forward-only reader from [`Io::open_read`]. Dropping it closes the underlying resource.
pub trait IoReader: std::io::BufRead + IoSyncBound {}
impl<T: std::io::BufRead + IoSyncBound> IoReader for T {}

/// A standard stream, for [`Io::is_terminal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdStream {
    /// Standard input.
    Stdin,
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// One batched HTTP request specification for [`Io::http_request_all`].
#[derive(Debug, Clone)]
pub struct HttpRequestSpec {
    pub method: String,
    pub url: String,
    pub body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
}

/// Response returned by [`Io::http_request`]. Any status counts as a response.
/// The body is an unread reader, or a `String` when seeding a mock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse<B = Box<dyn IoReader>> {
    /// Status code.
    pub status: u16,
    /// Name/value pairs in received order. A repeated header appears once per value.
    pub headers: Vec<(String, String)>,
    /// Decoded body, empty for bodiless responses.
    pub body: B,
}

impl HttpResponse<String> {
    /// A `200` response with no headers.
    pub fn ok(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
        }
    }
}

impl<B> HttpResponse<B> {
    /// The body of a 2xx response, or an error naming the status.
    pub fn into_success_body(self) -> Result<B, IoError> {
        if (200..300).contains(&self.status) {
            Ok(self.body)
        } else {
            Err(IoError::Other(Cow::Owned(format!("http status: {}", self.status))))
        }
    }
}

/// Reads a whole decoded response body as UTF-8, up to 10 MiB.
pub(crate) fn read_response_body(reader: impl std::io::Read) -> Result<String, IoError> {
    use std::io::Read;

    const MAX_RESPONSE_SIZE: u64 = 10 * 1024 * 1024;

    let failed = |e: &dyn std::fmt::Display| IoError::Other(Cow::Owned(format!("failed to read response body: {e}")));
    let mut body = Vec::new();
    reader
        .take(MAX_RESPONSE_SIZE + 1)
        .read_to_end(&mut body)
        .map_err(|e| failed(&e))?;
    if body.len() as u64 > MAX_RESPONSE_SIZE {
        return Err(failed(&format_args!("larger than {MAX_RESPONSE_SIZE} bytes")));
    }
    String::from_utf8(body).map_err(|e| failed(&e))
}

/// Options for [`Io::execute`].
#[derive(Debug, Clone, Default)]
pub struct ExecOptions {
    /// Working directory of the child process. Defaults to the current one.
    pub cwd: Option<String>,
    /// Text written to the child's stdin. Without it stdin is closed.
    pub stdin: Option<String>,
    /// Kills the child and fails once this much time has passed.
    pub timeout: Option<std::time::Duration>,
    /// Variables set in the child's environment, overriding inherited ones.
    pub env: Vec<(String, String)>,
    /// Which of the parent's variables the child inherits.
    pub inherit_env: EnvInherit,
}

/// Parent environment variables a child process inherits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EnvInherit {
    /// Every variable.
    #[default]
    All,
    /// Only the base set (when `base`) and the listed names.
    Only {
        /// Includes the variables a child needs to find commands and behave normally.
        base: bool,
        /// Extra names, compared case-insensitively on Windows and exactly elsewhere.
        names: Vec<String>,
    },
}

impl EnvInherit {
    /// Whether the variable `name` is inherited. Non-Unicode names match nothing but `All`.
    pub fn permits(&self, name: &std::ffi::OsStr) -> bool {
        match self {
            EnvInherit::All => true,
            EnvInherit::Only { base, names } => name.to_str().is_some_and(|name| {
                (*base && is_child_env_base(name))
                    || names.iter().any(|granted| {
                        if cfg!(windows) {
                            granted.eq_ignore_ascii_case(name)
                        } else {
                            granted == name
                        }
                    })
            }),
        }
    }
}

/// Variables a child process always receives, so that commands can be found and behave
/// normally without being handed the parent's secrets. Compared case-insensitively.
const CHILD_ENV_BASE: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "TERM",
    "TMPDIR",
    "TZ",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
];

fn is_child_env_base(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("LC_") || CHILD_ENV_BASE.contains(&upper.as_str())
}

/// Captured result of [`Io::execute`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOutput {
    /// Exit code, or `None` when the process was terminated by a signal.
    pub status: Option<i32>,
    /// Platform description of the exit status, e.g. `exit status: 1`.
    pub status_text: String,
    pub stdout: String,
    pub stderr: String,
}

/// Kind of filesystem entry reported by [`Io::metadata`]. Reflects the entry itself
/// (via a symlink-unaware stat), not what a symlink points to; a symlink is always
/// reported as `Symlink`, never followed to its target's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    /// A platform-specific entry that is neither a regular file, directory, nor symlink
    /// (e.g. a Unix socket or device file).
    Other,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FileKind::File => "file",
            FileKind::Dir => "dir",
            FileKind::Symlink => "symlink",
            FileKind::Other => "other",
        }
    }
}

/// Metadata for the entry at a path, as returned by [`Io::metadata`], backing the
/// `file_info` builtin. Never follows a symlink to inspect its target, see [`FileKind`].
#[derive(Debug, Clone, Copy)]
pub struct FileMetadata {
    pub kind: FileKind,
    pub size: u64,
    /// Modification time as a unix timestamp (seconds), or `None` if the platform/filesystem
    /// doesn't report one.
    pub modified: Option<i64>,
}

/// Abstracts file, environment-variable, and network access for the mq
/// engine. All methods are synchronous, matching the existing sync contract
/// of [`ModuleResolver::resolve`](crate::module::resolver::ModuleResolver::resolve)
/// and the sync evaluator loop. Hosts whose only primitive is async (e.g. a
/// browser `fetch`) are expected to pre-populate a cache asynchronously and
/// answer these calls synchronously from that cache.
///
/// Implementations do not need to enforce permissions themselves unless they
/// choose to (see [`SandboxedIo`] for a decorator that does); `Io` itself is
/// purely a capability abstraction, not a policy.
pub trait Io: std::fmt::Debug + IoSyncBound + 'static {
    /// Reads the file at `path` as UTF-8 text.
    fn read_to_string(&self, path: &Path) -> Result<String, IoError>;
    /// Reads the file at `path` as bytes.
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, IoError>;

    /// Opens `path` for incremental reading, backing `open_file`. The default reads the whole
    /// file up front; override it to stream.
    fn open_read(&self, path: &Path) -> Result<Box<dyn IoReader>, IoError> {
        Ok(Box::new(std::io::Cursor::new(self.read_bytes(path)?)))
    }

    /// Writes `content` to `path`, replacing the file.
    fn write(&self, path: &Path, content: &[u8]) -> Result<(), IoError>;
    /// Creates `path` and any missing parent directories. Succeeds if it already exists as a
    /// directory. The default refuses, for hosts with no directory concept.
    fn create_dir_all(&self, _path: &Path) -> Result<(), IoError> {
        Err(IoError::Other(Cow::Borrowed("creating directories is not supported")))
    }

    /// Whether `path` exists.
    fn exists(&self, path: &Path) -> Result<bool, IoError>;

    /// Size of the file at `path`, in bytes.
    fn file_size(&self, path: &Path) -> Result<u64, IoError>;

    /// Kind/size/modification-time of the entry at `path`, backing the `file_info` builtin.
    fn metadata(&self, path: &Path) -> Result<FileMetadata, IoError>;

    /// `(path, is_dir)` pairs for the immediate entries of a directory.
    fn read_dir(&self, path: &Path) -> Result<Vec<(PathBuf, bool)>, IoError>;

    /// Falls back to the original path unchanged if canonicalization fails.
    fn canonicalize(&self, path: &Path) -> PathBuf;

    /// Target of the symlink at `path`, or `None` if it is not a symlink.
    fn read_link(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// Value of the environment variable `name`.
    fn env_var(&self, name: &str) -> Result<String, IoError>;

    /// All accessible environment-variable pairs, backing the `env()` builtin.
    fn env_vars(&self) -> Result<Vec<(String, String)>, IoError>;

    /// Callers are responsible for URL/domain policy (HTTPS-only, allowlisting,
    /// etc.) before calling this: `fetch` is a minimal transport primitive.
    fn fetch(&self, url: &str) -> Result<String, IoError>;

    /// General-purpose HTTP request (arbitrary method/body/headers), backing
    /// the `http()` builtin. `headers` values must already be validated by
    /// the caller; `fetch` above is the narrower primitive module resolution
    /// uses. A non-2xx status is not an error: it is reported in [`HttpResponse::status`].
    /// Returns once the headers arrive, leaving the body for the caller to read.
    fn http_request(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
        headers: &[(String, String)],
    ) -> Result<HttpResponse, IoError>;

    /// Batched HTTP requests, backing the `http_all()` builtin. The default
    /// implementation issues each request sequentially through
    /// [`Io::http_request`]; implementations that can safely fan out (e.g.
    /// `NativeIo`) override this with concurrent execution. Callers are
    /// responsible for the same URL/domain policy as `http_request`.
    fn http_request_all(&self, requests: &[HttpRequestSpec]) -> Result<Vec<String>, IoError> {
        requests
            .iter()
            .map(|spec| {
                self.http_request(&spec.method, &spec.url, spec.body.as_deref(), &spec.headers)?
                    .into_success_body()
                    .and_then(read_response_body)
            })
            .collect()
    }

    /// The user home directory, if known.
    fn home_dir(&self) -> Option<PathBuf>;
    /// The current working directory, if known.
    fn current_dir(&self) -> Option<PathBuf>;

    /// Runs `command` with `args` as a child process, never through a shell, so shell
    /// metacharacters in `args` are never interpreted, and returns its captured output. A
    /// non-zero exit status is not an error: it is reported in [`ExecOutput::status`]. Failing to
    /// start the process or exceeding [`ExecOptions::timeout`] is an error. Callers are
    /// responsible for policy (which commands are permitted) before calling this, same as
    /// [`fetch`](Self::fetch)'s URL/domain policy.
    fn execute(&self, command: &str, args: &[String], options: &ExecOptions) -> Result<ExecOutput, IoError>;

    /// Whether `path` is a file [`execute`](Self::execute) could launch, following symlinks.
    /// Used to search `PATH` the way process spawning does. The default accepts any existing
    /// non-directory.
    fn is_executable(&self, path: &Path) -> bool {
        self.metadata(path)
            .is_ok_and(|meta| !matches!(meta.kind, FileKind::Dir))
    }

    /// Backs `print`. Writes `text` as is and flushes. Defaults to the process stdout.
    fn write_stdout(&self, text: &str) -> Result<(), IoError> {
        process_stdout(text)
    }

    /// Backs `stderr`. Writes `text` as is and flushes. Defaults to the process stderr.
    fn write_stderr(&self, text: &str) -> Result<(), IoError> {
        process_stderr(text)
    }

    /// Backs `sleep`. Blocks for `duration`. The default sleeps the thread, or fails on hosts
    /// that cannot block (wasm).
    fn sleep(&self, duration: std::time::Duration) -> Result<(), IoError> {
        process_sleep(duration)
    }

    /// Backs `input`. Defaults to the process stdin, without the trailing newline.
    fn read_stdin_line(&self) -> Result<String, IoError> {
        process_stdin_line()
    }

    /// Backs `is_tty`. Defaults to the process streams.
    fn is_terminal(&self, stream: StdStream) -> bool {
        process_is_terminal(stream)
    }

    /// Backs `prompt`: writes `message` to stderr and reads one line from the controlling
    /// terminal, not stdin, which usually holds the input document. `None` when there is no
    /// terminal.
    fn read_tty_line(&self, message: &str) -> Result<Option<String>, IoError> {
        native::process_tty_line(message)
    }

    /// Seeds the response body a subsequent `fetch`/`http_request` call for `url` returns,
    /// backing the `mock_fetch` builtin. Only meaningful against an `Io` that keeps mock
    /// state (see [`MemIo`]); the default implementation refuses, since there is no sensible
    /// way to "seed" a real filesystem/network-backed `Io`.
    fn set_fetch_response(&self, _url: &str, _body: &str) -> Result<(), IoError> {
        Err(IoError::Other(Cow::Borrowed(
            "set_fetch_response is not supported by this Io implementation",
        )))
    }

    /// Like [`set_fetch_response`](Self::set_fetch_response), with a status and headers.
    fn set_http_response(&self, _url: &str, _response: HttpResponse<String>) -> Result<(), IoError> {
        Err(IoError::Other(Cow::Borrowed(
            "set_http_response is not supported by this Io implementation",
        )))
    }
}

pub(crate) fn process_stdout(text: &str) -> Result<(), IoError> {
    #[cfg(target_arch = "wasm32")]
    web_sys::console::log_1(&text.strip_suffix('\n').unwrap_or(text).into());
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        out.write_all(text.as_bytes())
            .and_then(|()| out.flush())
            .map_err(|e| IoError::Other(Cow::Owned(format!("failed to write to stdout: {e}"))))?;
    }
    Ok(())
}

pub(crate) fn process_stderr(text: &str) -> Result<(), IoError> {
    #[cfg(target_arch = "wasm32")]
    web_sys::console::error_1(&text.strip_suffix('\n').unwrap_or(text).into());
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        err.write_all(text.as_bytes())
            .and_then(|()| err.flush())
            .map_err(|e| IoError::Other(Cow::Owned(format!("failed to write to stderr: {e}"))))?;
    }
    Ok(())
}

pub(crate) fn process_is_terminal(stream: StdStream) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = stream;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::IsTerminal;
        match stream {
            StdStream::Stdin => std::io::stdin().is_terminal(),
            StdStream::Stdout => std::io::stdout().is_terminal(),
            StdStream::Stderr => std::io::stderr().is_terminal(),
        }
    }
}

pub(crate) fn process_sleep(duration: std::time::Duration) -> Result<(), IoError> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = duration;
        Err(IoError::Other(Cow::Borrowed("sleep is not supported on this platform")))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::sleep(duration);
        Ok(())
    }
}

pub(crate) fn process_stdin_line() -> Result<String, IoError> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| IoError::Other(Cow::Owned(format!("failed to read from stdin: {e}"))))?;
    line.truncate(line.trim_end_matches(['\n', '\r']).len());
    Ok(line)
}

#[cfg(test)]
mod env_inherit_tests {
    use super::EnvInherit;
    use rstest::rstest;
    use std::ffi::OsStr;

    fn only(names: &[&str]) -> EnvInherit {
        EnvInherit::Only {
            base: true,
            names: names.iter().map(|n| n.to_string()).collect(),
        }
    }

    #[rstest]
    #[case::windows_system_root("SystemRoot", true)]
    #[case::mixed_case_path("Path", true)]
    #[case::temp("TEMP", true)]
    #[case::pathext("PATHEXT", true)]
    #[case::locale_prefix("LC_CTYPE", true)]
    #[case::unrelated_prefix_of_base_name("PATHS", false)]
    #[case::secret("AWS_SECRET_ACCESS_KEY", false)]
    fn test_base_set_is_case_insensitive(#[case] name: &str, #[case] kept: bool) {
        assert_eq!(only(&[]).permits(OsStr::new(name)), kept);
    }

    #[test]
    fn test_granted_names_and_all() {
        assert!(only(&["AWS_REGION"]).permits(OsStr::new("AWS_REGION")));
        assert!(!only(&["AWS_REGION"]).permits(OsStr::new("GITHUB_TOKEN")));
        assert!(EnvInherit::All.permits(OsStr::new("GITHUB_TOKEN")));
    }

    #[test]
    fn test_granted_name_case_follows_platform() {
        assert_eq!(only(&["GIT_SSH"]).permits(OsStr::new("Git_SSH")), cfg!(windows));
    }

    #[cfg(unix)]
    #[test]
    fn test_non_unicode_name_matches_only_all() {
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"\xff");
        assert!(!only(&["X"]).permits(name));
        assert!(EnvInherit::All.permits(name));
    }
}
