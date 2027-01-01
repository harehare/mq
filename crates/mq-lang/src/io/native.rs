#[cfg(feature = "http")]
use super::HttpRequestSpec;
use super::{ExecOptions, ExecOutput, FileKind, FileMetadata, Io, IoError, IoReader, StdStream};
use crate::io::{process_stderr, process_stdout};
use std::borrow::Cow;
use std::io::Read;
#[cfg(feature = "process-io")]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(feature = "process-io")]
use std::process::Stdio;
#[cfg(feature = "process-io")]
use std::sync::Arc;
#[cfg(feature = "process-io")]
use std::sync::atomic::AtomicBool;
#[cfg(feature = "http")]
use std::sync::atomic::AtomicUsize;
#[cfg(any(feature = "http", feature = "process-io"))]
use std::sync::atomic::Ordering;
#[cfg(feature = "process-io")]
use std::time::Instant;

/// Real filesystem/environment/network-backed [`Io`] implementation. This is
/// what an embedding uses when it wants full host capability; wrap it in
/// [`SandboxedIo`](super::SandboxedIo) to gate read/write/net permissions.
///
/// `fetch` does not yet implement the on-disk caching/lockfile behavior that
/// `UreqFetcher` (the module-import HTTP fetcher) has today; that migration
/// is follow-up work. This is a plain, uncached HTTPS GET through the same
/// SSRF-hardened agent used elsewhere in this crate.
#[derive(Debug, Clone)]
pub struct NativeIo {
    #[cfg(feature = "http-import-ureq")]
    timeout: std::time::Duration,
    /// Replaces the shared agent.
    #[cfg(all(test, feature = "http"))]
    pub(crate) agent: Option<ureq::Agent>,
    stdout_filter: Option<OutputFilter>,
    stderr_filter: Option<OutputFilter>,
    max_read_size: u64,
}

/// Rewrites text before [`NativeIo`] writes it to a standard stream.
type OutputFilter = fn(&str) -> Cow<'_, str>;

impl Default for NativeIo {
    fn default() -> Self {
        Self {
            #[cfg(feature = "http-import-ureq")]
            timeout: std::time::Duration::from_secs(10),
            #[cfg(all(test, feature = "http"))]
            agent: None,
            stdout_filter: None,
            stderr_filter: None,
            max_read_size: DEFAULT_MAX_READ_SIZE,
        }
    }
}

/// Default of [`NativeIo::with_max_read_size`].
pub const DEFAULT_MAX_READ_SIZE: u64 = 256 * 1024 * 1024;

impl NativeIo {
    /// Passes what `print` (stdout) or `stderr` writes through `filter`. Stdin is ignored.
    pub fn with_output_filter(mut self, stream: StdStream, filter: fn(&str) -> Cow<'_, str>) -> Self {
        match stream {
            StdStream::Stdout => self.stdout_filter = Some(filter),
            StdStream::Stderr => self.stderr_filter = Some(filter),
            StdStream::Stdin => {}
        }
        self
    }

    /// Sets the most bytes one file read, or one output stream of a child process, may
    /// produce. Exceeding it is an error. Streaming through [`Io::open_read`] is not limited.
    pub fn with_max_read_size(mut self, max_read_size: u64) -> Self {
        self.max_read_size = max_read_size;
        self
    }

    // Counts while reading: devices such as `/dev/zero` report a size of 0.
    fn read_limited(&self, path: &Path) -> Result<Vec<u8>, IoError> {
        let file = std::fs::File::open(path).map_err(|e| io_err(e, path))?;
        let size_hint = file.metadata().map_or(0, |m| m.len()).min(self.max_read_size);
        let mut buf = Vec::with_capacity(size_hint as usize);
        file.take(self.max_read_size.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| io_err(e, path))?;

        if buf.len() as u64 > self.max_read_size {
            return Err(IoError::Other(Cow::Owned(format!(
                "{} exceeds the maximum read size of {} bytes",
                path.display(),
                self.max_read_size
            ))));
        }
        Ok(buf)
    }
}

