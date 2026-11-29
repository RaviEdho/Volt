use crate::runtime::{self, COMPOSER_DIR, LAUNCHER_DIR, RUNTIMES, Runtime, Selection};
use sha2::{Digest, Sha256};
use std::{fmt::Write, io, path::Path};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use winreg::{RegKey, RegValue, enums::*, types::FromRegValue};

const SETTINGS: &str = r"Software\Volt\Installations";
const ENABLED: &str = "ManagePath";
const OWNED: &str = "PathEntries";

fn settings_key(root: &Path) -> String {
    // Separate the dev workspace and different installer destinations. Do not reuse
    // the old AppData-based PATH preference or modify PATH entries it previously added.
    let normalized = root.to_string_lossy().replace('/', "\\").to_lowercase();
    let hash = Sha256::digest(normalized.as_bytes());
    let mut key = format!(r"{SETTINGS}\");
    for byte in hash {
        let _ = write!(&mut key, "{byte:02x}");
    }
    key
}

pub fn enabled(root: &Path) -> io::Result<bool> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    match user.open_subkey(settings_key(root)) {
        Ok(settings) => Ok(read::<u32>(&settings, ENABLED)?.unwrap_or(0) != 0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn sync(
    root: &Path,
    choice: Option<bool>,
    selection: &Selection,
    composer: Option<&Path>,
) -> io::Result<bool> {
    let composer_global_bin = crate::runtime::composer_global_bin_dir(root, selection);
    sync_with_extra(
        root,
        choice,
        selection,
        composer,
        composer_global_bin.as_deref(),
    )
}

fn sync_with_extra(
    root: &Path,
    choice: Option<bool>,
    selection: &Selection,
    composer: Option<&Path>,
    composer_global: Option<&Path>,
) -> io::Result<bool> {
    let was_enabled = enabled(root)?;
    let enabled = choice.unwrap_or(was_enabled);
    if choice.is_none() && !enabled {
        return Ok(false);
    }
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let (settings, _) = user.create_subkey(settings_key(root))?;
    let (environment, _) = user.create_subkey("Environment")?;
    if sync_keys(
        root,
        choice,
        enabled,
        selection,
        composer,
        composer_global,
        &settings,
        &environment,
    )? {
        notify();
    }
    Ok(enabled)
}

fn sync_keys(
    root: &Path,
    choice: Option<bool>,
    enabled: bool,
    selection: &Selection,
    composer: Option<&Path>,
    composer_global: Option<&Path>,
    settings: &RegKey,
    environment: &RegKey,
) -> io::Result<bool> {
    let previous_raw = raw_path(environment)?;
    let kind = previous_raw
        .as_ref()
        .map_or(REG_EXPAND_SZ, |value| value.vtype.clone());
    if !matches!(kind, REG_SZ | REG_EXPAND_SZ) {
        return Err(io::Error::other(
            "The Windows user PATH is not a registry string.",
        ));
    }
    let previous = previous_raw
        .as_ref()
        .map(String::from_reg_value)
        .transpose()?
        .unwrap_or_default();
    // Only manage fixed paths under this Volt installation, never external import sources,
    // plus Composer's global bin dir (resolved externally, still owned by Volt once added).
    let mut desired: Vec<String> = Vec::new();
    if enabled {
        let runtime_dirs = RUNTIMES
            .into_iter()
            .filter(|id| *id != Runtime::Composer)
            .filter_map(|id| {
                runtime::active_folder(root, id, selection).map(|folder| id.binaries_dir(&folder))
            });
        let mut all: Vec<String> = runtime_dirs
            .chain(composer.map(Path::to_path_buf))
            .chain(composer_global.map(Path::to_path_buf))
            .filter_map(|p| {
                p.to_str()
                    .filter(|s| !s.contains([';', '"', '%']))
                    .map(ToOwned::to_owned)
            })
            .collect();
        // Dedupe case-insensitively while preserving order.
        let mut seen = std::collections::HashSet::new();
        all.retain(|p| seen.insert(p.to_lowercase()));
        desired = all;
    }
    let mut previous_owned = read::<Vec<String>>(settings, OWNED)?.unwrap_or_default();
    previous_owned.retain(|entry| !entry.is_empty());
    let authorized = previous_owned
        .iter()
        .filter(|entry| {
            managed_path(root, Path::new(entry))
                || composer_global.is_some_and(|g| same_path(entry, &g.to_string_lossy()))
        })
        .cloned()
        .collect::<Vec<_>>();
    let (next, owned) = plan(&previous, &authorized, &desired);
    if next.encode_utf16().count() >= 32767 {
        return Err(io::Error::other(
            "The updated user PATH exceeds Windows’ size limit.",
        ));
    }
    if next != previous {
        if raw_path(environment)? != previous_raw {
            return Err(io::Error::other(
                "User PATH changed during sync. Click Rescan and try again.",
            ));
        }
        let bytes = next
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        environment.set_raw_value("Path", &RegValue { bytes, vtype: kind })?;
    }
    let settings_result: io::Result<()> = (|| {
        if owned != previous_owned {
            settings.set_value(OWNED, &owned)?;
        }
        if choice.is_some() {
            settings.set_value(ENABLED, &u32::from(enabled))?;
        }
        Ok(())
    })();
    if settings_result.is_err() {
        if next != previous {
            if let Some(previous) = previous_raw {
                let _ = environment.set_raw_value("Path", &previous);
            } else {
                let _ = environment.delete_value("Path");
            }
        }
        let _ = settings.set_value(OWNED, &previous_owned);
    }
    settings_result?;
    Ok(next != previous)
}

/// Uninstaller entry point: remove every PATH entry this installation ever
/// owned and delete its `Software\Volt\Installations\<hash>` settings key.
///
/// Unlike [`sync`] this ignores the enabled flag, so opting out while
/// running does not strand entries on uninstall. Foreign PATH entries,
/// other `Software\Volt` keys, and the `Environment` key itself are kept.
/// Returns whether the user PATH actually changed.
pub fn remove_all(root: &Path) -> io::Result<bool> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let settings = match user.open_subkey(settings_key(root)) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let (environment, _) = user.create_subkey("Environment")?;
    // Resolve the current global bin so stale entries for a *previous*
    // COMPOSER_HOME are still honored: any previously-owned entry that
    // equals the current global bin is also authorized via sync_keys.
    let current_global = crate::runtime::composer_global_bin_dir(root, &Selection::default());
    // Desired-empty sync; `sync_keys` only ever removes entries that pass
    // the `managed_path` ownership check, so tampered settings values
    // cannot knock arbitrary entries out of the user's PATH.
    let changed = sync_keys(
        root,
        None,
        false,
        &Selection::default(),
        None,
        current_global.as_deref(),
        &settings,
        &environment,
    )?;
    user.delete_subkey_all(settings_key(root))?;
    Ok(changed)
}

// NOTE: managed_path() only covers install-local runtimes. The Composer
// global bin path is authorized additionally by exact comparison to the
// currently resolved global bin dir in sync_keys() (see `authorized`).
// A folder name is managed as long as it is a safe single component (the
// same check `installed_folder()` applies), not only when it parses as a
// supported version — imported installs keep arbitrary folder names
// (e.g. `php\php-8.4`) and their PATH entries must still be removable
// when the active version is switched or PATH management is disabled.
fn managed_path(root: &Path, path: &Path) -> bool {
    RUNTIMES.into_iter().any(|id| {
        let base = root.join(id.name());
        let folder = match id {
            Runtime::Composer => return path == base.join(LAUNCHER_DIR),
            Runtime::Php if path.file_name().is_some_and(|name| name == COMPOSER_DIR) => {
                let Some(parent) = path.parent() else {
                    return false;
                };
                parent
            }
            Runtime::Php => path,
            _ if path.file_name().is_some_and(|name| name == "bin") => match path.parent() {
                Some(folder) => folder,
                None => return false,
            },
            _ => return false,
        };
        folder == base
            || (folder.parent() == Some(base.as_path())
                && folder
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(runtime::is_safe_folder_name))
    })
}

fn raw_path(key: &RegKey) -> io::Result<Option<RegValue<'static>>> {
    match key.get_raw_value("Path") {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read<T: winreg::types::FromRegValue>(key: &RegKey, value: &str) -> io::Result<Option<T>> {
    match key.get_value(value) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn same_path(a: &str, b: &str) -> bool {
    let normalize = |part: &str| {
        part.trim()
            .trim_matches('"')
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    };
    normalize(a) == normalize(b)
}

fn plan(previous: &str, previously_owned: &[String], desired: &[String]) -> (String, Vec<String>) {
    let mut paths: Vec<_> = if previous.is_empty() {
        Vec::new()
    } else {
        previous.split(';').collect()
    };
    let mut owned = Vec::new();
    for entry in previously_owned {
        if let Some(index) = paths.iter().rposition(|item| *item == entry) {
            if desired.contains(entry) {
                owned.push(entry.clone());
            } else {
                paths.remove(index);
            }
        }
    }
    for entry in desired {
        if !paths.iter().any(|item| same_path(item, entry)) {
            paths.push(entry);
            owned.push(entry.clone());
        }
    }
    (paths.join(";"), owned)
}

fn notify() {
    let message = "Environment\0".encode_utf16().collect::<Vec<_>>();
    // Tell Explorer to refresh the environment used for new child processes.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            message.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1000,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_scoped_to_the_installation() {
        assert_eq!(
            settings_key(Path::new(r"C:\Volt\runtimes")),
            settings_key(Path::new("c:/volt/runtimes"))
        );
        assert_ne!(
            settings_key(Path::new(r"C:\Volt\runtimes")),
            settings_key(Path::new(r"D:\Volt\runtimes"))
        );
    }

    #[test]
    fn composer_path_is_managed_only_for_the_launcher_and_legacy_bundles() {
        let root = Path::new(r"C:\Volt\runtimes");
        for folder in [
            r"composer\bin",
            r"php\volt-composer",
            r"php\8.4.28\volt-composer",
            // Imported installs keep arbitrary folder names; their
            // bundle dir is still managed.
            r"php\php-8.4\volt-composer",
        ] {
            assert!(managed_path(root, &root.join(folder)), "{folder}");
        }
        for folder in [
            r"composer\2.11.3",
            r"composer\2.11.3\bin",
            r"mysql\8.4.13\volt-composer",
            r"php\volt-composer\nested",
            r"php\..\volt-composer",
        ] {
            assert!(!managed_path(root, &root.join(folder)), "{folder}");
        }
    }

    #[test]
    fn managed_paths_follow_folder_ids_not_version_names() {
        let root = Path::new(r"C:\Volt\runtimes");
        // Version-named installs (canonical) and imported installs with
        // arbitrary folder names must both be removable on switch/disable.
        for folder in [
            r"php",
            r"php\8.4.28",
            r"php\php-8.4",
            // Apache/MySQL expose `bin/`; the legacy install is
            // `runtimes/apache/bin` (the flat folder itself is `bin`'s parent).
            r"apache\bin",
            r"apache\2.4.63\bin",
            r"apache\Apache24\bin",
            r"mysql\bin",
            r"mysql\8.4.13\bin",
            r"mysql\mysql-8.4.13\bin",
        ] {
            assert!(managed_path(root, &root.join(folder)), "{folder}");
        }
        // Unsafe names, nested/longer trees, and foreign roots are not
        // Volt-owned: an attacker-crafted `PathEntries` value must not
        // be able to delete an arbitrary PATH entry.
        for folder in [
            r"php\8.4.28\bin",
            r"php\..",
            r"php\a:b",
            r"php\a/b",
            r"php\a\b",
            r"php\a\b\bin",
            r"mysql\8.4.13",
            r"mysql\8.4.13\bin\nested",
            r"mysql\8.4.13\other",
            r"composer\bin\nested",
            r"composer\2.11.3\bin",
        ] {
            assert!(!managed_path(root, &root.join(folder)), "{folder}");
        }
        assert!(!managed_path(root, Path::new(r"C:\Other\php\8.4.28")));
        assert!(!managed_path(root, Path::new(r"C:\Volt\php\8.4.28")));
    }

    #[test]
    fn tracks_only_added_entries_and_preserves_existing_path() {
        let old = r#"C:\Git\bin;;%OTHER%;"c:/Volt/php/";"#;
        let desired = [r"C:\Volt\php".into(), r"C:\Volt\mysql\bin".into()];
        let (path, owned) = plan(old, &[], &desired);
        assert_eq!(owned, desired[1..]);
        assert_eq!(plan(&path, &owned, &desired), (path.clone(), owned.clone()));
        assert_eq!(plan(&path, &owned, &[]), (old.into(), Vec::new()));
    }

    #[test]
    fn writes_and_restores_a_registry_fixture_without_touching_real_path() {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let sandbox = tempfile::tempdir().unwrap();
        let name = format!(
            r"Software\Volt-Test-{}",
            sandbox.path().file_name().unwrap().to_string_lossy()
        );
        let (key, _) = user.create_subkey(&name).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (environment, _) = key.create_subkey("Environment").unwrap();
            let (settings, _) = key.create_subkey("Settings").unwrap();
            let previous = RegValue {
                vtype: REG_EXPAND_SZ,
                bytes: r"%USERPROFILE%\Tools;C:\Git"
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            };
            environment.set_raw_value("Path", &previous).unwrap();
            let root = sandbox.path();
            let runtime = crate::runtime::Runtime::Mysql;
            let folder = root.join("mysql").join("8.4.13");
            let dir = runtime.binaries_dir(&folder);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("mysql.exe"), "test").unwrap();
            std::fs::write(dir.join("mysqld.exe"), "test").unwrap();
            // Only the MySQL entry should be managed in this test.
            let mut selection = Selection::from([(runtime, "8.4.13".into())]);
            // Clear other runtime selections so only mysql is active.
            selection.remove(&crate::runtime::Runtime::Php);
            selection.remove(&crate::runtime::Runtime::Apache);
            selection.remove(&crate::runtime::Runtime::Composer);
            let legacy = root.join(r"php\8.4.28\volt-composer");
            assert!(
                sync_keys(
                    root,
                    Some(true),
                    true,
                    &selection,
                    Some(&legacy),
                    None,
                    &settings,
                    &environment
                )
                .unwrap()
            );
            assert_eq!(
                raw_path(&environment).unwrap().unwrap().vtype,
                REG_EXPAND_SZ
            );
            let owned: Vec<String> = read::<Vec<String>>(&settings, OWNED).unwrap().unwrap();
            // Only the MySQL entry and the composer legacy should be owned;
            // active_folder may pick up the sandbox's empty php/apache
            // folders as legacy entries during sync, so check containment.
            assert!(owned.contains(&dir.display().to_string()));
            assert!(owned.contains(&legacy.display().to_string()));
            let other = runtime.binaries_dir(&root.join("mysql").join("8.4.6"));
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(other.join("mysql.exe"), "test").unwrap();
            std::fs::write(other.join("mysqld.exe"), "test").unwrap();
            selection.insert(runtime, "8.4.6".into());
            let launcher = root.join(r"composer\bin");
            assert!(
                sync_keys(
                    root,
                    None,
                    true,
                    &selection,
                    Some(&launcher),
                    None,
                    &settings,
                    &environment
                )
                .unwrap()
            );
            assert!(
                !read::<String>(&environment, "Path")
                    .unwrap()
                    .unwrap()
                    .contains(&dir.display().to_string())
            );
            assert!(
                !read::<String>(&environment, "Path")
                    .unwrap()
                    .unwrap()
                    .contains(&legacy.display().to_string())
            );
            // The old active folder must be dropped from the owned set.
            let owned2: Vec<String> = read::<Vec<String>>(&settings, OWNED).unwrap().unwrap();
            assert!(!owned2.contains(&dir.display().to_string()));
            assert!(!owned2.contains(&legacy.display().to_string()));
            assert!(owned2.contains(&other.display().to_string()));
            assert!(owned2.contains(&launcher.display().to_string()));
            // Switching to a folder whose name is not a version must
            // still drop the previous PHP entry. `php\php-8.4` is an
            // imported folder id (detected version is separate).
            // PHP folders need a valid layout for `active_folder` to
            // resolve them (empty folders are not installs).
            let write_php = |folder: &Path| {
                std::fs::create_dir_all(folder.join("ext")).unwrap();
                for name in [
                    "php.exe",
                    "php8ts.dll",
                    "php8apache2_4.dll",
                    "ext/php_pdo_mysql.dll",
                ] {
                    std::fs::write(folder.join(name), "test").unwrap();
                }
            };
            let php_old = root.join(r"php\8.4.28");
            write_php(&php_old);
            let php_new = root.join(r"php\php-8.4");
            write_php(&php_new);
            selection.insert(crate::runtime::Runtime::Php, "8.4.28".into());
            assert!(
                sync_keys(
                    root,
                    Some(true),
                    true,
                    &selection,
                    Some(&launcher),
                    None,
                    &settings,
                    &environment
                )
                .unwrap()
            );
            let php_old_bin = php_old.display().to_string();
            let php_new_bin = php_new.display().to_string();
            assert!(
                read::<String>(&environment, "Path")
                    .unwrap()
                    .unwrap()
                    .contains(&php_old_bin)
            );
            selection.insert(crate::runtime::Runtime::Php, "php-8.4".into());
            assert!(
                sync_keys(
                    root,
                    None,
                    true,
                    &selection,
                    Some(&launcher),
                    None,
                    &settings,
                    &environment
                )
                .unwrap()
            );
            let path_after_switch: String = environment.get_value("Path").unwrap();
            assert!(
                !path_after_switch.contains(&php_old_bin),
                "old PHP folder must leave PATH on switch: {path_after_switch}"
            );
            assert!(
                path_after_switch.contains(&php_new_bin),
                "new PHP folder must enter PATH: {path_after_switch}"
            );
            let owned3: Vec<String> = read::<Vec<String>>(&settings, OWNED).unwrap().unwrap();
            assert!(!owned3.contains(&php_old_bin));
            assert!(owned3.contains(&php_new_bin));
            assert!(
                sync_keys(
                    root,
                    Some(false),
                    false,
                    &selection,
                    Some(&launcher),
                    None,
                    &settings,
                    &environment
                )
                .unwrap()
            );
            let final_path: String = environment.get_value("Path").unwrap();
            assert!(
                !final_path.contains(&php_new_bin),
                "custom-named PHP folder must leave PATH on disable: {final_path}"
            );
            assert_eq!(raw_path(&environment).unwrap(), Some(previous));
        }));
        drop(key);
        user.delete_subkey_all(&name).unwrap();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    #[test]
    fn composer_global_bin_round_trip_via_sync_keys() {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let sandbox = tempfile::tempdir().unwrap();
        let name = format!(
            r"Software\Volt-Test-{}",
            sandbox.path().file_name().unwrap().to_string_lossy()
        );
        let (key, _) = user.create_subkey(&name).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (environment, _) = key.create_subkey("Environment").unwrap();
            let (settings, _) = key.create_subkey("Settings").unwrap();
            environment.set_value("Path", &r"C:\Existing").unwrap();
            let root = sandbox.path();
            let selection = Selection::default();
            let fake_global = root.join(r"Composer\vendor\bin");
            std::fs::create_dir_all(&fake_global).unwrap();
            let launcher = root.join(r"composer\bin");
            std::fs::create_dir_all(&launcher).unwrap();
            // Enable + add both launcher and global bin.
            assert!(
                sync_keys(
                    root,
                    Some(true),
                    true,
                    &selection,
                    Some(&launcher),
                    Some(&fake_global),
                    &settings,
                    &environment
                )
                .unwrap()
            );
            let path: String = environment.get_value("Path").unwrap();
            assert!(path.contains(fake_global.to_string_lossy().as_ref()));
            assert!(path.contains(r"C:\Existing"));
            let owned: Vec<String> = read::<Vec<String>>(&settings, OWNED).unwrap().unwrap();
            assert!(
                owned
                    .iter()
                    .any(|e| same_path(e, &fake_global.to_string_lossy()))
            );
            // Pre-existing user entry that *equals* global bin must not be
            // stolen: if PATH already contains it without OWNED tracking,
            // plan() keeps it but we must not duplicate it.
            // Disable + remove: Volt-owned global bin is removed, foreign kept.
            assert!(
                sync_keys(
                    root,
                    Some(false),
                    false,
                    &selection,
                    None,
                    Some(&fake_global),
                    &settings,
                    &environment
                )
                .unwrap()
            );
            let path2: String = environment.get_value("Path").unwrap();
            assert!(!path2.contains(fake_global.to_string_lossy().as_ref()));
            assert!(path2.contains(r"C:\Existing"));
        }));
        drop(key);
        user.delete_subkey_all(&name).unwrap();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    #[test]
    fn remove_all_strips_owned_entries_even_when_disabled_and_refuses_tampered() {
        let root = Path::new(r"C:\Volt\runtimes");
        // Unit-level: `sync_keys` with an empty desired set must drop only
        // entries that `managed_path` authorizes, even though the install
        // is disabled (the uninstall case ignores the enabled flag).
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let sandbox = tempfile::tempdir().unwrap();
        let name = format!(
            r"Software\Volt-Test-{}",
            sandbox.path().file_name().unwrap().to_string_lossy()
        );
        let (key, _) = user.create_subkey(&name).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (environment, _) = key.create_subkey("Environment").unwrap();
            let (settings, _) = key.create_subkey("Settings").unwrap();
            let owned = r"C:\Volt\runtimes\mysql\8.4.13\bin";
            // Imported folder with a non-version name: previously stranded
            // in PATH on switch/disable because `managed_path` required
            // the folder name to parse as a supported version.
            let custom = r"C:\Volt\runtimes\mysql\mysql-8.4.13\bin";
            let tampered = r"C:\Windows\System32";
            let previous = RegValue {
                vtype: REG_EXPAND_SZ,
                bytes: format!(r"C:\Git;{owned};{custom};{tampered}")
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            };
            environment.set_raw_value("Path", &previous).unwrap();
            settings
                .set_value(
                    OWNED,
                    &vec![owned.to_string(), custom.to_string(), tampered.to_string()],
                )
                .unwrap();
            // Disabled at uninstall: desired is empty; only `owned` passes
            // the `managed_path` check, so `tampered` must survive.
            assert!(
                sync_keys(
                    root,
                    None,
                    false,
                    &Selection::default(),
                    None,
                    None,
                    &settings,
                    &environment
                )
                .unwrap()
            );
            let path: String = environment.get_value("Path").unwrap();
            assert!(!path.contains(owned));
            assert!(!path.contains(custom));
            assert!(path.contains(tampered));
            assert!(path.contains(r"C:\Git"));
            // An empty multi_sz is stored as a single empty string by winreg;
            // accept either spelling of "no owned entries left".
            assert!(
                read::<Vec<String>>(&settings, OWNED).unwrap().unwrap() == Vec::<String>::new()
                    || read::<Vec<String>>(&settings, OWNED).unwrap().unwrap()
                        == vec![String::new()]
            );
        }));
        drop(key);
        user.delete_subkey_all(&name).unwrap();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }
}
