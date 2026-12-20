use super::{ExecOptions, ExecOutput, FileKind, FileMetadata, HttpResponse, Io, IoError, IoReader, StdStream};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

/// In-memory [`Io`]: file writes, environment variables, and fetch/HTTP responses all
/// live in-process instead of touching the real filesystem/network. Useful both for unit
/// tests that only need to assert *what was asked for*, and for embeddings (e.g. `mq-test`)
/// that want a hermetic `Io` a query can read from and, via [`Self::set_fetch_response`],
/// write to at runtime.
///
/// Uses a `Mutex` unconditionally (rather than switching between `RefCell`
/// and `RwLock` under the `sync` feature like the rest of this crate) since
/// the extra lock overhead is irrelevant for an in-memory fake, and this
/// avoids maintaining two variants.
#[derive(Debug, Default)]
pub struct MemIo {
    files: Mutex<HashMap<PathBuf, Vec<u8>>>,
    dirs: Mutex<HashSet<PathBuf>>,
    env: Mutex<HashMap<String, String>>,
    fetch_responses: Mutex<HashMap<String, HttpResponse<String>>>,
    command_responses: Mutex<HashMap<String, String>>,
    home: Option<PathBuf>,
    cwd: Option<PathBuf>,
    open_readers: Arc<AtomicUsize>,
    console: Option<Mutex<MemConsole>>,
}

#[derive(Debug, Default)]
struct MemConsole {
    stdout: String,
    stderr: String,
    stdin: VecDeque<String>,
}

/// Reader over a snapshot of a file that counts itself in [`MemIo::open_readers`] until dropped.
struct TrackedReader {
    inner: std::io::Cursor<Vec<u8>>,
    open_readers: Arc<AtomicUsize>,
}

impl std::io::Read for TrackedReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl std::io::BufRead for TrackedReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.inner.consume(amt)
    }
}