/// Reads `pipe` on its own thread, setting `exceeded` if it holds more than `limit` bytes.
#[cfg(feature = "process-io")]
fn read_pipe<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: u64,
    exceeded: Arc<AtomicBool>,
) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.take(limit.saturating_add(1)).read_to_end(&mut buf);
        }
        if buf.len() as u64 > limit {
            exceeded.store(true, Ordering::Release);
            return String::new();
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Requests `http_request_all` keeps in flight at once.
#[cfg(feature = "http")]
const MAX_CONCURRENT_REQUESTS: usize = 16;

/// Matches the module-import fetcher's existing limit.
#[cfg(feature = "http-import-ureq")]
const MAX_FETCH_SIZE: u64 = 1024 * 1024;

fn io_err(err: std::io::Error, path: &Path) -> IoError {
    if err.kind() == std::io::ErrorKind::NotFound {
        IoError::NotFound(Cow::Owned(path.display().to_string()))
    } else {
        IoError::Other(Cow::Owned(err.to_string()))
    }
}

/// Converts to a unix-epoch-seconds timestamp, including times before the epoch
/// (returned as negative), rather than panicking or silently clamping.
fn system_time_to_unix(time: std::time::SystemTime) -> Option<i64> {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(since_epoch) => i64::try_from(since_epoch.as_secs()).ok(),
        Err(before_epoch) => i64::try_from(before_epoch.duration().as_secs()).ok().map(|s| -s),
    }
}

/// Shared SSRF-hardened agent behind `http_request`.
#[cfg(feature = "http")]
fn http_agent() -> &'static ureq::Agent {
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    static AGENT: std::sync::LazyLock<ureq::Agent> =
        std::sync::LazyLock::new(|| crate::module::resolver::ssrf::ssrf_safe_agent(TIMEOUT, true));
    &AGENT
}

/// Issues the request behind `http_request`, enforcing HTTPS-only,
/// and returns the still-unread response whatever its status.
#[cfg(feature = "http")]
fn send_http_request(
    agent: &ureq::Agent,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
) -> Result<ureq::http::Response<ureq::Body>, IoError> {
    if !crate::module::resolver::ssrf::is_https(url) {
        return Err(IoError::Other(Cow::Owned(format!(
            "only https:// URLs are allowed, got {url:?}"
        ))));
    }

    let method: ureq::http::Method = method
        .parse()
        .map_err(|_| IoError::Other(Cow::Owned(format!("invalid HTTP method {method:?}"))))?;

    let mut builder = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }

    let response = match body {
        Some(body) => {
            let request = builder
                .body(body.to_vec())
                .map_err(|e| IoError::Other(Cow::Owned(e.to_string())))?;
            run_request(agent, request)
        }
        None => {
            let request = builder
                .body(())
                .map_err(|e| IoError::Other(Cow::Owned(e.to_string())))?;
            run_request(agent, request)
        }
    }
    .map_err(|e| IoError::Other(Cow::Owned(e.to_string())))?;

    Ok(response)
}

#[cfg(feature = "http")]
fn run_request(
    agent: &ureq::Agent,
    request: ureq::http::Request<impl ureq::AsSendBody>,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let request = agent.configure_request(request).http_status_as_error(false).build();
    agent.run(request)
}

/// Responses to HEAD, and 204 and 304 responses, carry no body. Reading one would make the
/// decoder fail on a `Content-Encoding: gzip` header describing an empty payload.
#[cfg(feature = "http")]
fn response_has_no_body(method: &str, status: ureq::http::StatusCode) -> bool {
    method.eq_ignore_ascii_case("HEAD")
        || matches!(
            status,
            ureq::http::StatusCode::NO_CONTENT | ureq::http::StatusCode::NOT_MODIFIED
        )
}

