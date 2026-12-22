//! Atomic writes for `-o`/`--output`: write to a temp file next to the
//! target, then `fsync` + `rename` in [`OutputSink::finish`], so a crash or
//! full disk mid-write can't leave a truncated file at the destination.
//!
//! [`ClobberMode`] adds `--no-clobber` (fail if the target already existed)
//! and `--append`. Atomic append is crash-safe but not concurrency-safe
//! (read-modify-rename can race); use `--atomic-output never` for
//! concurrent-safe appends across processes.

use crate::terminal::{Filter, TerminalWriter};
use miette::IntoDiagnostic;
use miette::miette;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum AtomicOutput {
    /// Atomic for a missing or regular-file target; direct write for pipes/devices.
    /// Later inputs of the same run append directly.
    #[default]
    Auto,
    /// Always write atomically, even over pipes/devices.
    Always,
    /// Always write directly to the target path, truncating it up front.
    Never,
}

/// How `-o`/`--output` treats a pre-existing target, for the current process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ClobberMode {
    /// Truncate (direct) or replace (atomic) the target, as today.
    #[default]
    Overwrite,
    /// Fail if the target already existed the first time this process opened it.
    NoClobber,
    /// Add to whatever is already at the target instead of replacing it.
    Append,
}

/// What this run has done with `-o`, shared by every write to it.
#[derive(Debug, Default)]
pub(crate) struct OutputState {
    /// Set once the target has been opened successfully.
    claimed: AtomicBool,
    /// Kept open so that later writes don't reopen the file, which dominates `--stream -o`.
    /// Never a truncating handle to a regular file, whose offset would miss other writers' appends.
    direct: Mutex<Option<(Arc<fs::File>, FileId)>>,
}

/// Device and inode, to notice that log rotation replaced the path. Std has no stable
/// equivalent elsewhere, so nothing is kept open there.
type FileId = (u64, u64);

#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_meta: &fs::Metadata) -> Option<FileId> {
    None
}

pub(crate) struct SharedFile(Arc<fs::File>);

impl Write for SharedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

/// Whether stdout is redirected to a regular file.
fn stdout_is_file() -> bool {
    static IS_FILE: OnceLock<bool> = OnceLock::new();

    *IS_FILE.get_or_init(|| {
        #[cfg(unix)]
        let handle = std::os::fd::AsFd::as_fd(&io::stdout()).try_clone_to_owned();
        #[cfg(windows)]
        let handle = std::os::windows::io::AsHandle::as_handle(&io::stdout()).try_clone_to_owned();
        #[cfg(any(unix, windows))]
        return handle
            .and_then(|handle| fs::File::from(handle).metadata())
            .is_ok_and(|meta| meta.is_file());
        #[cfg(not(any(unix, windows)))]
        false
    })
}

/// Removes the temporary file on drop, so a failed write leaves nothing behind.
pub(crate) struct TempPath(PathBuf);

impl Drop for TempPath {
    fn drop(&mut self) {
        // Already gone after a successful rename.
        let _ = fs::remove_file(&self.0);
    }
}

/// Call [`OutputSink::finish`] once done writing.
pub(crate) enum OutputSink {
    Stdout(TerminalWriter<io::StdoutLock<'static>>),
    BufferedStdout(TerminalWriter<BufWriter<io::StdoutLock<'static>>>),
    Direct(BufWriter<SharedFile>),
    Atomic {
        writer: BufWriter<fs::File>,
        temp_path: TempPath,
        target_path: PathBuf,
    },
}

impl Write for OutputSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            OutputSink::Stdout(w) => w.write(buf),
            OutputSink::BufferedStdout(w) => w.write(buf),
            OutputSink::Direct(w) => w.write(buf),
            OutputSink::Atomic { writer, .. } => writer.write(buf),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            OutputSink::Stdout(w) => w.write_all(buf),
            OutputSink::BufferedStdout(w) => w.write_all(buf),
            OutputSink::Direct(w) => w.write_all(buf),
            OutputSink::Atomic { writer, .. } => writer.write_all(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            OutputSink::Stdout(w) => w.flush(),
            OutputSink::BufferedStdout(w) => w.flush(),
            OutputSink::Direct(w) => w.flush(),
            OutputSink::Atomic { writer, .. } => writer.flush(),
        }
    }
}

