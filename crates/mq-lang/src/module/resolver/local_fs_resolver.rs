use crate::io::{Io, NativeIo};
use crate::{ModuleError, ModuleResolver, Shared};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

const VENDOR_PATH: &str = "$ORIGIN/vendor";
const USER_PATHS: [&str; 2] = ["$HOME/.mq", "$HOME/.config/mq"];

/// `$ORIGIN` is the current directory.
pub(crate) const DEFAULT_PATHS: [&str; 6] = [
    VENDOR_PATH,
    USER_PATHS[0],
    USER_PATHS[1],
    "$ORIGIN/../lib/mq",
    "$ORIGIN/../lib",
    "$ORIGIN",
];

/// Resolves mq modules from the local filesystem, searching a configurable list of directories.
#[derive(Debug, Clone)]
pub struct LocalFsModuleResolver {
    pub(crate) paths: Option<Vec<PathBuf>>,
    io: Shared<dyn Io>,
}

impl Default for LocalFsModuleResolver {
    fn default() -> Self {
        Self {
            paths: None,
            io: Shared::new(NativeIo::default()),
        }
    }
}

impl ModuleResolver for LocalFsModuleResolver {
    fn resolve(&self, module_name: &str) -> Result<String, ModuleError> {
        match self.search(module_name)? {
            (_, Some(content)) => Ok(content),
            (path, None) => self.read(&path),
        }
    }

    fn get_path(&self, module_name: &str) -> Result<String, ModuleError> {
        let (file_path, _) = self.search(module_name)?;
        Ok(file_path.to_str().unwrap_or_default().to_string())
    }

    fn search_paths(&self) -> Vec<PathBuf> {
        self.paths
            .clone()
            .unwrap_or_else(|| DEFAULT_PATHS.iter().map(PathBuf::from).collect())
    }

    fn set_search_paths(&mut self, paths: Vec<PathBuf>) {
        self.paths = if paths.is_empty() { None } else { Some(paths) };
    }
}

impl LocalFsModuleResolver {
    /// Creates a new resolver backed by [`NativeIo`]. `None` falls back to the default search paths.
    pub fn new(paths: Option<Vec<PathBuf>>) -> Self {
        Self {
            paths,
            ..Self::default()
        }
    }

    /// Creates a new resolver backed by the given [`Io`]. `None` falls back to the default
    /// search paths.
    pub(crate) fn with_io(io: Shared<dyn Io>, paths: Option<Vec<PathBuf>>) -> Self {
        Self { paths, io }
    }

    fn module_file_name(name: &str) -> String {
        format!("{}.mq", name)
    }

    /// The search directories with `$HOME` and `$ORIGIN` expanded.
    fn directories(&self) -> Result<Vec<PathBuf>, ModuleError> {
        match &self.paths {
            Some(paths) => self.expand(paths.iter().map(|p| p.to_str().unwrap_or_default())),
            None => self.expand(DEFAULT_PATHS),
        }
    }

    fn expand<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Result<Vec<PathBuf>, ModuleError> {
        let home = self
            .io
            .home_dir()
            .map(|p| p.to_str().unwrap_or("").to_string())
            .ok_or(ModuleError::IOError(Cow::Borrowed(
                "Could not determine home directory",
            )))?;
        let origin = self.io.current_dir();

        Ok(paths
            .into_iter()
            .map(|path| {
                let path = origin
                    .clone()
                    .map(|p| {
                        path.replace("$ORIGIN", p.to_str().unwrap_or(""))
                            .replace("$HOME", home.as_str())
                    })
                    .unwrap_or_else(|| home.clone());

                PathBuf::from(path)
            })
            .collect())
    }

    /// Looks for `<dir>/<name>.mq`, then `<dir>/<name>/<name>.mq`, in each directory.
    fn find(&self, name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
        let file = Self::module_file_name(name);
        dirs.iter()
            .flat_map(|dir| [dir.join(&file), dir.join(name).join(&file)])
            .find(|p| self.io.exists(p).unwrap_or(false))
    }

    fn read(&self, path: &Path) -> Result<String, ModuleError> {
        self.io
            .read_to_string(path)
            .map_err(|e| ModuleError::IOError(Cow::Owned(e.to_string())))
    }