/// Applies `f` to every item on at most `limit` threads, returning results in item order.
/// `None` marks items lost to a panicking worker.
#[cfg(feature = "http")]
fn map_concurrent<T: Sync, R: Send>(items: &[T], limit: usize, f: impl Fn(&T) -> R + Sync) -> Vec<Option<R>> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                return done;
            };
            done.push((index, f(item)));
        }
    };
    let mut results: Vec<Option<R>> = items.iter().map(|_| None).collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..limit.min(items.len())).map(|_| scope.spawn(work)).collect();
        for (index, result) in workers.into_iter().flat_map(|w| w.join().unwrap_or_default()) {
            results[index] = Some(result);
        }
    });
    results
}

#[cfg(feature = "http")]
impl NativeIo {
    fn agent(&self) -> &ureq::Agent {
        #[cfg(test)]
        if let Some(agent) = &self.agent {
            return agent;
        }
        http_agent()
    }
}

impl Io for NativeIo {
    fn write_stdout(&self, text: &str) -> Result<(), IoError> {
        match self.stdout_filter {
            Some(filter) => process_stdout(&filter(text)),
            None => process_stdout(text),
        }
    }

    fn write_stderr(&self, text: &str) -> Result<(), IoError> {
        match self.stderr_filter {
            Some(filter) => process_stderr(&filter(text)),
            None => process_stderr(text),
        }
    }