impl OutputSink {
    /// `state` marks whether this run already opened `output_file`, so
    /// `--no-clobber` only checks existence once per run. Only a successful open claims it.
    pub(crate) fn open(
        output_file: &Option<PathBuf>,
        atomic: AtomicOutput,
        unbuffered: bool,
        clobber: ClobberMode,
        state: &OutputState,
        filter: Filter,
    ) -> miette::Result<Self> {
        match output_file {
            Some(path) => Self::open_file(path, atomic, clobber, state),
            None if unbuffered => Ok(OutputSink::Stdout(TerminalWriter::new(io::stdout().lock(), filter))),
            None => Ok(OutputSink::BufferedStdout(TerminalWriter::new(
                BufWriter::new(io::stdout().lock()),
                filter,
            ))),
        }
    }

    fn open_file(path: &Path, atomic: AtomicOutput, clobber: ClobberMode, state: &OutputState) -> miette::Result<Self> {
        let mut direct = state.direct.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((file, id)) = direct.as_ref() {
            if fs::metadata(path).ok().and_then(|meta| file_id(&meta)) == Some(*id) {
                return Ok(OutputSink::Direct(BufWriter::new(SharedFile(Arc::clone(file)))));
            }
            *direct = None;
        }

        let is_first_open = !state.claimed.load(Ordering::SeqCst);
        // Later inputs add to the output like a shell redirect, instead of replacing earlier ones.
        let clobber = if is_first_open { clobber } else { ClobberMode::Append };

        if clobber == ClobberMode::NoClobber && is_first_open && Self::target_exists(path)? {
            return Err(Self::no_clobber_error(path));
        }

        let use_atomic = match atomic {
            AtomicOutput::Never => false,
            AtomicOutput::Always => true,
            // An atomic append rewrites the whole target, which is quadratic over many inputs.
            AtomicOutput::Auto => is_first_open && Self::target_supports_atomic(path)?,
        };

        let sink = Self::open_target(path, use_atomic, clobber, is_first_open)?;
        if let OutputSink::Direct(writer) = &sink {
            let file = &writer.get_ref().0;
            let meta = file.metadata().into_diagnostic()?;
            // Pipes and devices have no offset, and reopening a FIFO would end its reader's input.
            if clobber == ClobberMode::Append || !meta.is_file() {
                *direct = file_id(&meta).map(|id| (Arc::clone(file), id));
            }
        }
        // Claim only after a successful open, so a refused `--no-clobber` stays enforced on retry.
        state.claimed.store(true, Ordering::SeqCst);
        Ok(sink)
    }

    fn open_target(path: &Path, use_atomic: bool, clobber: ClobberMode, is_first_open: bool) -> miette::Result<Self> {
        if !use_atomic {
            let file = if clobber == ClobberMode::Append {
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .into_diagnostic()?
            } else if clobber == ClobberMode::NoClobber && is_first_open {
                // create_new closes the TOCTOU gap left by the check above.
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .map_err(|e| match e.kind() {
                        io::ErrorKind::AlreadyExists => Self::no_clobber_error(path),
                        _ => miette!(e),
                    })?
            } else {
                fs::File::create(path).into_diagnostic()?
            };
            return Ok(OutputSink::Direct(BufWriter::new(SharedFile(Arc::new(file)))));
        }

        // Replace the symlink's destination, not the link itself, like a shell redirect.
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let path = resolved.as_path();

        let (file, temp_path) = Self::create_temp_file(path)?;
        let temp_path = TempPath(temp_path);
        let mut writer = BufWriter::new(file);
        if clobber == ClobberMode::Append {
            match fs::read(path) {
                Ok(existing) => {
                    writer.write_all(&existing).into_diagnostic()?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(miette!("failed to read {} to append to it: {e}", path.display()));
                }
            }
        }
        Ok(OutputSink::Atomic {
            writer,
            temp_path,
            target_path: path.to_path_buf(),
        })
    }

    fn no_clobber_error(path: &Path) -> miette::Report {
        miette!(
            "output file already exists: {} (use --append to add to it, or drop --no-clobber to overwrite)",
            path.display()
        )
    }