    /// The module's path, with its contents if they were already read to check for shadowing.
    fn search(&self, name: &str) -> Result<(PathBuf, Option<String>), ModuleError> {
        let found = self
            .find(name, &self.directories()?)
            .ok_or_else(|| ModuleError::NotFound(Cow::Owned(Self::module_file_name(name))))?;

        // Explicit search paths state their own precedence.
        if self.paths.is_none() {
            let vendor = self.expand([VENDOR_PATH])?;
            if vendor.iter().any(|dir| found.starts_with(dir)) {
                let content = self.check_shadowing(name, &found, &self.expand(USER_PATHS)?)?;
                return Ok((found, content));
            }
        }

        Ok((found, None))
    }

    /// Fails if `user_dirs` have a module of the same name as `vendored` with different contents,
    /// so that the current directory cannot silently replace a user's module.
    /// Returns the compared contents of `vendored`, which the caller must use instead of rereading.
    fn check_shadowing(
        &self,
        name: &str,
        vendored: &Path,
        user_dirs: &[PathBuf],
    ) -> Result<Option<String>, ModuleError> {
        let Some(user) = self.find(name, user_dirs) else {
            return Ok(None);
        };

        let content = self.read(vendored)?;
        if content == self.read(&user)? {
            return Ok(Some(content));
        }

        Err(ModuleError::Ambiguous {
            name: Cow::Owned(name.to_string()),
            vendored: Cow::Owned(vendored.display().to_string()),
            user: Cow::Owned(user.display().to_string()),
        })
    }