    fn read_to_string(&self, path: &Path) -> Result<String, IoError> {
        String::from_utf8(self.read_limited(path)?)
            .map_err(|_| IoError::Other(Cow::Borrowed("stream did not contain valid UTF-8")))
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, IoError> {
        self.read_limited(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn IoReader>, IoError> {
        let file = std::fs::File::open(path).map_err(|e| io_err(e, path))?;
        Ok(Box::new(std::io::BufReader::new(file)))
    }

    fn write(&self, path: &Path, content: &[u8]) -> Result<(), IoError> {
        std::fs::write(path, content).map_err(|e| io_err(e, path))
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), IoError> {
        std::fs::create_dir_all(path).map_err(|e| io_err(e, path))
    }

    fn exists(&self, path: &Path) -> Result<bool, IoError> {
        Ok(path.exists())
    }

    fn file_size(&self, path: &Path) -> Result<u64, IoError> {
        std::fs::metadata(path).map(|m| m.len()).map_err(|e| io_err(e, path))
    }

    fn metadata(&self, path: &Path) -> Result<FileMetadata, IoError> {
        // `symlink_metadata` (lstat) rather than `metadata` (stat): a symlink is reported as
        // such, never followed, so a symlink cycle can never make this call loop or fail.
        let meta = std::fs::symlink_metadata(path).map_err(|e| io_err(e, path))?;
        let file_type = meta.file_type();
        let kind = if file_type.is_symlink() {
            FileKind::Symlink
        } else if file_type.is_dir() {
            FileKind::Dir
        } else if file_type.is_file() {
            FileKind::File
        } else {
            FileKind::Other
        };

        Ok(FileMetadata {
            kind,
            size: meta.len(),
            modified: meta.modified().ok().and_then(system_time_to_unix),
        })
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<(PathBuf, bool)>, IoError> {
        std::fs::read_dir(path)
            .map_err(|e| io_err(e, path))?
            .filter_map(Result::ok)
            .map(|entry| {
                let path = entry.path();
                let is_dir = path.is_dir();
                (path, is_dir)
            })
            .map(Ok)
            .collect()
    }

    fn canonicalize(&self, path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn read_link(&self, path: &Path) -> Option<PathBuf> {
        std::fs::read_link(path).ok()
    }

    fn env_var(&self, name: &str) -> Result<String, IoError> {
        std::env::var(name).map_err(|_| IoError::NotFound(Cow::Owned(format!("env var `{name}`"))))
    }

    fn env_vars(&self) -> Result<Vec<(String, String)>, IoError> {
        Ok(std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect())
    }

    fn home_dir(&self) -> Option<PathBuf> {
        dirs::home_dir()
    }

    fn current_dir(&self) -> Option<PathBuf> {
        std::env::current_dir().ok()
    }

    #[cfg(feature = "http-import-ureq")]
    fn fetch(&self, url: &str) -> Result<String, IoError> {
        if !crate::module::resolver::ssrf::is_https(url) {
            return Err(IoError::Other(Cow::Owned(format!(
                "Only HTTPS URLs are allowed: {url}"
            ))));
        }

        let agent = crate::module::resolver::ssrf::ssrf_safe_agent(self.timeout, true);
        let mut response = agent
            .get(url)
            .call()
            .map_err(|e| IoError::Other(Cow::Owned(e.to_string())))?;

        if response.status() != 200 {
            return Err(IoError::Other(Cow::Owned(format!(
                "Failed to fetch {url} (status: {})",
                response.status()
            ))));
        }

        response
            .body_mut()
            .with_config()
            .limit(MAX_FETCH_SIZE)
            .read_to_string()
            .map_err(|e| IoError::Other(Cow::Owned(e.to_string())))
    }

    #[cfg(not(feature = "http-import-ureq"))]
    fn fetch(&self, _url: &str) -> Result<String, IoError> {
        Err(IoError::Other(Cow::Borrowed(
            "network access is not compiled into this build",
        )))
    }

    #[cfg(feature = "http")]
    fn http_request(
        &self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
        headers: &[(String, String)],
    ) -> Result<super::HttpResponse, IoError> {
        let response = send_http_request(self.agent(), method, url, body, headers)?;
        let status = response.status();
        let response_headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                (name.as_str().to_string(), value)
            })
            .collect();
        let body: Box<dyn IoReader> = if response_has_no_body(method, status) {
            Box::new(std::io::empty())
        } else {
            Box::new(std::io::BufReader::new(response.into_body().into_reader()))
        };

        Ok(super::HttpResponse {
            status: status.as_u16(),
            headers: response_headers,
            body,
        })
    }

    #[cfg(not(feature = "http"))]
    fn http_request(
        &self,
        _method: &str,
        _url: &str,
        _body: Option<&[u8]>,
        _headers: &[(String, String)],
    ) -> Result<super::HttpResponse, IoError> {
        Err(IoError::Other(Cow::Borrowed(
            "network access is not compiled into this build",
        )))
    }

    #[cfg(feature = "http")]
    fn http_request_all(&self, requests: &[HttpRequestSpec]) -> Result<Vec<String>, IoError> {
        map_concurrent(requests, MAX_CONCURRENT_REQUESTS, |spec| {
            self.http_request(&spec.method, &spec.url, spec.body.as_deref(), &spec.headers)?
                .into_success_body()
                .and_then(super::read_response_body)
        })
        .into_iter()
        .map(|result| result.unwrap_or(Err(IoError::Other(Cow::Borrowed("http_all worker thread panicked")))))
        .collect()
    }

    #[cfg(feature = "process-io")]
    fn execute(&self, command: &str, args: &[String], options: &ExecOptions) -> Result<ExecOutput, IoError> {
        let failed = |e: std::io::Error| IoError::Other(Cow::Owned(format!("failed to execute `{command}`: {e}")));

        let mut cmd = std::process::Command::new(command);
        cmd.args(args)
            .stdin(if options.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &options.cwd {
            cmd.current_dir(cwd);
        }
        if options.inherit_env != super::EnvInherit::All {
            cmd.env_clear();
            cmd.envs(std::env::vars_os().filter(|(name, _)| options.inherit_env.permits(name)));
        }
        cmd.envs(options.env.iter().map(|(k, v)| (k, v)));
        let mut child = cmd.spawn().map_err(failed)?;

        // Drain the pipes on their own threads so a full pipe cannot block the child.
        let stdin_thread = child.stdin.take().zip(options.stdin.clone()).map(|(mut pipe, text)| {
            std::thread::spawn(move || {
                // A child that exits without reading its stdin closes the pipe; that is not an error.
                let _ = pipe.write_all(text.as_bytes());
            })
        });
        let exceeded = Arc::new(AtomicBool::new(false));
        let stdout_thread = read_pipe(child.stdout.take(), self.max_read_size, Arc::clone(&exceeded));
        let stderr_thread = read_pipe(child.stderr.take(), self.max_read_size, Arc::clone(&exceeded));

        let deadline = options.timeout.map(|timeout| Instant::now() + timeout);
        let timed_out = || {
            IoError::Other(Cow::Owned(format!(
                "`{command}` timed out after {}s",
                options.timeout.unwrap_or_default().as_secs_f64()
            )))
        };
        let too_large = || {
            IoError::Other(Cow::Owned(format!(
                "`{command}` output exceeds the maximum read size of {} bytes",
                self.max_read_size
            )))
        };
        let expired = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
        // Starts short so quick commands are not delayed.
        let mut interval = std::time::Duration::from_micros(50);
        let mut poll = || {
            std::thread::sleep(interval);
            interval = (interval * 2).min(std::time::Duration::from_millis(5));
        };

        let status = loop {
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status;
            }
            let error = if exceeded.load(Ordering::Acquire) {
                too_large()
            } else if expired() {
                timed_out()
            } else {
                poll();
                continue;
            };
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        };

        // A background process started by the child can keep the pipes open after it exits.
        // Wait for the input to be fully written and the output fully read, within the deadline.
        let pending = || {
            !stdout_thread.is_finished()
                || !stderr_thread.is_finished()
                || stdin_thread.as_ref().is_some_and(|t| !t.is_finished())
        };
        while pending() && !exceeded.load(Ordering::Acquire) {
            if expired() {
                return Err(timed_out());
            }
            poll();
        }
        if exceeded.load(Ordering::Acquire) {
            return Err(too_large());
        }
        if let Some(thread) = stdin_thread {
            let _ = thread.join();
        }
        Ok(ExecOutput {
            status: status.code(),
            status_text: status.to_string(),
            stdout: stdout_thread.join().unwrap_or_default(),
            stderr: stderr_thread.join().unwrap_or_default(),
        })
    }

    fn is_executable(&self, path: &Path) -> bool {
        // `metadata` follows symlinks, so a dangling symlink is rejected.
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        meta.is_file()
    }

    #[cfg(not(feature = "process-io"))]
    fn execute(&self, _command: &str, _args: &[String], _options: &ExecOptions) -> Result<ExecOutput, IoError> {
        Err(IoError::Other(Cow::Borrowed(
            "process execution is not compiled into this build",
        )))
    }
}

/// Prompts on stderr and reads a line from the controlling terminal. `None` when there is no
/// terminal or it hits end of file.
pub(crate) fn process_tty_line(message: &str) -> Result<Option<String>, IoError> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = message;
        Ok(None)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::BufRead;
        #[cfg(windows)]
        const TTY: &str = "CONIN$";
        #[cfg(not(windows))]
        const TTY: &str = "/dev/tty";

        let Ok(tty) = std::fs::File::open(TTY) else {
            return Ok(None);
        };
        super::process_stderr(message)?;
        let mut line = String::new();
        let read = std::io::BufReader::new(tty)
            .read_line(&mut line)
            .map_err(|e| IoError::Other(Cow::Owned(format!("failed to read from terminal: {e}"))))?;
        if read == 0 {
            return Ok(None);
        }
        line.truncate(line.trim_end_matches(['\n', '\r']).len());
        Ok(Some(line))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(feature = "process-io", unix))]
    use super::super::EnvInherit;
    use super::*;

