//! Uninstall-only cleanup. Run by the NSIS uninstaller as
//! `volt.exe --volt-cleanup <install folder>` before it deletes the app.
//!
//! The app itself is never started in this mode: the normal GUI entry
//! point is skipped, and this module handles only the machine-global
//! state that NSIS cannot safely own — managed user-PATH entries and
//! `.test` hosts lines. On-disk Volt data (`runtimes/`, `data/`,
//! `config/` inside the install folder) is removed by the uninstaller
//! script with `RMDir /r`, which is safe here because the install folder
//! only ever contains files Volt writes.
//!
//! Everything is checked before anything changes: the install folder
//! itself must be a plain absolute (non-traversing) directory, and none
//! of the subtrees the uninstaller is about to delete may be or contain
//! a link or junction. Otherwise the run aborts with a non-zero exit
//! code instead of deleting the wrong thing. The uninstaller then
//! continues without the external cleanup rather than stalling.

use std::path::Path;

#[cfg(windows)]
mod desktop_impl {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Path, PathBuf};

    const REPARSE_POINT: u32 = 0x400;

    /// Returns `true` if `path` exists (a dangling link counts as existing).
    fn exists(path: &PathBuf) -> bool {
        std::fs::symlink_metadata(path).is_ok()
    }

    /// Windows accepts `X:\foo\bar` as a path, but for an uninstall
    /// argument we only want an absolute local path with no traversal or
    /// odd separators that could confuse the ownership checks.
    fn is_absolute_normalized(path: &Path) -> bool {
        let mut components = path.components();
        match components.next() {
            // An absolute drive path; contents are checked below.
            Some(Component::Prefix(prefix)) => {
                if !matches!(prefix.kind(), std::path::Prefix::Disk(_)) {
                    return false;
                }
            }
            _ => return false,
        }
        match components.next() {
            Some(Component::RootDir) => {}
            _ => return false,
        }
        components.all(|component| matches!(component, Component::Normal(_)))
    }

    fn is_link(path: &Path) -> bool {
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.file_attributes() & REPARSE_POINT != 0)
    }

    /// Refuse to recurse into or through a link: the install folder is
    /// trusted (Volt owns it), but a link planted inside it could
    /// otherwise redirect a recursive delete outside the folder.
    fn has_link_inside(dir: &Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if is_link(&path) {
                return true;
            }
            if path.is_dir() && has_link_inside(&path) {
                return true;
            }
        }
        false
    }

    /// Preflight: the install folder must be a plain directory, and none
    /// of the subtrees the uninstaller is about to delete may contain a
    /// link or junction (such a link is never traversed by `RMDir`,
    /// but explicitly refusing keeps any future change safe too).
    fn check_install_folder(install_dir: &Path) -> bool {
        if !is_absolute_normalized(install_dir)
            || is_link(install_dir)
            || !install_dir
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_dir())
        {
            return false;
        }
        ["runtimes", "data", "config"]
            .into_iter()
            .map(|name| install_dir.join(name))
            .filter(exists)
            .all(|dir| !is_link(&dir) && !has_link_inside(&dir))
    }

    pub fn run(install_dir: &Path) -> Result<(), String> {
        if !check_install_folder(install_dir) {
            return Err(format!(
                "{} is not a plain Volt install folder. Nothing was removed.",
                install_dir.display()
            ));
        }
        crate::user_path::remove_all(&install_dir.join("runtimes"))
            .map_err(|error| format!("Could not remove Volt's PATH entries: {error}"))?;
        crate::hosts::remove_all()?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn install_fixture() -> tempfile::TempDir {
            let dir = tempfile::tempdir().unwrap();
            for name in [
                "runtimes/php",
                "data/mysql-versions/8.4.13",
                "config/webview",
            ] {
                std::fs::create_dir_all(dir.path().join(name)).unwrap();
            }
            std::fs::write(dir.path().join("runtimes/php/php.exe"), "test").unwrap();
            // Temp folders live on the system drive and are absolute paths;
            // assert that so a `C:`-specific failure is obvious in the log.
            assert!(is_absolute_normalized(dir.path()), "{:?}", dir.path());
            dir
        }

        #[test]
        fn accepts_plain_install_folder() {
            let dir = install_fixture();
            assert!(check_install_folder(dir.path()), "{:?}", dir.path());
        }

        #[test]
        fn rejects_links_and_relative_paths() {
            let dir = install_fixture();
            // A junction inside a managed subtree must be refused.
            std::fs::create_dir(dir.path().join("runtimes/link-target")).unwrap();
            let link = dir.path().join("runtimes/link");
            // Symlink creation needs Developer Mode or elevation; when it
            // isn't available the junction is not refused because it is
            // not there, so gate on creation succeeding.
            if std::os::windows::fs::symlink_dir(dir.path().join("runtimes/link-target"), &link)
                .is_ok()
            {
                assert!(!check_install_folder(dir.path()));
            }
            assert!(!check_install_folder(Path::new("relative\\installation")));
            assert!(!check_install_folder(Path::new(r"C:\..\Volt")));
        }
    }
}

/// Handle `--volt-cleanup <folder>` before Tauri starts the app.
/// Returns `true` when cleanup ran, or when the flag was present but its
/// argument was missing or invalid — a usage error that must not fall
/// through to the GUI. Never returns when the flag is present: the
/// cleanup process always exits. On Windows only; unused elsewhere.
pub fn handle(args: &[String]) -> bool {
    #[cfg(windows)]
    {
        if args.iter().any(|arg| arg == "--volt-cleanup") {
            let install_dir = args
                .iter()
                .find_map(|arg| arg.strip_prefix("--volt-cleanup="))
                .map(Path::new)
                .or_else(|| {
                    // Accept the plain two-argument form the uninstaller uses.
                    args.windows(2)
                        .find(|pair| pair[0] == "--volt-cleanup")
                        .map(|pair| Path::new(&pair[1]))
                });
            let result = install_dir
                .map(desktop_impl::run)
                .unwrap_or_else(|| Err("Usage: volt --volt-cleanup <install folder>".into()));
            match result {
                Ok(()) => std::process::exit(0),
                Err(error) => {
                    eprintln!("Volt cleanup failed: {error}");
                    std::process::exit(1);
                }
            }
        }
    }
    false
}