    fn target_exists(path: &Path) -> miette::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(miette!(e)),
        }
    }

    /// FIFOs, sockets, and device files can't safely be replaced via `rename`.
    fn target_supports_atomic(path: &Path) -> miette::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                let file_type = meta.file_type();
                Ok(file_type.is_file() || file_type.is_symlink())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(miette!(e)),
        }
    }

    /// Same directory as `target`, so the later `rename` stays on one filesystem.
    fn create_temp_file(target: &Path) -> miette::Result<(fs::File, PathBuf)> {
        let dir = match target.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let file_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "output".to_string());

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();

        for _ in 0..64 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = dir.join(format!(".{file_name}.mq-tmp-{pid:x}-{nanos:x}-{unique:x}"));

            match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(file) => return Ok((file, candidate)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(miette!(
                        "failed to create a temporary file for atomic write in {}: {e}",
                        dir.display()
                    ));
                }
            }
        }

        Err(miette!(
            "failed to create a unique temporary file for atomic write in {}",
            dir.display()
        ))
    }

    /// Whether other processes may be appending to the same file, so that a result has to
    /// reach it in one write.
    pub(crate) fn may_be_shared(&self) -> bool {
        match self {
            OutputSink::Stdout(_) | OutputSink::BufferedStdout(_) => stdout_is_file(),
            OutputSink::Direct(_) => true,
            OutputSink::Atomic { .. } => false,
        }
    }

    pub(crate) fn finish(self) -> miette::Result<()> {
        match self {
            OutputSink::Stdout(mut w) => Self::ignore_broken_pipe(w.finish()),
            OutputSink::BufferedStdout(mut w) => Self::ignore_broken_pipe(w.finish()),
            OutputSink::Direct(mut w) => Self::ignore_broken_pipe(w.flush()),
            OutputSink::Atomic {
                writer,
                temp_path,
                target_path,
            } => Self::publish_atomic(writer, &temp_path.0, &target_path),
        }
    }

    fn publish_atomic(mut writer: BufWriter<fs::File>, temp_path: &Path, target_path: &Path) -> miette::Result<()> {
        writer.flush().into_diagnostic()?;
        let file = writer
            .into_inner()
            .map_err(|e| miette!("failed to flush temporary output file: {}", e.error()))?;
        file.sync_all().into_diagnostic()?;

        if let Ok(meta) = fs::metadata(target_path) {
            // Ownership first: chown clears setuid/setgid. Failing is fine without privilege.
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, fchown};
                let _ = fchown(&file, Some(meta.uid()), Some(meta.gid()));
            }
            let _ = fs::set_permissions(temp_path, meta.permissions());
        }
        drop(file);

        fs::rename(temp_path, target_path).into_diagnostic()?;
        Ok(())
    }

    /// `<path><suffix>`: the backup is named after the input, not the target of a symlink.
    pub(crate) fn backup_path(path: &Path, suffix: &str) -> miette::Result<PathBuf> {
        let mut name = path
            .file_name()
            .ok_or_else(|| miette!("cannot back up {}: no file name", path.display()))?
            .to_os_string();
        name.push(suffix);
        Ok(path.with_file_name(name))
    }

    /// [`Self::backup_path`] with the parent directory resolved, to compare against other paths.
    pub(crate) fn backup_destination(path: &Path, suffix: &str) -> miette::Result<PathBuf> {
        let backup = Self::backup_path(path, suffix)?;
        let parent = match backup.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let parent = fs::canonicalize(parent).map_err(|e| miette!("failed to resolve {}: {e}", parent.display()))?;
        Ok(parent.join(backup.file_name().unwrap_or_default()))
    }

    /// Replaces the regular file at `path` (following symlinks) with `data` atomically,
    /// keeping its mode. With `backup_suffix`, the previous content is first copied to
    /// `<path><suffix>`. `permit` vets the input and backup paths, and runs again right
    /// before each rename, which also fails if a path now resolves somewhere else.
    pub(crate) fn replace_file(
        path: &Path,
        data: &[u8],
        backup_suffix: Option<&str>,
        permit: &dyn Fn(&Path) -> miette::Result<()>,
    ) -> miette::Result<()> {
        let target = fs::canonicalize(path).map_err(|e| miette!("failed to resolve {}: {e}", path.display()))?;
        let is_file = fs::metadata(&target).map(|m| m.is_file()).unwrap_or(false);
        if !is_file {
            return Err(miette!("cannot edit {} in place: not a regular file", path.display()));
        }
        permit(path)?;

        if let Some(suffix) = backup_suffix {
            let backup = Self::backup_destination(path, suffix)?;
            let backup_path = Self::backup_path(path, suffix)?;
            permit(&backup_path)?;
            Self::write_backup(&target, &backup, || {
                if Self::backup_destination(path, suffix)? != backup {
                    return Err(miette!("{} changed while it was being backed up", path.display()));
                }
                permit(&backup_path)
            })?;
        }

        let (file, temp_path) = Self::create_temp_file(&target)?;
        let mut writer = BufWriter::new(file);
        let result = writer
            .write_all(data)
            .into_diagnostic()
            .and_then(|()| {
                if fs::canonicalize(path).ok().as_deref() != Some(target.as_path()) {
                    return Err(miette!("{} changed while it was being edited", path.display()));
                }
                permit(path)
            })
            .and_then(|()| Self::publish_atomic(writer, &temp_path, &target));
        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }

    /// Copies `source` to `backup` through a temporary file, so a symlink already at
    /// `backup` is replaced instead of written through.
    fn write_backup(source: &Path, backup: &Path, verify: impl FnOnce() -> miette::Result<()>) -> miette::Result<()> {
        let fail = |e: &dyn std::fmt::Display| miette!("failed to back up {}: {e}", source.display());
        let (mut file, temp_path) = Self::create_temp_file(backup)?;
        let result = (|| {
            let mut input = fs::File::open(source).map_err(|e| fail(&e))?;
            io::copy(&mut input, &mut file).map_err(|e| fail(&e))?;
            file.sync_all().map_err(|e| fail(&e))?;
            let permissions = input.metadata().map_err(|e| fail(&e))?.permissions();
            fs::set_permissions(&temp_path, permissions).map_err(|e| fail(&e))?;
            verify()?;
            fs::rename(&temp_path, backup).map_err(|e| fail(&e))
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }

    fn ignore_broken_pipe(result: io::Result<()>) -> miette::Result<()> {
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Err(e) => Err(miette!(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use scopeguard::defer;

    /// Overwrite-mode open with a fresh state, for tests that don't
    /// care about no-clobber/append.
    fn open_overwrite(target: &Option<PathBuf>, atomic: AtomicOutput, unbuffered: bool) -> miette::Result<OutputSink> {
        OutputSink::open(
            target,
            atomic,
            unbuffered,
            ClobberMode::Overwrite,
            &OutputState::default(),
            Filter::Off,
        )
    }

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mq-atomic-output-test-{name}-{}-{unique:x}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("failed to create test directory");
        dir
    }

    #[rstest]
    #[case::auto(AtomicOutput::Auto)]
    #[case::always(AtomicOutput::Always)]
    fn test_atomic_write_new_file(#[case] mode: AtomicOutput) {
        let dir = temp_dir("new-file");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");

        let mut sink = open_overwrite(&Some(target.clone()), mode, false).unwrap();
        sink.write_all(b"hello").unwrap();
        sink.finish().unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "hello");
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn test_atomic_write_overwrites_existing_file() {
        let dir = temp_dir("overwrite");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");
        fs::write(&target, "old content that is longer than new").unwrap();

        let mut sink = open_overwrite(&Some(target.clone()), AtomicOutput::Auto, false).unwrap();
        sink.write_all(b"new").unwrap();
        sink.finish().unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    }

    #[test]
    fn test_never_mode_writes_directly() {
        let dir = temp_dir("never");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");

        let mut sink = open_overwrite(&Some(target.clone()), AtomicOutput::Never, false).unwrap();
        sink.write_all(b"direct").unwrap();
        sink.finish().unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "direct");
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn test_finish_error_cleans_up_temp_file() {
        let dir = temp_dir("cleanup");
        defer! { let _ = fs::remove_dir_all(&dir); }
        // Rename onto a directory fails.
        let target = dir.join("out_dir");
        fs::create_dir(&target).unwrap();

        let mut sink = open_overwrite(&Some(target.clone()), AtomicOutput::Always, false).unwrap();
        sink.write_all(b"data").unwrap();
        assert!(sink.finish().is_err());

        let leftover: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name() != "out_dir")
            .collect();
        assert!(leftover.is_empty(), "temp file should be cleaned up on failure");
    }

    #[cfg(unix)]
    #[test]
    fn test_atomic_write_preserves_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("permissions");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();

        let mut sink = open_overwrite(&Some(target.clone()), AtomicOutput::Auto, false).unwrap();
        sink.write_all(b"new").unwrap();
        sink.finish().unwrap();

        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[cfg(unix)]
    #[test]
    fn test_atomic_write_follows_symlink() {
        let dir = temp_dir("symlink");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let real = dir.join("real.md");
        let link = dir.join("lnk.md");
        fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let mut sink = open_overwrite(&Some(link.clone()), AtomicOutput::Auto, false).unwrap();
        sink.write_all(b"new").unwrap();
        sink.finish().unwrap();

        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
    }

    /// A FIFO stands in for any special file. Unlike a Unix socket, its path is not
    /// limited by `sun_path`, so the tests don't depend on the length of `TMPDIR`.
    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        nix::unistd::mkfifo(path, nix::sys::stat::Mode::S_IRWXU).expect("failed to create fifo");
    }

    #[cfg(unix)]
    #[test]
    fn test_auto_mode_falls_back_to_direct_write_for_special_file() {
        use std::os::unix::fs::FileTypeExt;

        let dir = temp_dir("fifo");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.fifo");

        make_fifo(&target);
        assert!(fs::symlink_metadata(&target).unwrap().file_type().is_fifo());
        assert!(!OutputSink::target_supports_atomic(&target).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn test_always_mode_skips_special_file_check() {
        use std::os::unix::fs::FileTypeExt;

        let dir = temp_dir("fifo-always");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.fifo");
        make_fifo(&target);

        // `always` skips the special-file check.
        let mut sink = open_overwrite(&Some(target.clone()), AtomicOutput::Always, false).unwrap();
        sink.write_all(b"data").unwrap();
        sink.finish().unwrap();

        assert!(!fs::symlink_metadata(&target).unwrap().file_type().is_fifo());
        assert_eq!(fs::read_to_string(&target).unwrap(), "data");
    }

    #[rstest]
    #[case::auto(AtomicOutput::Auto)]
    #[case::always(AtomicOutput::Always)]
    #[case::never(AtomicOutput::Never)]
    fn test_no_clobber_fails_when_target_exists(#[case] mode: AtomicOutput) {
        let dir = temp_dir("no-clobber-exists");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");
        fs::write(&target, "original").unwrap();

        let state = OutputState::default();
        let result = OutputSink::open(
            &Some(target.clone()),
            mode,
            false,
            ClobberMode::NoClobber,
            &state,
            Filter::Off,
        );
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("expected --no-clobber to reject an existing target"),
        };

        assert!(err.to_string().contains("already exists"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    }

    #[rstest]
    #[case::auto(AtomicOutput::Auto)]
    #[case::always(AtomicOutput::Always)]
    #[case::never(AtomicOutput::Never)]
    fn test_no_clobber_succeeds_when_target_missing(#[case] mode: AtomicOutput) {
        let dir = temp_dir("no-clobber-missing");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");

        let state = OutputState::default();
        let mut sink = OutputSink::open(
            &Some(target.clone()),
            mode,
            false,
            ClobberMode::NoClobber,
            &state,
            Filter::Off,
        )
        .unwrap();
        sink.write_all(b"fresh").unwrap();
        sink.finish().unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "fresh");
    }

    #[rstest]
    #[case::overwrite_auto(ClobberMode::Overwrite, AtomicOutput::Auto)]
    #[case::overwrite_always(ClobberMode::Overwrite, AtomicOutput::Always)]
    #[case::overwrite_never(ClobberMode::Overwrite, AtomicOutput::Never)]
    #[case::no_clobber_auto(ClobberMode::NoClobber, AtomicOutput::Auto)]
    #[case::no_clobber_never(ClobberMode::NoClobber, AtomicOutput::Never)]
    fn test_second_open_in_the_same_run_adds_to_the_output(#[case] clobber: ClobberMode, #[case] mode: AtomicOutput) {
        let dir = temp_dir("second-open");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");
        let state = OutputState::default();

        for chunk in [&b"first"[..], b"second"] {
            let mut sink = OutputSink::open(&Some(target.clone()), mode, false, clobber, &state, Filter::Off).unwrap();
            sink.write_all(chunk).unwrap();
            sink.finish().unwrap();
        }

        assert_eq!(fs::read_to_string(&target).unwrap(), "firstsecond");
    }

    fn write_once(target: &Path, mode: AtomicOutput, clobber: ClobberMode, state: &OutputState, data: &str) {
        let mut sink = OutputSink::open(&Some(target.to_path_buf()), mode, false, clobber, state, Filter::Off).unwrap();
        sink.write_all(data.as_bytes()).unwrap();
        sink.finish().unwrap();
    }

    #[rstest]
    #[case::overwrite(ClobberMode::Overwrite)]
    #[case::no_clobber(ClobberMode::NoClobber)]
    fn test_later_write_does_not_overwrite_another_writers_append(#[case] clobber: ClobberMode) {
        let dir = temp_dir("external-append");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.log");
        let state = OutputState::default();

        write_once(&target, AtomicOutput::Never, clobber, &state, "one\n");
        fs::OpenOptions::new()
            .append(true)
            .open(&target)
            .unwrap()
            .write_all(b"other\n")
            .unwrap();
        write_once(&target, AtomicOutput::Never, clobber, &state, "two\n");

        assert_eq!(fs::read_to_string(&target).unwrap(), "one\nother\ntwo\n");
    }

    #[test]
    fn test_write_after_rotation_goes_to_the_new_file() {
        let dir = temp_dir("rotation");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.log");
        let rotated = dir.join("out.log.1");
        let state = OutputState::default();

        write_once(&target, AtomicOutput::Never, ClobberMode::Append, &state, "one\n");
        fs::rename(&target, &rotated).unwrap();
        fs::write(&target, "").unwrap();
        write_once(&target, AtomicOutput::Never, ClobberMode::Append, &state, "two\n");

        assert_eq!(fs::read_to_string(&rotated).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(&target).unwrap(), "two\n");
    }

    #[rstest]
    #[case::auto(AtomicOutput::Auto)]
    #[case::always(AtomicOutput::Always)]
    #[case::never(AtomicOutput::Never)]
    fn test_append_creates_target_when_missing(#[case] mode: AtomicOutput) {
        let dir = temp_dir("append-missing");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.ndjson");

        let state = OutputState::default();
        let mut sink = OutputSink::open(
            &Some(target.clone()),
            mode,
            false,
            ClobberMode::Append,
            &state,
            Filter::Off,
        )
        .unwrap();
        sink.write_all(b"{\"a\":1}\n").unwrap();
        sink.finish().unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"a\":1}\n");
    }

    #[rstest]
    #[case::auto(AtomicOutput::Auto)]
    #[case::always(AtomicOutput::Always)]
    #[case::never(AtomicOutput::Never)]
    fn test_append_preserves_existing_content(#[case] mode: AtomicOutput) {
        let dir = temp_dir("append-existing");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.ndjson");
        fs::write(&target, "{\"a\":1}\n").unwrap();

        let state = OutputState::default();
        let mut sink = OutputSink::open(
            &Some(target.clone()),
            mode,
            false,
            ClobberMode::Append,
            &state,
            Filter::Off,
        )
        .unwrap();
        sink.write_all(b"{\"a\":2}\n").unwrap();
        sink.finish().unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"a\":1}\n{\"a\":2}\n");
    }

    #[rstest]
    #[case::auto(AtomicOutput::Auto)]
    #[case::always(AtomicOutput::Always)]
    #[case::never(AtomicOutput::Never)]
    fn test_append_accumulates_across_multiple_opens_in_one_run(#[case] mode: AtomicOutput) {
        let dir = temp_dir("append-multi-open");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.ndjson");
        let state = OutputState::default();

        for line in ["one\n", "two\n", "three\n"] {
            let mut sink = OutputSink::open(
                &Some(target.clone()),
                mode,
                false,
                ClobberMode::Append,
                &state,
                Filter::Off,
            )
            .unwrap();
            sink.write_all(line.as_bytes()).unwrap();
            sink.finish().unwrap();
        }

        assert_eq!(fs::read_to_string(&target).unwrap(), "one\ntwo\nthree\n");
    }

    #[rstest]
    #[case::auto(AtomicOutput::Auto, true)]
    #[case::always(AtomicOutput::Always, false)]
    fn test_second_open_appends_directly_only_in_auto_mode(#[case] mode: AtomicOutput, #[case] direct: bool) {
        let dir = temp_dir("second-open-direct");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");
        let state = OutputState::default();

        let first = OutputSink::open(
            &Some(target.clone()),
            mode,
            false,
            ClobberMode::Overwrite,
            &state,
            Filter::Off,
        )
        .unwrap();
        assert!(matches!(first, OutputSink::Atomic { .. }));
        first.finish().unwrap();

        let second = OutputSink::open(
            &Some(target.clone()),
            mode,
            false,
            ClobberMode::Overwrite,
            &state,
            Filter::Off,
        )
        .unwrap();
        assert_eq!(matches!(second, OutputSink::Direct(_)), direct);
        second.finish().unwrap();
    }

    #[test]
    fn test_append_atomic_leaves_no_stray_temp_files() {
        let dir = temp_dir("append-atomic-cleanup");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.ndjson");
        fs::write(&target, "old\n").unwrap();

        let state = OutputState::default();
        let mut sink = OutputSink::open(
            &Some(target.clone()),
            AtomicOutput::Always,
            false,
            ClobberMode::Append,
            &state,
            Filter::Off,
        )
        .unwrap();
        sink.write_all(b"new\n").unwrap();
        sink.finish().unwrap();

        let entries: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1, "only the target file should remain");
    }

    #[test]
    fn test_refused_no_clobber_does_not_claim_the_output() {
        let dir = temp_dir("no-clobber-unclaimed");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");
        fs::write(&target, "original").unwrap();

        let state = OutputState::default();
        for _ in 0..2 {
            let result = OutputSink::open(
                &Some(target.clone()),
                AtomicOutput::Auto,
                false,
                ClobberMode::NoClobber,
                &state,
                Filter::Off,
            );
            assert!(result.is_err());
        }

        assert!(!state.claimed.load(Ordering::SeqCst));
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    }

    #[cfg(unix)]
    #[test]
    fn test_replace_file_keeps_owner_group_and_mode() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = temp_dir("replace-owner");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("doc.md");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(&target).unwrap();

        OutputSink::replace_file(&target, b"new", None, &|_| Ok(())).unwrap();

        let after = fs::metadata(&target).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert_eq!((after.uid(), after.gid()), (before.uid(), before.gid()));
        assert_eq!(after.permissions().mode() & 0o7777, 0o640);
    }

    #[cfg(unix)]
    #[test]
    fn test_atomic_append_fails_when_existing_target_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("append-unreadable");
        defer! { let _ = fs::remove_dir_all(&dir); }
        let target = dir.join("out.md");
        fs::write(&target, "first\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o200)).unwrap();
        if fs::read(&target).is_ok() {
            return; // running as root, permissions are not enforced
        }

        let state = OutputState {
            claimed: AtomicBool::new(true),
            ..Default::default()
        };
        let result = OutputSink::open(
            &Some(target.clone()),
            AtomicOutput::Always,
            false,
            ClobberMode::Overwrite,
            &state,
            Filter::Off,
        );

        assert!(result.is_err());
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "first\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "temp file should be removed");
    }

    #[test]
    fn test_atomic_sink_removes_temp_file_when_not_finished() {
        let dir = temp_dir("unfinished");
        let target = Some(dir.join("out.txt"));
        let state = OutputState::default();
        let sink = OutputSink::open(
            &target,
            AtomicOutput::Always,
            false,
            ClobberMode::Overwrite,
            &state,
            Filter::Off,
        )
        .unwrap();
        drop(sink);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }
}