    /// Names of the `.mq` modules found in the search directories.
    pub(crate) fn module_names(&self) -> Vec<String> {
        self.directories()
            .unwrap_or_default()
            .iter()
            .filter_map(|dir| self.io.read_dir(dir).ok())
            .flatten()
            .filter_map(|(path, is_dir)| {
                if is_dir {
                    let name = path.file_name()?.to_str()?.to_string();
                    self.io
                        .exists(&path.join(Self::module_file_name(&name)))
                        .unwrap_or(false)
                        .then_some(name)
                } else {
                    (path.extension()? == "mq").then(|| path.file_stem()?.to_str().map(str::to_string))?
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use tempfile::TempDir;

    use super::*;

    fn write_module(dir: &TempDir, name: &str, content: &str) -> PathBuf {
        let path = dir.path().join(format!("{}.mq", name));
        std::fs::write(&path, content).unwrap();
        path
    }

    #[rstest]
    #[case("def foo(): 1;")]
    #[case("let x = 42;")]
    fn test_resolve_existing_module(#[case] content: &str) {
        let dir = TempDir::new().unwrap();
        write_module(&dir, "mymod", content);

        let resolver = LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
        let result = resolver.resolve("mymod");
        assert_eq!(result.unwrap(), content);
    }

    #[rstest]
    #[case("missing")]
    #[case("nonexistent_module")]
    fn test_resolve_missing_module_returns_not_found(#[case] name: &str) {
        let dir = TempDir::new().unwrap();
        let resolver = LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
        assert!(matches!(resolver.resolve(name), Err(ModuleError::NotFound(_))));
    }

    #[rstest]
    #[case("mymod", "def foo(): 1;")]
    fn test_get_path_existing_module(#[case] name: &str, #[case] content: &str) {
        let dir = TempDir::new().unwrap();
        let path = write_module(&dir, name, content);

        let resolver = LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
        let result = resolver.get_path(name).unwrap();
        assert_eq!(std::path::PathBuf::from(&result), path);
    }

    #[rstest]
    #[case("ghost")]
    fn test_get_path_missing_returns_not_found(#[case] name: &str) {
        let dir = TempDir::new().unwrap();
        let resolver = LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
        assert!(matches!(resolver.get_path(name), Err(ModuleError::NotFound(_))));
    }

    #[test]
    fn test_resolve_module_in_same_named_subdirectory() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/pkg.mq"), "def foo(): 1;").unwrap();

        let resolver = LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
        assert_eq!(resolver.resolve("pkg").unwrap(), "def foo(): 1;");
        assert_eq!(resolver.module_names(), vec!["pkg".to_string()]);
    }

    #[test]
    fn test_flat_file_wins_over_subdirectory() {
        let dir = TempDir::new().unwrap();
        write_module(&dir, "pkg", "flat");
        std::fs::create_dir(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/pkg.mq"), "nested").unwrap();

        let resolver = LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
        assert_eq!(resolver.resolve("pkg").unwrap(), "flat");
    }

    #[test]
    fn test_search_paths_custom() {
        let paths = vec![PathBuf::from("/custom/path")];
        let resolver = LocalFsModuleResolver::new(Some(paths.clone()));
        assert_eq!(resolver.search_paths(), paths);
    }

    #[test]
    fn test_search_paths_default_when_none() {
        let resolver = LocalFsModuleResolver::new(None);
        let paths = resolver.search_paths();
        assert_eq!(paths.len(), DEFAULT_PATHS.len());
    }

    #[test]
    fn test_module_names_lists_mq_files_only() {
        let dir = TempDir::new().unwrap();
        write_module(&dir, "alpha", "");
        std::fs::write(dir.path().join("notes.txt"), "").unwrap();

        let resolver = LocalFsModuleResolver::new(Some(vec![dir.path().to_path_buf()]));
        assert_eq!(resolver.module_names(), vec!["alpha".to_string()]);
    }

    #[rstest]
    #[case::same_contents(Some("def a(): 1;"), false)]
    #[case::different_contents(Some("def a(): 2;"), true)]
    #[case::no_user_module(None, false)]
    fn test_check_shadowing(#[case] user_content: Option<&str>, #[case] ambiguous: bool) {
        let vendor = TempDir::new().unwrap();
        let user = TempDir::new().unwrap();
        let vendored = write_module(&vendor, "a", "def a(): 1;");
        if let Some(content) = user_content {
            write_module(&user, "a", content);
        }

        let result = LocalFsModuleResolver::default().check_shadowing("a", &vendored, &[user.path().to_path_buf()]);
        match result {
            Ok(content) => {
                assert!(!ambiguous);
                assert_eq!(content, user_content.map(|_| "def a(): 1;".to_string()));
            }
            Err(e) => assert!(ambiguous && matches!(e, ModuleError::Ambiguous { .. })),
        }
    }

    #[rstest]
    #[case::lib_mq("/proj/app/../lib/mq/a.mq")]
    #[case::lib("/proj/app/../lib/a.mq")]
    fn test_default_paths_include_shared_libraries(#[case] library: &str) {
        let io = crate::io::MemIo::default()
            .with_home("/home/u")
            .with_cwd("/proj/app")
            .with_file(library, "shared")
            .with_file("/proj/app/a.mq", "local");

        let resolver = LocalFsModuleResolver::with_io(Shared::new(io), None);
        assert_eq!(resolver.resolve("a").unwrap(), "shared");
    }

    #[test]
    fn test_set_search_paths_empty_resets_to_default() {
        let mut resolver = LocalFsModuleResolver::new(Some(vec![PathBuf::from("/x")]));
        resolver.set_search_paths(vec![]);
        assert!(resolver.paths.is_none());
    }

    #[test]
    fn test_set_search_paths_non_empty() {
        let mut resolver = LocalFsModuleResolver::new(None);
        let paths = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        resolver.set_search_paths(paths.clone());
        assert_eq!(resolver.paths, Some(paths));
    }

    #[rstest]
    #[case("first", "second")]
    fn test_first_matching_path_wins(#[case] name: &str, #[case] other: &str) {
        let dir1 = TempDir::new().unwrap();
        let dir2 = TempDir::new().unwrap();
        write_module(&dir1, name, "content from dir1");
        write_module(&dir2, name, "content from dir2");
        write_module(&dir2, other, "content from dir2 only");

        let resolver = LocalFsModuleResolver::new(Some(vec![dir1.path().to_path_buf(), dir2.path().to_path_buf()]));
        assert_eq!(resolver.resolve(name).unwrap(), "content from dir1");
        assert_eq!(resolver.resolve(other).unwrap(), "content from dir2 only");
    }

    #[test]
    fn test_with_io_denies_reads_when_sandboxed() {
        use crate::io::SandboxedIo;

        let dir = TempDir::new().unwrap();
        write_module(&dir, "mymod", "def foo(): 1;");

        let resolver = LocalFsModuleResolver::with_io(
            Shared::new(SandboxedIo::new(NativeIo::default())),
            Some(vec![dir.path().to_path_buf()]),
        );
        assert!(matches!(resolver.resolve("mymod"), Err(ModuleError::NotFound(_))));
    }

    /// Search dir `<root>/allowed` (the only read grant) next to `<root>/outside/secret.mq`.
    fn sandboxed_resolver_with_secret() -> (TempDir, PathBuf, LocalFsModuleResolver) {
        use crate::io::SandboxedIo;

        let root = TempDir::new().unwrap();
        let allowed = root.path().join("allowed");
        let outside = root.path().join("outside");
        std::fs::create_dir(&allowed).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(allowed.join("ok.mq"), "def ok(): 1;").unwrap();
        std::fs::write(outside.join("secret.mq"), "def secret(): 1;").unwrap();

        let resolver = LocalFsModuleResolver::with_io(
            Shared::new(SandboxedIo::new(NativeIo::default()).allow_read(vec![allowed.clone()])),
            Some(vec![allowed.clone()]),
        );
        (root, allowed, resolver)
    }

    #[test]
    fn test_sandboxed_resolves_module_inside_grant() {
        let (_root, _allowed, resolver) = sandboxed_resolver_with_secret();
        assert_eq!(resolver.resolve("ok").unwrap(), "def ok(): 1;");
    }

    #[rstest]
    #[case("../outside/secret")]
    #[case("sub/../../outside/secret")]
    #[case("./../outside/secret")]
    fn test_sandboxed_rejects_parent_dir_module_name(#[case] name: &str) {
        let (_root, _allowed, resolver) = sandboxed_resolver_with_secret();
        assert!(matches!(resolver.resolve(name), Err(ModuleError::NotFound(_))));
        assert!(matches!(resolver.get_path(name), Err(ModuleError::NotFound(_))));
    }

    #[test]
    fn test_sandboxed_rejects_absolute_module_name() {
        let (root, _allowed, resolver) = sandboxed_resolver_with_secret();
        let absolute = root.path().join("outside").join("secret");
        let name = absolute.to_str().unwrap();
        assert!(matches!(resolver.resolve(name), Err(ModuleError::NotFound(_))));
        assert!(matches!(resolver.get_path(name), Err(ModuleError::NotFound(_))));
    }

    #[cfg(unix)]
    #[test]
    fn test_sandboxed_rejects_symlinked_module_file() {
        let (root, allowed, resolver) = sandboxed_resolver_with_secret();
        std::os::unix::fs::symlink(root.path().join("outside/secret.mq"), allowed.join("linked.mq")).unwrap();
        assert!(matches!(resolver.resolve("linked"), Err(ModuleError::NotFound(_))));
    }

    #[cfg(unix)]
    #[test]
    fn test_sandboxed_rejects_symlinked_module_dir() {
        let (root, allowed, resolver) = sandboxed_resolver_with_secret();
        std::os::unix::fs::symlink(root.path().join("outside"), allowed.join("linkdir")).unwrap();
        assert!(matches!(
            resolver.resolve("linkdir/secret"),
            Err(ModuleError::NotFound(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn test_sandboxed_module_names_skips_symlink_escape() {
        let (root, allowed, resolver) = sandboxed_resolver_with_secret();
        std::os::unix::fs::symlink(root.path().join("outside"), allowed.join("escape")).unwrap();
        assert_eq!(resolver.module_names(), vec!["ok".to_string()]);
    }

    #[test]
    fn test_with_io_allows_reads_when_granted() {
        use crate::io::SandboxedIo;

        let dir = TempDir::new().unwrap();
        write_module(&dir, "mymod", "def foo(): 1;");

        let resolver = LocalFsModuleResolver::with_io(
            Shared::new(SandboxedIo::new(NativeIo::default()).allow_read(true)),
            Some(vec![dir.path().to_path_buf()]),
        );
        assert_eq!(resolver.resolve("mymod").unwrap(), "def foo(): 1;");
    }
}