    #[cfg(feature = "http")]
    #[rstest::rstest]
    #[case("HEAD", 200, true)]
    #[case("head", 200, true)]
    #[case("GET", 204, true)]
    #[case("GET", 200, false)]
    #[case("POST", 200, false)]
    fn test_response_has_no_body(#[case] method: &str, #[case] status: u16, #[case] expected: bool) {
        let status = ureq::http::StatusCode::from_u16(status).unwrap();
        assert_eq!(response_has_no_body(method, status), expected);
    }

    #[cfg(feature = "http")]
    #[rstest::rstest]
    #[case::empty(0)]
    #[case::below_limit(2)]
    #[case::above_limit(20)]
    fn test_map_concurrent_keeps_order_and_limit(#[case] count: usize) {
        const LIMIT: usize = 4;
        let (running, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let items: Vec<usize> = (0..count).collect();
        let results = map_concurrent(&items, LIMIT, |item| {
            peak.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(5));
            running.fetch_sub(1, Ordering::SeqCst);
            item * 2
        });
        assert_eq!(results, items.iter().map(|i| Some(i * 2)).collect::<Vec<_>>());
        assert!(peak.into_inner() <= LIMIT);
    }

    /// `PATH` lookup must skip entries a spawn would reject, so a later runnable copy is found.
    #[cfg(unix)]
    #[rstest::rstest]
    #[case::executable_file("exec", true)]
    #[case::symlink_to_executable("link_to_exec", true)]
    #[case::non_executable_file("plain", false)]
    #[case::dangling_symlink("dangling", false)]
    #[case::directory("dir", false)]
    #[case::missing("missing", false)]
    fn test_is_executable(#[case] name: &str, #[case] expected: bool) {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        std::fs::write(root.join("exec"), "").unwrap();
        std::fs::set_permissions(root.join("exec"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(root.join("plain"), "").unwrap();
        std::fs::set_permissions(root.join("plain"), std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(root.join("exec"), root.join("link_to_exec")).unwrap();
        symlink(root.join("nowhere"), root.join("dangling")).unwrap();
        std::fs::create_dir(root.join("dir")).unwrap();

        assert_eq!(NativeIo::default().is_executable(&root.join(name)), expected);
    }

    #[rstest::rstest]
    #[case::at_limit(4, true)]
    #[case::over_limit(3, false)]
    fn test_reads_are_limited(#[case] limit: u64, #[case] ok: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        std::fs::write(&path, "abcd").unwrap();
        let io = NativeIo::default().with_max_read_size(limit);

        assert_eq!(io.read_to_string(&path).is_ok(), ok);
        assert_eq!(io.read_bytes(&path).is_ok(), ok);
    }

    #[cfg(all(unix, feature = "process-io"))]
    #[rstest::rstest]
    #[case::endless_stdout("yes")]
    #[case::endless_stderr("yes >&2")]
    #[case::background_writer("yes & exit 0")]
    fn test_command_output_is_limited(#[case] script: &str) {
        let io = NativeIo::default().with_max_read_size(1024);
        let result = io.execute("sh", &["-c".to_string(), script.to_string()], &ExecOptions::default());

        assert!(result.unwrap_err().to_string().contains("maximum read size"));
    }

    #[test]
    fn test_read_write_round_trip() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("file.txt");
        let io = NativeIo::default();

        io.write(&path, b"hello world").unwrap();
        assert_eq!(io.read_to_string(&path).unwrap(), "hello world");
        assert_eq!(io.read_bytes(&path).unwrap(), b"hello world");
        assert!(io.exists(&path).unwrap());
    }

    #[test]
    fn test_read_to_string_missing_file_is_not_found() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("missing.txt");
        let io = NativeIo::default();

        assert!(matches!(io.read_to_string(&path), Err(IoError::NotFound(_))));
        assert!(!io.exists(&path).unwrap());
    }

    #[test]
    fn test_read_dir_lists_entries() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        std::fs::create_dir(dir.path().join("subdir")).unwrap();
        let io = NativeIo::default();

        let mut entries = io.read_dir(dir.path()).unwrap();
        entries.sort();
        assert_eq!(
            entries,
            vec![(dir.path().join("a.txt"), false), (dir.path().join("subdir"), true),]
        );
    }