impl Drop for TrackedReader {
    fn drop(&mut self) {
        self.open_readers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Key `execute`/`with_command_response` use to look up a mocked command's output:
/// the command followed by its space-joined args, e.g. `"git status --short"`.
fn command_key(command: &str, args: &[String]) -> String {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

impl MemIo {
    /// Whether `path` is a directory made by `create_dir_all`, or an ancestor of one.
    fn is_dir(&self, path: &Path) -> bool {
        self.dirs.lock().unwrap().iter().any(|dir| dir.starts_with(path))
    }

    /// Number of readers from [`Io::open_read`] that have not been dropped yet.
    pub fn open_readers(&self) -> usize {
        self.open_readers.load(Ordering::SeqCst)
    }

    /// Adds a file at `path`.
    pub fn with_file(self, path: impl Into<PathBuf>, content: impl Into<Vec<u8>>) -> Self {
        self.files.lock().unwrap().insert(path.into(), content.into());
        self
    }

    /// Sets an environment variable.
    pub fn with_env(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.lock().unwrap().insert(key.into(), value.into());
        self
    }

    /// Sets the body returned by `fetch` and `http_request` for `url`.
    pub fn with_fetch_response(self, url: impl Into<String>, body: impl Into<String>) -> Self {
        self.fetch_responses
            .lock()
            .unwrap()
            .insert(url.into(), HttpResponse::ok(body));
        self
    }

    /// Sets the stdout returned for running `command` with `args`.
    pub fn with_command_response(self, command: impl Into<String>, args: &[String], output: impl Into<String>) -> Self {
        let key = command_key(&command.into(), args);
        self.command_responses.lock().unwrap().insert(key, output.into());
        self
    }

    /// Sets the home directory.
    pub fn with_home(mut self, path: impl Into<PathBuf>) -> Self {
        self.home = Some(path.into());
        self
    }

    /// Sets the current directory.
    pub fn with_cwd(mut self, path: impl Into<PathBuf>) -> Self {
        self.cwd = Some(path.into());
        self
    }

    /// Keeps `print`/`stderr`/`input`/`prompt` in memory instead of the process streams.
    pub fn capture_console(mut self) -> Self {
        self.console.get_or_insert_with(Default::default);
        self
    }

    /// Queues a line for `input` and `prompt`. Implies [`Self::capture_console`].
    pub fn with_stdin_line(self, line: impl Into<String>) -> Self {
        let this = self.capture_console();
        if let Some(console) = &this.console {
            console.lock().unwrap().stdin.push_back(line.into());
        }
        this
    }

    /// Lines written to stdout so far, if console capture is on.
    pub fn stdout_lines(&self) -> Vec<String> {
        self.console
            .as_ref()
            .map(|console| console.lock().unwrap().stdout.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// Lines written to stderr so far, if console capture is on.
    pub fn stderr_lines(&self) -> Vec<String> {
        self.console
            .as_ref()
            .map(|console| console.lock().unwrap().stderr.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    fn fetch_response(&self, url: &str) -> Result<HttpResponse<String>, IoError> {
        self.fetch_responses
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| IoError::NotFound(Cow::Owned(url.to_string())))
    }
}

impl Io for MemIo {
    fn read_to_string(&self, path: &Path) -> Result<String, IoError> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .ok_or_else(|| IoError::NotFound(Cow::Owned(path.display().to_string())))
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, IoError> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| IoError::NotFound(Cow::Owned(path.display().to_string())))
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn IoReader>, IoError> {
        let inner = std::io::Cursor::new(self.read_bytes(path)?);
        self.open_readers.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(TrackedReader {
            inner,
            open_readers: Arc::clone(&self.open_readers),
        }))
    }

    fn write(&self, path: &Path, content: &[u8]) -> Result<(), IoError> {
        self.files.lock().unwrap().insert(path.to_path_buf(), content.to_vec());
        Ok(())
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), IoError> {
        if self.files.lock().unwrap().contains_key(path) {
            return Err(IoError::Other(Cow::Owned(format!(
                "{} exists and is not a directory",
                path.display()
            ))));
        }
        self.dirs.lock().unwrap().insert(path.to_path_buf());
        Ok(())
    }

    fn exists(&self, path: &Path) -> Result<bool, IoError> {
        Ok(self.files.lock().unwrap().contains_key(path) || self.is_dir(path))
    }

    fn file_size(&self, path: &Path) -> Result<u64, IoError> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|bytes| bytes.len() as u64)
            .ok_or_else(|| IoError::NotFound(Cow::Owned(path.display().to_string())))
    }

    /// No mtime tracking (this is an in-memory fake with no clock of its own), so
    /// `modified` is always `None`. A path is a `Dir` if it was created by `create_dir_all`
    /// (or is an ancestor of one) or is a strict ancestor of some registered file.
    fn metadata(&self, path: &Path) -> Result<FileMetadata, IoError> {
        let files = self.files.lock().unwrap();
        if let Some(bytes) = files.get(path) {
            return Ok(FileMetadata {
                kind: FileKind::File,
                size: bytes.len() as u64,
                modified: None,
            });
        }
        if self.is_dir(path) || files.keys().any(|p| p.as_path() != path && p.starts_with(path)) {
            return Ok(FileMetadata {
                kind: FileKind::Dir,
                size: 0,
                modified: None,
            });
        }
        Err(IoError::NotFound(Cow::Owned(path.display().to_string())))
    }

    fn read_dir(&self, path: &Path) -> Result<Vec<(PathBuf, bool)>, IoError> {
        let files = self.files.lock().unwrap();
        let dirs = self.dirs.lock().unwrap();
        Ok(files
            .keys()
            .filter(|p| p.parent() == Some(path))
            .map(|p| (p.clone(), false))
            .chain(
                dirs.iter()
                    .filter(|p| p.parent() == Some(path))
                    .map(|p| (p.clone(), true)),
            )
            .collect())
    }

    fn canonicalize(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    fn env_var(&self, name: &str) -> Result<String, IoError> {
        self.env
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| IoError::NotFound(Cow::Owned(format!("env var `{name}`"))))
    }

    fn env_vars(&self) -> Result<Vec<(String, String)>, IoError> {
        Ok(self.env.lock().unwrap().clone().into_iter().collect())
    }

    fn fetch(&self, url: &str) -> Result<String, IoError> {
        self.fetch_response(url)?.into_success_body()
    }

    fn http_request(
        &self,
        _method: &str,
        url: &str,
        _body: Option<&[u8]>,
        _headers: &[(String, String)],
    ) -> Result<HttpResponse, IoError> {
        let HttpResponse { status, headers, body } = self.fetch_response(url)?;
        Ok(HttpResponse {
            status,
            headers,
            body: Box::new(std::io::Cursor::new(body.into_bytes())),
        })
    }

    fn home_dir(&self) -> Option<PathBuf> {
        self.home.clone()
    }

    fn current_dir(&self) -> Option<PathBuf> {
        self.cwd.clone()
    }

    fn set_fetch_response(&self, url: &str, body: &str) -> Result<(), IoError> {
        self.set_http_response(url, HttpResponse::ok(body))
    }

    fn set_http_response(&self, url: &str, response: HttpResponse<String>) -> Result<(), IoError> {
        self.fetch_responses.lock().unwrap().insert(url.to_string(), response);
        Ok(())
    }

    fn write_stdout(&self, text: &str) -> Result<(), IoError> {
        match &self.console {
            Some(console) => {
                console.lock().unwrap().stdout.push_str(text);
                Ok(())
            }
            None => super::process_stdout(text),
        }
    }

    fn write_stderr(&self, text: &str) -> Result<(), IoError> {
        match &self.console {
            Some(console) => {
                console.lock().unwrap().stderr.push_str(text);
                Ok(())
            }
            None => super::process_stderr(text),
        }
    }

    /// Never a terminal, so queries under test do not depend on how they were launched.
    fn is_terminal(&self, _stream: StdStream) -> bool {
        false
    }

    /// Prompts go to stderr and answers come from the `input` queue. Without console capture,
    /// or with an empty queue, there is no terminal.
    fn read_tty_line(&self, message: &str) -> Result<Option<String>, IoError> {
        let Some(console) = &self.console else {
            return Ok(None);
        };
        let mut console = console.lock().unwrap();
        console.stderr.push_str(message);
        Ok(console.stdin.pop_front())
    }

    /// Returns at once so queries under test do not wait.
    fn sleep(&self, _duration: std::time::Duration) -> Result<(), IoError> {
        Ok(())
    }

    fn read_stdin_line(&self) -> Result<String, IoError> {
        match &self.console {
            Some(console) => console
                .lock()
                .unwrap()
                .stdin
                .pop_front()
                .ok_or(IoError::NotFound(Cow::Borrowed("stdin line"))),
            None => super::process_stdin_line(),
        }
    }

    fn execute(&self, command: &str, args: &[String], _options: &ExecOptions) -> Result<ExecOutput, IoError> {
        let key = command_key(command, args);
        self.command_responses
            .lock()
            .unwrap()
            .get(&key)
            .map(|stdout| ExecOutput {
                status: Some(0),
                status_text: "exit status: 0".to_string(),
                stdout: stdout.clone(),
                stderr: String::new(),
            })
            .ok_or_else(|| IoError::NotFound(Cow::Owned(format!("command `{key}`"))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_round_trip() {
        let io = MemIo::default().with_file("/a.txt", "hello");
        assert_eq!(io.read_to_string(Path::new("/a.txt")).unwrap(), "hello");
        assert_eq!(io.read_bytes(Path::new("/a.txt")).unwrap(), b"hello");
        assert!(io.exists(Path::new("/a.txt")).unwrap());
    }

    #[test]
    fn test_create_dir_all_makes_nested_dirs_visible() {
        let io = MemIo::default();
        io.create_dir_all(Path::new("/a/b/c")).unwrap();
        assert!(io.exists(Path::new("/a/b/c")).unwrap());
        assert_eq!(io.metadata(Path::new("/a/b")).unwrap().kind, FileKind::Dir);
        io.create_dir_all(Path::new("/a/b/c")).unwrap();
    }

    #[test]
    fn test_create_dir_all_rejects_an_existing_file() {
        let io = MemIo::default().with_file("/a.txt", "x");
        assert!(io.create_dir_all(Path::new("/a.txt")).is_err());
    }

    #[test]
    fn test_missing_file_is_not_found() {
        let io = MemIo::default();
        assert!(matches!(
            io.read_to_string(Path::new("/missing.txt")),
            Err(IoError::NotFound(_))
        ));
        assert!(!io.exists(Path::new("/missing.txt")).unwrap());
    }

    #[test]
    fn test_write_then_read() {
        let io = MemIo::default();
        io.write(Path::new("/a.txt"), b"written").unwrap();
        assert_eq!(io.read_to_string(Path::new("/a.txt")).unwrap(), "written");
    }

    #[test]
    fn test_env_var_and_fetch() {
        let io = MemIo::default()
            .with_env("FOO", "bar")
            .with_fetch_response("https://example.com", "body");
        assert_eq!(io.env_var("FOO").unwrap(), "bar");
        assert!(matches!(io.env_var("MISSING"), Err(IoError::NotFound(_))));
        assert_eq!(io.fetch("https://example.com").unwrap(), "body");
        assert!(matches!(
            io.fetch("https://missing.example.com"),
            Err(IoError::NotFound(_))
        ));
    }

    #[test]
    fn test_set_fetch_response_seeds_a_new_url_at_runtime() {
        let io = MemIo::default();
        assert!(matches!(io.fetch("https://example.com"), Err(IoError::NotFound(_))));
        io.set_fetch_response("https://example.com", "body").unwrap();
        assert_eq!(io.fetch("https://example.com").unwrap(), "body");
    }

    #[test]
    fn test_set_fetch_response_overwrites_an_existing_url() {
        let io = MemIo::default().with_fetch_response("https://example.com", "old");
        io.set_fetch_response("https://example.com", "new").unwrap();
        assert_eq!(io.fetch("https://example.com").unwrap(), "new");
    }

    #[test]
    fn test_execute_returns_seeded_response_and_not_found_otherwise() {
        let io = MemIo::default().with_command_response("git", &["status".to_string()], "clean");
        assert_eq!(
            io.execute("git", &["status".to_string()], &ExecOptions::default())
                .unwrap()
                .stdout,
            "clean"
        );
        assert!(matches!(
            io.execute("git", &["log".to_string()], &ExecOptions::default()),
            Err(IoError::NotFound(_))
        ));
    }

    #[test]
    fn test_metadata_reports_file_kind_and_size() {
        let io = MemIo::default().with_file("/a.txt", "hello");
        let meta = io.metadata(Path::new("/a.txt")).unwrap();
        assert_eq!(meta.kind, FileKind::File);
        assert_eq!(meta.size, 5);
        assert_eq!(meta.modified, None);
    }

    #[test]
    fn test_metadata_reports_dir_kind_for_implied_directory() {
        let io = MemIo::default().with_file("/dir/a.txt", "a");
        let meta = io.metadata(Path::new("/dir")).unwrap();
        assert_eq!(meta.kind, FileKind::Dir);
    }

    #[test]
    fn test_metadata_missing_path_is_not_found() {
        let io = MemIo::default();
        assert!(matches!(
            io.metadata(Path::new("/missing.txt")),
            Err(IoError::NotFound(_))
        ));
    }

    #[test]
    fn test_read_dir_lists_direct_children() {
        let io = MemIo::default()
            .with_file("/dir/a.txt", "a")
            .with_file("/dir/b.txt", "b");
        let mut entries = io.read_dir(Path::new("/dir")).unwrap();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                (PathBuf::from("/dir/a.txt"), false),
                (PathBuf::from("/dir/b.txt"), false)
            ]
        );
    }

    #[test]
    fn test_open_readers_tracks_open_and_dropped_readers() {
        let io = MemIo::default().with_file("/a.txt", "hello");
        assert_eq!(io.open_readers(), 0);

        let first = io.open_read(Path::new("/a.txt")).unwrap();
        let second = io.open_read(Path::new("/a.txt")).unwrap();
        assert_eq!(io.open_readers(), 2);

        drop(first);
        assert_eq!(io.open_readers(), 1);
        drop(second);
        assert_eq!(io.open_readers(), 0);
    }

    #[test]
    fn test_open_readers_unchanged_when_open_read_fails() {
        let io = MemIo::default();
        assert!(io.open_read(Path::new("/missing.txt")).is_err());
        assert_eq!(io.open_readers(), 0);
    }
}