    #[test]
    fn test_metadata_reports_file_kind_size_and_modified() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "hello").unwrap();
        let io = NativeIo::default();

        let meta = io.metadata(&path).unwrap();
        assert_eq!(meta.kind, FileKind::File);
        assert_eq!(meta.size, 5);
        assert!(meta.modified.is_some());
    }

    #[test]
    fn test_metadata_reports_dir_kind() {
        let dir = tempfile::TempDir::new().unwrap();
        let io = NativeIo::default();

        let meta = io.metadata(dir.path()).unwrap();
        assert_eq!(meta.kind, FileKind::Dir);
    }

    #[test]
    fn test_metadata_missing_path_is_not_found() {
        let dir = tempfile::TempDir::new().unwrap();
        let io = NativeIo::default();

        assert!(matches!(
            io.metadata(&dir.path().join("missing.txt")),
            Err(IoError::NotFound(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn test_metadata_reports_symlink_kind_without_following() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("target.txt");
        std::fs::write(&target, "hello world").unwrap();
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let io = NativeIo::default();

        let meta = io.metadata(&link).unwrap();
        assert_eq!(meta.kind, FileKind::Symlink);
    }

    #[cfg(unix)]
    #[test]
    fn test_metadata_handles_symlink_cycle_without_following() {
        let dir = tempfile::TempDir::new().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        let io = NativeIo::default();

        // lstat never follows the link, so a cyclic symlink resolves instantly.
        let meta = io.metadata(&a).unwrap();
        assert_eq!(meta.kind, FileKind::Symlink);
    }

    #[cfg(unix)]
    #[test]
    fn test_metadata_denied_by_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "hello").unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let io = NativeIo::default();

        let result = io.metadata(&path);
        // A root-run process (e.g. inside a container) ignores permission bits, so only
        // assert when the OS actually enforced them here; otherwise the test would flake.
        let permissions_enforced = std::fs::metadata(&path).is_err();

        // Restore permissions so the tempdir can be cleaned up.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        if permissions_enforced {
            assert!(result.is_err());
        }
    }

    #[test]
    fn test_canonicalize_falls_back_on_missing_path() {
        let io = NativeIo::default();
        let missing = PathBuf::from("/definitely/does/not/exist/anywhere");
        assert_eq!(io.canonicalize(&missing), missing);
    }

    #[test]
    fn test_env_var_round_trip() {
        let io = NativeIo::default();
        // SAFETY: test-only, single-threaded within this test's execution.
        unsafe { std::env::set_var("MQ_IO_TEST_ENV_VAR", "test-value") };
        assert_eq!(io.env_var("MQ_IO_TEST_ENV_VAR").unwrap(), "test-value");
        unsafe { std::env::remove_var("MQ_IO_TEST_ENV_VAR") };
        assert!(matches!(io.env_var("MQ_IO_TEST_ENV_VAR"), Err(IoError::NotFound(_))));
    }

    #[test]
    fn test_home_dir_and_current_dir_are_resolvable() {
        let io = NativeIo::default();
        assert_eq!(io.home_dir(), dirs::home_dir());
        assert_eq!(io.current_dir(), std::env::current_dir().ok());
    }

    #[cfg(feature = "http-import-ureq")]
    #[test]
    fn test_fetch_rejects_non_https() {
        let io = NativeIo::default();
        assert!(matches!(io.fetch("http://example.com"), Err(IoError::Other(_))));
    }

    #[cfg(all(feature = "process-io", unix))]
    fn sh(io: &NativeIo, script: &str, options: &ExecOptions) -> Result<ExecOutput, IoError> {
        io.execute("sh", &["-c".to_string(), script.to_string()], options)
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_reports_exit_status_and_both_streams() {
        let out = sh(
            &NativeIo::default(),
            "echo out; echo err >&2; exit 3",
            &ExecOptions::default(),
        )
        .unwrap();
        assert_eq!(
            out,
            ExecOutput {
                status: Some(3),
                status_text: "exit status: 3".to_string(),
                stdout: "out\n".to_string(),
                stderr: "err\n".to_string(),
            }
        );
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_status_is_none_when_killed_by_signal() {
        let out = sh(&NativeIo::default(), "kill -9 $$", &ExecOptions::default()).unwrap();
        assert_eq!(out.status, None);
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_passes_stdin_and_cwd() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let options = ExecOptions {
            cwd: Some(dir.to_string_lossy().into_owned()),
            stdin: Some("piped".to_string()),
            ..Default::default()
        };
        let out = sh(&NativeIo::default(), "cat; pwd", &options).unwrap();
        assert_eq!(out.stdout, format!("piped{}\n", dir.display()));
    }

    #[cfg(all(feature = "process-io", unix))]
    #[rstest::rstest]
    #[case::inherits_by_default(EnvInherit::All, &[], "inherited|")]
    #[case::inherit_nothing_drops_parent(EnvInherit::Only { base: false, names: vec![] }, &[], "|")]
    #[case::inherit_named(EnvInherit::Only { base: false, names: vec!["MQ_NATIVE_PARENT".to_string()] }, &[], "inherited|")]
    #[case::env_adds_to_inherited(EnvInherit::All, &[("MQ_NATIVE_EXTRA", "extra")], "inherited|extra")]
    #[case::env_with_inherit_nothing(EnvInherit::Only { base: false, names: vec![] }, &[("MQ_NATIVE_EXTRA", "extra")], "|extra")]
    fn test_execute_env_options(#[case] inherit_env: EnvInherit, #[case] env: &[(&str, &str)], #[case] expected: &str) {
        unsafe { std::env::set_var("MQ_NATIVE_PARENT", "inherited") };
        let options = ExecOptions {
            inherit_env,
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        };
        let script = "printf '%s|%s' \"$MQ_NATIVE_PARENT\" \"$MQ_NATIVE_EXTRA\"";
        let out = NativeIo::default()
            .execute("/bin/sh", &["-c".to_string(), script.to_string()], &options)
            .unwrap();
        assert_eq!(out.stdout, expected);
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_closes_stdin_without_input() {
        let out = sh(&NativeIo::default(), "cat", &ExecOptions::default()).unwrap();
        assert_eq!(out.stdout, "");
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_large_stdin_and_stdout_do_not_deadlock() {
        let input = "x".repeat(1 << 20);
        let options = ExecOptions {
            stdin: Some(input.clone()),
            ..Default::default()
        };
        let out = sh(&NativeIo::default(), "cat", &options).unwrap();
        assert_eq!(out.stdout.len(), input.len());
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_timeout_kills_the_child() {
        let options = ExecOptions {
            timeout: Some(std::time::Duration::from_millis(100)),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let err = sh(&NativeIo::default(), "sleep 30", &options).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[cfg(all(feature = "process-io", unix))]
    #[test]
    fn test_execute_waits_for_stdin_held_by_a_background_process() {
        let dir = tempfile::TempDir::new().unwrap();
        let count = dir.path().join("count");
        let input = "x".repeat(1 << 20);
        let options = ExecOptions {
            stdin: Some(input.clone()),
            ..Default::default()
        };
        let script = format!(
            "exec 3<&0; (sleep 0.2; wc -c <&3 > '{}') >/dev/null 2>&1 &",
            count.display()
        );
        let out = sh(&NativeIo::default(), &script, &options).unwrap();
        assert_eq!(out.status, Some(0));

        let started = std::time::Instant::now();
        let written = loop {
            let text = std::fs::read_to_string(&count).unwrap_or_default();
            if text.ends_with('\n') || started.elapsed() > std::time::Duration::from_secs(10) {
                break text;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(written.trim(), input.len().to_string());
    }

    #[cfg(all(feature = "process-io", unix))]
    #[rstest::rstest]
    #[case::stdin("exec 3<&0; sleep 5 >/dev/null 2>&1 &", Some("x".repeat(1 << 20)))]
    #[case::stdout("sleep 5 &", None)]
    fn test_execute_timeout_covers_pipes_held_by_a_background_process(
        #[case] script: &str,
        #[case] stdin: Option<String>,
    ) {
        let options = ExecOptions {
            stdin,
            timeout: Some(std::time::Duration::from_millis(200)),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let err = sh(&NativeIo::default(), script, &options).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[cfg(feature = "process-io")]
    #[test]
    fn test_execute_reports_missing_command() {
        let io = NativeIo::default();
        assert!(matches!(
            io.execute("mq-this-command-should-not-exist", &[], &ExecOptions::default()),
            Err(IoError::Other(_))
        ));
    }
}
