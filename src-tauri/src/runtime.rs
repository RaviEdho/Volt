use crate::{local::CREATE_NO_WINDOW, php_config};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Component, Path, PathBuf},
    process::Command,
};

#[path = "runtime_catalog.rs"]
mod catalog;
#[path = "composer.rs"]
mod composer;
#[path = "download.rs"]
mod download;
use composer::PHAR;
pub use composer::{
    COMPOSER_DIR, LAUNCHER, LAUNCHER_DIR, global_bin_dir as composer_global_bin_dir,
    sync_launcher as sync_composer_launcher,
};
pub use download::Downloads;
use download::download;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Php,
    Apache,
    Mysql,
    Composer,
}

pub const RUNTIMES: [Runtime; 4] = [
    Runtime::Php,
    Runtime::Apache,
    Runtime::Mysql,
    Runtime::Composer,
];

pub const LEGACY: &str = "legacy";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Artifact {
    Runtime,
    Composer,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(
    tag = "phase",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum InstallProgress {
    Downloading {
        artifact: Artifact,
        id: u32,
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Verifying {
        artifact: Artifact,
    },
    Installing,
}

#[derive(Debug)]
pub enum InstallError {
    Cancelled,
    Failed(String),
}

impl From<String> for InstallError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<&str> for InstallError {
    fn from(error: &str) -> Self {
        Self::Failed(error.into())
    }
}

impl InstallError {
    fn context(self, message: impl FnOnce(String) -> String) -> Self {
        match self {
            Self::Cancelled => self,
            Self::Failed(error) => Self::Failed(message(error)),
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEntry {
    pub id: String,
    pub label: String,
    pub version: String,
    pub folder: PathBuf,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    id: Runtime,
    folder: PathBuf,
    downloads: Vec<DownloadOption>,
    entries: Vec<RuntimeEntry>,
    active_id: Option<String>,
    active_folder: Option<PathBuf>,
    php_cli_configured: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadOption {
    version: &'static str,
    size_bytes: u64,
}

impl Runtime {
    pub fn name(self) -> &'static str {
        match self {
            Self::Php => "php",
            Self::Apache => "apache",
            Self::Mysql => "mysql",
            Self::Composer => "composer",
        }
    }

    /// Resolve a folder name to a path. Accepts both the canonical version
    /// name and any arbitrary name provided the layout is valid.
    pub fn folder(self, root: &Path, id: &str) -> Option<PathBuf> {
        let base = root.join(self.name());
        if id == LEGACY {
            return (self != Self::Composer)
                .then_some(base)
                .filter(|folder| self.valid_layout(folder) && folder.is_dir());
        }
        if !is_safe_folder_name(id) {
            return None;
        }
        let candidate = base.join(id);
        (self.valid_layout(&candidate) && candidate.is_dir()).then_some(candidate)
    }

    pub fn installed_folder(self, root: &Path, id: &str) -> Option<PathBuf> {
        self.folder(root, id)
    }

    pub fn binaries_dir(self, folder: &Path) -> PathBuf {
        match self {
            Self::Php | Self::Composer => folder.to_path_buf(),
            _ => folder.join("bin"),
        }
    }

    pub fn supports(self, version: &str) -> bool {
        let Some((major, minor, _)) = version_parts(version) else {
            return false;
        };
        match self {
            Self::Php => major == 7 || major == 8,
            Self::Apache => (major, minor) == (2, 4),
            Self::Mysql => matches!((major, minor), (5, 7) | (8, 0) | (8, 4) | (10, _)),
            Self::Composer => major == 1 || major == 2,
        }
    }

    /// File name groups for a PHP distribution. PHP 8 ships `php8ts.dll` /
    /// `php8apache2_4.dll`; PHP 7 TS ships `php7ts.dll` /
    /// `php7apache2_4.dll`. Either pair satisfies the layout check, and
    /// `detect_version` derives the active pair from the reported major.
    fn required_files(self) -> &'static [&'static str] {
        match self {
            Self::Php => &[
                "php.exe",
                "php8ts.dll",
                "php8apache2_4.dll",
                "ext/php_pdo_mysql.dll",
            ],
            Self::Apache => &[
                "bin/httpd.exe",
                "conf/mime.types",
                "modules/mod_authz_core.so",
                "modules/mod_dir.so",
                "modules/mod_mime.so",
            ],
            Self::Mysql => &["bin/mysqld.exe", "bin/mysql.exe"],
            Self::Composer => &[PHAR],
        }
    }

    pub fn php_dlls_for_major(major: u16) -> [&'static str; 2] {
        if major == 7 {
            ["php7ts.dll", "php7apache2_4.dll"]
        } else {
            ["php8ts.dll", "php8apache2_4.dll"]
        }
    }

    /// The Apache module structure name exported by the SAPI DLL.
    /// PHP 7 exports `php7_module`; PHP 8 renamed it to `php_module`.
    /// See https://www.php.net/manual/en/install.windows.apache2.php
    pub fn php_module_name_for_major(major: u16) -> &'static str {
        if major == 7 {
            "php7_module"
        } else {
            "php_module"
        }
    }

    /// The TS runtime + Apache module for the PHP folder, based on which
    /// pair is actually present. Returns `None` for non-PHP or incomplete
    /// layouts. `detect_version`/`apache.rs` use the major from `php -v`
    /// to pick the correct pair for reporting and startup.
    pub fn php_dlls_in(&self, folder: &Path) -> Option<(&'static str, &'static str)> {
        if *self != Self::Php {
            return None;
        }
        let pairs = [Self::php_dlls_for_major(7), Self::php_dlls_for_major(8)];
        pairs.iter().find_map(|[ts, apache]| {
            (folder.join(ts).is_file() && folder.join(apache).is_file()).then_some((*ts, *apache))
        })
    }

    fn valid_layout(self, folder: &Path) -> bool {
        if is_link(folder) {
            return false;
        }
        // PHP 7 and PHP 8 ship differently-named DLLs; accept either
        // complete pair. `detect_version` confirms the matching binary.
        let php_ok = self != Self::Php || self.php_dlls_in(folder).is_some();
        let required: Vec<&str> = self
            .required_files()
            .iter()
            .copied()
            .filter(|name| {
                !matches!(
                    *name,
                    "php7ts.dll" | "php7apache2_4.dll" | "php8ts.dll" | "php8apache2_4.dll"
                )
            })
            .collect();
        php_ok
            && required.iter().all(|name| {
                let mut path = folder.join(name);
                if !path.is_file() {
                    return false;
                }
                while path != folder {
                    if is_link(&path) {
                        return false;
                    }
                    path.pop();
                }
                true
            })
    }

    pub fn detect_version(self, folder: &Path) -> Result<String, String> {
        if !self.valid_layout(folder) {
            return Err(format!(
                "The {} folder is missing required files. Expected: {}.",
                self.name(),
                self.required_files().join(", ")
            ));
        }
        let (exe, args, marker): (&str, &[&str], &str) = match self {
            Self::Php => ("php.exe", &["-n", "-v"], "PHP "),
            Self::Apache => ("bin/httpd.exe", &["-v"], "Apache/"),
            Self::Mysql => ("bin/mysqld.exe", &["--no-defaults", "--version"], " Ver "),
            Self::Composer => return Err("Detecting a Composer version requires PHP.".into()),
        };
        let output = Command::new(folder.join(exe))
            .args(args)
            .current_dir(folder)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|error| format!("Could not run {exe}: {error}"))?;
        let combined = String::from_utf8_lossy(&output.stdout);
        // MariaDB: mysqld --version may be empty; mysql.exe reports
        // "mysql Ver 15.1 Distrib 10.11.8-MariaDB".
        let (version, status_ok) = if combined.trim().is_empty() && self == Self::Mysql {
            let found = self.detect_via_client(folder);
            (found.clone().unwrap_or_default(), found.is_some())
        } else {
            (combined.to_string(), output.status.success())
        };
        let detected = if status_ok || self == Self::Mysql {
            self.detect_from_output(&version, marker)
        } else {
            None
        };
        let compatible = match self {
            Self::Php => version.contains("ZTS") && version.contains("x64"),
            Self::Apache => version.contains("Win64"),
            Self::Composer => unreachable!(),
            Self::Mysql => version.contains("Win64") || version.contains("MariaDB"),
        };
        if let Some(detected) = detected.filter(|_| status_ok && compatible) {
            Ok(detected.to_owned())
        } else {
            Err(format!(
                "Could not verify the {} runtime ({exe}, {}). Check the supported x64 versions and Microsoft Visual C++ Redistributable.",
                self.name(),
                output.status
            ))
        }
    }
}

impl Runtime {
    fn detect_from_output(&self, text: &str, marker: &str) -> Option<String> {
        // MariaDB client: "mysql Ver 15.1 Distrib 10.11.8-MariaDB"
        if *self == Self::Mysql && text.contains("Distrib ") {
            let raw = text.split("Distrib ").nth(1)?;
            let version = raw.split_whitespace().next()?;
            let version = version.trim_end_matches(['-', ',']).split('-').next()?;
            // MariaDB folders are named for the server version, e.g. 10.11.8.
            let version = version.split(',').next()?;
            if self.supports(version) {
                return Some(version.to_owned());
            }
            return None;
        }
        text.split_once(marker)
            .and_then(|(_, tail)| tail.split_ascii_whitespace().next())
            .map(|v| v.trim_end_matches('-').to_owned())
            .filter(|v| self.supports(v))
    }

    fn detect_via_client(&self, folder: &Path) -> Option<String> {
        let client = folder.join("bin/mysql.exe");
        if !client.is_file() {
            return None;
        }
        let output = Command::new(client)
            .args(["--no-defaults", "--version"])
            .current_dir(folder)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        self.detect_from_output(&text, " Ver ")
    }
}

pub type Selection = std::collections::BTreeMap<Runtime, String>;

pub fn read_selection(root: &Path) -> Result<Selection, String> {
    match File::open(selection_file(root)?) {
        Ok(file) => serde_json::from_reader(file)
            .map_err(|error| format!("Could not read Volt’s runtime selections: {error}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Selection::new()),
        Err(error) => Err(format!("Could not open Volt’s runtime selections: {error}")),
    }
}

pub fn load_selection(root: &Path) -> Result<Selection, String> {
    let mut selection = read_selection(root)?;
    let count = selection.len();
    // Drop persisted ids whose install no longer exists (e.g. after a
    // reinstall). Otherwise a stale `legacy` entry keeps becoming the
    // default via `active_id`. Legacy entries are only kept while the
    // flat install still validates.
    selection.retain(|runtime, id| runtime.installed_folder(root, id).is_some());
    for runtime in RUNTIMES {
        if let std::collections::btree_map::Entry::Vacant(entry) = selection.entry(runtime)
            && let Some(version) = versions(root, runtime).into_iter().next()
        {
            entry.insert(version);
        }
    }
    if selection.len() != count {
        save_selection(root, &selection)?;
    }
    Ok(selection)
}

fn selection_file(root: &Path) -> Result<PathBuf, String> {
    let parent = root
        .parent()
        .ok_or("Could not locate Volt’s config folder.")?;
    Ok(parent.join("config").join("runtime-versions.json"))
}

pub fn save_selection(root: &Path, selection: &Selection) -> Result<(), String> {
    let path = selection_file(root)?;
    let config = path
        .parent()
        .ok_or("Could not locate Volt’s config folder.")?;
    prepare(config)?;
    let mut file = tempfile::NamedTempFile::new_in(config).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut file, selection).map_err(|e| e.to_string())?;
    file.persist(path)
        .map_err(|error| format!("Could not save Volt’s runtime selections: {error}"))?;
    Ok(())
}

pub(crate) fn is_safe_folder_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.ends_with([' ', '.'])
}

fn version_parts(version: &str) -> Option<(u16, u16, u16)> {
    let mut parts = version.split('.');
    let parse = |part: &str| {
        let value = part.parse::<u16>().ok()?;
        (value.to_string() == part).then_some(value)
    };
    let version = (
        parse(parts.next()?)?,
        parse(parts.next()?)?,
        parse(parts.next()?)?,
    );
    parts.next().is_none().then_some(version)
}

/// Scan `runtimes/<component>/` and return every subfolder that has a
/// valid layout. Version is detected by running the binary; folders
/// whose version can't be verified are skipped (the app validates
/// binaries itself instead of trusting names). The `legacy` flat
/// install (`runtimes/php/` directly) is included with id `legacy`.
pub fn installed_entries(root: &Path, runtime: Runtime) -> Vec<RuntimeEntry> {
    let base = root.join(runtime.name());
    let mut entries = Vec::new();
    // Legacy flat install. Only list it when it validates — the base
    // folder itself is never installed until a user places files there.
    if runtime.installed_folder(root, LEGACY).is_some() {
        if let Ok(detected) = runtime.detect_version(&base) {
            entries.push(RuntimeEntry {
                id: LEGACY.into(),
                label: "Existing install".into(),
                version: detected,
                folder: base.clone(),
            });
        }
    }
    if let Ok(dir_entries) = fs::read_dir(&base) {
        for entry in dir_entries.flatten() {
            let Some(id) = entry.file_name().into_string().ok() else {
                continue;
            };
            if id == LEGACY || !is_safe_folder_name(&id) {
                continue;
            }
            let Some(folder) = runtime.installed_folder(root, &id) else {
                continue;
            };
            // Detect the version by executing the binary. Composer has
            // no direct version probe; use the folder name if it looks
            // like a supported version, else mark unknown. The composer
            // launcher hides versions it can't prove.
            let version = if runtime == Runtime::Composer {
                if runtime.supports(&id) {
                    id.clone()
                } else {
                    // Try to parse from the PHAR is not possible without
                    // PHP; keep unknown so the UI still lists it.
                    "unknown".to_owned()
                }
            } else {
                match runtime.detect_version(&folder) {
                    Ok(v) => v,
                    Err(_) => continue,
                }
            };
            // Deduplicate by folder path (legacy already handled).
            if !entries.iter().any(|e| e.folder == folder) {
                let label = if id == version {
                    version.clone()
                } else {
                    format!("{version} ({id})")
                };
                entries.push(RuntimeEntry {
                    id,
                    label,
                    version,
                    folder,
                });
            }
        }
    }
    // Legacy sorts first so it stays the default while it exists;
    // versioned installs sort newest first. Entries whose version
    // couldn't be parsed sort last.
    entries.sort_by(|a, b| {
        if a.id == LEGACY || b.id == LEGACY {
            return b.id.cmp(&a.id);
        }
        let ap = version_parts(&a.version);
        let bp = version_parts(&b.version);
        match (ap, bp) {
            (Some(a), Some(b)) => std::cmp::Reverse(a).cmp(&std::cmp::Reverse(b)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            _ => a.id.cmp(&b.id),
        }
    });
    entries
}

pub fn versions(root: &Path, runtime: Runtime) -> Vec<String> {
    installed_entries(root, runtime)
        .into_iter()
        .map(|e| e.id)
        .collect()
}

pub fn active_id(root: &Path, runtime: Runtime, selection: &Selection) -> Option<String> {
    selection.get(&runtime).cloned().or_else(|| {
        installed_entries(root, runtime)
            .into_iter()
            .next()
            .map(|e| e.id)
    })
}

pub fn active_version(root: &Path, runtime: Runtime, selection: &Selection) -> Option<String> {
    let id = active_id(root, runtime, selection)?;
    let entries = installed_entries(root, runtime);
    entries
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.version.clone())
        .or_else(|| {
            // Legacy id stores version directly for backwards compat.
            if runtime.supports(&id) || id == LEGACY {
                Some(id.clone())
            } else {
                None
            }
        })
}

pub fn active_folder(root: &Path, runtime: Runtime, selection: &Selection) -> Option<PathBuf> {
    runtime.installed_folder(root, &active_id(root, runtime, selection)?)
}

pub fn status(root: &Path, selection: &Selection) -> Vec<RuntimeStatus> {
    RUNTIMES
        .into_iter()
        .map(|runtime| {
            let entries = installed_entries(root, runtime);
            let active_id = active_id(root, runtime, selection);
            let active_folder = active_id.as_deref().and_then(|aid| {
                entries
                    .iter()
                    .find(|e| e.id == aid)
                    .map(|e| e.folder.clone())
            });
            RuntimeStatus {
                id: runtime,
                folder: root.join(runtime.name()),
                downloads: runtime
                    .packages()
                    .iter()
                    .map(|package| DownloadOption {
                        version: package.version,
                        size_bytes: package.size_bytes,
                    })
                    .collect(),
                entries,
                php_cli_configured: runtime == Runtime::Php
                    && active_folder
                        .as_deref()
                        .is_some_and(php_config::has_cli_ini),
                active_id,
                active_folder,
            }
        })
        .collect()
}

pub fn prepare(root: &Path) -> Result<(), String> {
    if is_link(root) {
        return Err("Volt’s runtime directory must not be a link or junction.".into());
    }
    fs::create_dir_all(root)
        .map_err(|error| format!("Could not create Volt’s runtime directory: {error}"))
}

pub fn install(
    root: &Path,
    runtime: Runtime,
    version: Option<String>,
    source: Option<String>,
    downloads: &Downloads,
    mut report: impl FnMut(InstallProgress),
) -> Result<String, InstallError> {
    prepare(root)?;
    let parent = root.join(runtime.name());
    prepare(&parent)?;
    let package = match (version.as_deref(), &source) {
        (Some(version), None) => {
            let package = runtime
                .packages()
                .iter()
                .find(|package| package.version == version)
                .ok_or("This version isn’t in Volt’s download catalog.")?;
            destination_available(&parent.join(package.version))?;
            Some(package)
        }
        (None, Some(_)) => None,
        _ if runtime == Runtime::Composer => {
            return Err("Choose a Composer version to download or a PHAR to import.".into());
        }
        _ => return Err("Choose a version to download or a ZIP or folder to import.".into()),
    };
    let temp = tempfile::Builder::new()
        .prefix(".volt-install-")
        .tempdir_in(root)
        .map_err(|error| format!("Could not create a runtime staging directory: {error}"))?;
    let staging = temp.path().join("runtime");
    fs::create_dir(&staging).map_err(|error| error.to_string())?;
    let staging = dunce::canonicalize(staging).map_err(|error| error.to_string())?;
    if runtime == Runtime::Composer {
        let detected = if let Some(package) = package {
            // The checksum identifies the release without having to run PHP.
            download(
                package.url,
                package.sha256,
                package.size_bytes,
                &staging.join(PHAR),
                Artifact::Composer,
                downloads,
                &mut report,
            )?;
            report(InstallProgress::Installing);
            package.version.to_owned()
        } else {
            report(InstallProgress::Installing);
            composer::stage_import(root, &source.expect("validated import"), &staging)?
        };
        promote(&staging, &parent.join(&detected))?;
        return Ok(detected);
    }
    let staged_runtime = if let Some(source) = source {
        let source = resolve_import(&source)?;
        if source.is_dir() {
            if staging.starts_with(&source)
                || dunce::canonicalize(&parent).is_ok_and(|parent| parent.starts_with(&source))
            {
                return Err(
                    "Select the extracted runtime folder, not a parent of Volt’s managed directory."
                        .into(),
                );
            }
            if !runtime.valid_layout(&source) {
                return Err(format!(
                    "Select the extracted {} folder containing {}.",
                    runtime.name(),
                    runtime.required_files().join(", ")
                )
                .into());
            }
            copy_runtime(runtime, &source, &staging)
                .map_err(|error| format!("Could not import the runtime: {error}"))?;
            staging
        } else {
            stage_import_zip(runtime, &source, &staging)?
        }
    } else {
        if let Some(package) = package {
            let archive = temp.path().join("download.zip");
            download(
                package.url,
                package.sha256,
                package.size_bytes,
                &archive,
                Artifact::Runtime,
                downloads,
                &mut report,
            )
            .map_err(|error| {
                error.context(|error| {
                    format!("{error} You can also import a ZIP file or extracted folder.")
                })
            })?;
            report(InstallProgress::Installing);
            extract(&archive, &staging, package.archive_root)
                .map_err(|error| format!("Could not extract the verified ZIP: {error}"))?;
        }
        staging
    };
    let detected = runtime.detect_version(&staged_runtime)?;
    if package.is_some_and(|package| package.version != detected) {
        return Err(format!(
            "The archive reports version {detected}, which doesn’t match the catalog."
        )
        .into());
    }
    if runtime == Runtime::Php {
        php_config::create_cli_ini(&staged_runtime)
            .map_err(|error| format!("Could not create PHP CLI configuration: {error}"))?;
    }
    promote(&staged_runtime, &parent.join(&detected))?;
    Ok(detected)
}

fn promote(staging: &Path, destination: &Path) -> Result<(), String> {
    destination_available(destination)?;
    if destination.is_dir() {
        fs::remove_dir(destination).map_err(|error| error.to_string())?;
    }
    fs::rename(staging, destination)
        .map_err(|error| format!("Could not install the staged runtime: {error}"))
}

fn resolve_import(source: &str) -> Result<PathBuf, String> {
    let path = Path::new(source);
    let is_zip = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    if !path.is_absolute() {
        return Err("Select a local ZIP file or extracted runtime folder.".into());
    }
    match dunce::canonicalize(path) {
        Ok(path) if path.is_dir() || (is_zip && path.is_file()) => Ok(path),
        _ => Err(format!(
            "Could not open a ZIP file or folder at {}.",
            path.display()
        )),
    }
}

fn stage_import_zip(runtime: Runtime, source: &Path, staging: &Path) -> Result<PathBuf, String> {
    extract(source, staging, "").map_err(|error| format!("Could not extract the ZIP: {error}"))?;
    let folder = if runtime.valid_layout(staging) {
        staging.to_path_buf()
    } else {
        // Vendor ZIPs may place the distribution one folder deep (e.g. Apache24).
        let mut candidate = None;
        for entry in fs::read_dir(staging).map_err(|error| error.to_string())? {
            let path = entry.map_err(|error| error.to_string())?.path();
            if path.is_dir() && runtime.valid_layout(&path) && candidate.replace(path).is_some() {
                return Err(
                    "This ZIP contains multiple matching runtimes. Import one at a time.".into(),
                );
            }
        }
        candidate.ok_or_else(|| {
            format!(
                "The ZIP does not contain a {} distribution with {}.",
                runtime.name(),
                runtime.required_files().join(", ")
            )
        })?
    };
    // Only move the distribution into place, never its existing MySQL config or databases.
    if runtime == Runtime::Mysql {
        remove_mysql_state(&folder)
            .map_err(|error| format!("Could not exclude existing MySQL files: {error}"))?;
    } else if runtime == Runtime::Php {
        let tools = folder.join(COMPOSER_DIR);
        match fs::symlink_metadata(&tools) {
            Ok(info) => {
                if info.is_dir() {
                    fs::remove_dir_all(&tools)
                } else {
                    fs::remove_file(&tools)
                }
                .map_err(|error| {
                    format!("Could not exclude the imported Composer bundle: {error}")
                })?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(folder)
}

fn destination_available(destination: &Path) -> Result<(), String> {
    match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(info)
            if info.is_dir()
                && !is_link(destination)
                && fs::read_dir(destination).is_ok_and(|mut entries| entries.next().is_none()) =>
        {
            Ok(())
        }
        _ => Err(format!(
            "{} already contains files. Volt won’t overwrite them. Stop the component and move the folder aside if you want to replace it.",
            destination.display()
        )),
    }
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_attributes() & 0x400 != 0)
}

fn is_mysql_state(name: &std::ffi::OsStr) -> bool {
    ["data", "my.ini", "my.cnf"]
        .iter()
        .any(|item| name.eq_ignore_ascii_case(item))
}

fn remove_mysql_state(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if is_mysql_state(&entry.file_name()) {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

fn copy_runtime(runtime: Runtime, source: &Path, staging: &Path) -> io::Result<()> {
    let entries = walkdir::WalkDir::new(source)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() != 1
                || match runtime {
                    Runtime::Php => !entry.file_name().eq_ignore_ascii_case(COMPOSER_DIR),
                    Runtime::Mysql => !is_mysql_state(entry.file_name()),
                    Runtime::Apache | Runtime::Composer => true,
                }
        });
    for entry in entries {
        let entry = entry?;
        if is_link(entry.path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Links and junctions aren’t imported: {}",
                    entry.path().display()
                ),
            ));
        }
        let relative = entry
            .path()
            .strip_prefix(source)
            .map_err(io::Error::other)?;
        let to = staging.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir(&to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

fn verify_hash(path: &Path, expected: &str) -> Result<(), String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        let bytes = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if bytes == 0 {
            break;
        }
        hash.update(&buffer[..bytes]);
    }
    let actual = hash
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            use std::fmt::Write;
            let _ = write!(text, "{byte:02x}");
            text
        });
    if actual != expected {
        return Err(
            "The download’s SHA-256 doesn’t match the pinned checksum. Volt did not install it."
                .into(),
        );
    }
    Ok(())
}

fn extract(archive: &Path, staging: &Path, archive_root: &str) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(File::open(archive)?)?;
    let mut expanded_size = 0_u64;
    for index in 0..archive.len() {
        let mut item = archive.by_index(index)?;
        // Reject absolute and traversing names before enclosed_name normalizes them.
        if Path::new(item.name()?.as_ref())
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsafe ZIP entry path",
            ));
        }
        let path = item
            .enclosed_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Unsafe ZIP entry path"))?;
        let relative = if archive_root.is_empty() {
            path.as_path()
        } else if let Ok(path) = path.strip_prefix(archive_root) {
            path
        } else {
            continue;
        };
        if item.is_symlink()
            || relative.components().any(|part| {
                !matches!(part, Component::Normal(_))
                    || part.as_os_str().to_string_lossy().contains(':')
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsafe ZIP entry",
            ));
        }
        if relative.as_os_str().is_empty() {
            continue;
        }
        expanded_size = expanded_size.saturating_add(item.size());
        if expanded_size > 2 * 1024 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The ZIP exceeds the 2 GiB extraction limit",
            ));
        }
        let destination = staging.join(relative);
        if item.is_dir() {
            fs::create_dir_all(&destination)?;
        } else {
            fs::create_dir_all(destination.parent().expect("staging directory"))?;
            let mut file = File::create_new(destination)?;
            let size = item.size();
            if io::copy(&mut (&mut item).take(size + 1), &mut file)? != size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Incorrect ZIP entry size",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_to_replace_existing_files_and_skips_mysql_data_on_import() {
        let sandbox = tempfile::tempdir().unwrap();
        let source = sandbox.path().join("source");
        let staging = sandbox.path().join("staging");
        fs::create_dir_all(source.join("bin")).unwrap();
        fs::create_dir_all(source.join("Data")).unwrap();
        fs::create_dir(&staging).unwrap();
        fs::write(source.join("Data/private"), "private").unwrap();
        fs::write(source.join("my.ini"), "local config").unwrap();
        fs::write(source.join("bin/mysql.exe"), "test").unwrap();
        copy_runtime(Runtime::Mysql, &source, &staging).unwrap();
        assert!(!staging.join("Data").exists());
        assert!(!staging.join("my.ini").exists());
        assert!(staging.join("bin/mysql.exe").is_file());
        assert!(destination_available(&staging).is_err());
    }

    fn write_zip(path: &Path, names: impl IntoIterator<Item = String>) {
        use std::io::Write;
        let mut archive = zip::ZipWriter::new(File::create(path).unwrap());
        for name in names {
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(b"test").unwrap();
        }
        archive.finish().unwrap();
    }

    #[test]
    fn imports_flat_and_wrapped_runtime_archives() {
        for (runtime, prefix) in [(Runtime::Php, ""), (Runtime::Apache, "Apache24/")] {
            let sandbox = tempfile::tempdir().unwrap();
            let archive = sandbox.path().join("runtime.ZIP");
            let staging = sandbox.path().join("staging");
            fs::create_dir(&staging).unwrap();
            write_zip(
                &archive,
                runtime
                    .required_files()
                    .iter()
                    .map(|name| format!("{prefix}{name}")),
            );
            let source = resolve_import(archive.to_str().unwrap()).unwrap();
            let folder = stage_import_zip(runtime, &source, &staging).unwrap();
            assert_eq!(folder, staging.join(prefix));
            assert!(runtime.valid_layout(&folder));
        }
    }

    #[test]
    fn imports_php_without_copying_a_bundled_composer_launcher() {
        let sandbox = tempfile::tempdir().unwrap();
        let archive = sandbox.path().join("php.zip");
        let staging = sandbox.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let composer = format!("{COMPOSER_DIR}/composer.bat");
        write_zip(
            &archive,
            Runtime::Php
                .required_files()
                .iter()
                .map(|name| (*name).to_owned())
                .chain([composer.clone()]),
        );
        let folder = stage_import_zip(Runtime::Php, &archive, &staging).unwrap();
        assert!(Runtime::Php.valid_layout(&folder));
        assert!(!folder.join(COMPOSER_DIR).exists());

        fs::create_dir(folder.join(COMPOSER_DIR)).unwrap();
        fs::write(folder.join(&composer), "untrusted").unwrap();
        let target = sandbox.path().join("copy");
        fs::create_dir(&target).unwrap();
        copy_runtime(Runtime::Php, &folder, &target).unwrap();
        assert!(Runtime::Php.valid_layout(&target));
        assert!(!target.join(COMPOSER_DIR).exists());
        assert!(folder.join(composer).exists());
    }

    #[test]
    fn excludes_mysql_data_and_configuration_from_zip_imports() {
        let sandbox = tempfile::tempdir().unwrap();
        let archive = sandbox.path().join("runtime.zip");
        let staging = sandbox.path().join("staging");
        fs::create_dir(&staging).unwrap();
        write_zip(
            &archive,
            [
                "bin/mysql.exe",
                "bin/mysqld.exe",
                "Data/private",
                "my.ini",
                "MY.CNF",
            ]
            .map(|name| format!("mysql-8.4.13-winx64/{name}")),
        );
        let folder = stage_import_zip(Runtime::Mysql, &archive, &staging).unwrap();
        assert!(Runtime::Mysql.valid_layout(&folder));
        for name in ["Data", "my.ini", "MY.CNF"] {
            assert!(!folder.join(name).exists());
        }
    }

    #[test]
    fn rejects_unsafe_or_incompatible_runtime_archives() {
        let sandbox = tempfile::tempdir().unwrap();
        let archive = sandbox.path().join("runtime.zip");
        let staging = sandbox.path().join("staging");
        fs::create_dir(&staging).unwrap();
        write_zip(&archive, ["../escaped.exe".into()]);
        let error = stage_import_zip(Runtime::Php, &archive, &staging).unwrap_err();
        assert!(error.contains("Unsafe ZIP entry path"));
        assert!(!sandbox.path().join("escaped.exe").exists());

        write_zip(&archive, ["README.txt".into()]);
        let error = stage_import_zip(Runtime::Php, &archive, &staging).unwrap_err();
        assert!(error.contains("does not contain a php distribution"));
    }

    #[test]
    fn existing_flat_install_stays_active_until_explicitly_switched() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().join("runtimes");
        // Legacy is the `mysql/` folder itself (flat install).
        let legacy = root.join("mysql");
        fs::create_dir_all(legacy.join("bin")).unwrap();
        for name in Runtime::Mysql.required_files() {
            fs::write(legacy.join(name), "test").unwrap();
        }
        for version in ["8.4.6", "8.4.13"] {
            let folder = root.join("mysql").join(version);
            fs::create_dir_all(folder.join("bin")).unwrap();
            for name in Runtime::Mysql.required_files() {
                fs::write(folder.join(name), "test").unwrap();
            }
        }
        // versions() now detects by running the binary; fixtures aren't
        // real executables, so assert via folder resolution instead.
        assert!(Runtime::Mysql.folder(&root, LEGACY).is_some());
        assert!(Runtime::Mysql.folder(&root, "8.4.6").is_some());
        assert!(Runtime::Mysql.folder(&root, "8.4.13").is_some());
        // Selection stores the folder id.
        let mut selection = Selection::new();
        selection.insert(Runtime::Mysql, LEGACY.into());
        assert_eq!(selection.get(&Runtime::Mysql).unwrap(), LEGACY);
        selection.insert(Runtime::Mysql, "8.4.6".into());
        save_selection(&root, &selection).unwrap();
        // load_selection auto-populates PHP/Apache with legacy entries
        // when those folders exist; check the MySQL key specifically.
        let loaded = load_selection(&root).unwrap();
        assert_eq!(loaded.get(&Runtime::Mysql).unwrap(), "8.4.6");
        fs::remove_dir_all(root.join("mysql/8.4.6")).unwrap();
        assert!(active_folder(&root, Runtime::Mysql, &selection).is_none());
        assert!(Runtime::Mysql.installed_folder(&root, LEGACY).is_some());
        assert!(Runtime::Mysql.folder(&root, "../8.4.6").is_none());
    }

    #[test]
    fn rejects_an_incorrect_archive_hash() {
        let sandbox = tempfile::tempdir().unwrap();
        let file = sandbox.path().join("download.zip");
        fs::write(&file, b"abc").unwrap();
        assert!(verify_hash(&file, "bad").is_err());
        verify_hash(
            &file,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        .unwrap();
    }

    #[test]
    #[ignore = "downloads pinned Composer and PHP builds and requires the VC++ x64 runtime"]
    fn installs_imports_and_switches_composer() {
        let sandbox = tempfile::Builder::new()
            .prefix("Volt's Composer test ")
            .tempdir()
            .unwrap();
        let root = sandbox.path().join("runtimes");
        let downloads = Downloads::default();
        let download_release = |root: &Path, id: Runtime, version: &str| {
            install(root, id, Some(version.into()), None, &downloads, |_| {}).unwrap()
        };
        let version = download_release(
            &root,
            Runtime::Composer,
            Runtime::Composer.packages()[0].version,
        );
        let mut selection = load_selection(&root).unwrap();
        assert_eq!(versions(&root, Runtime::Composer), [version.as_str()]);
        assert!(sync_composer_launcher(&root, &selection).unwrap().is_none());

        let php_version = download_release(&root, Runtime::Php, Runtime::Php.packages()[0].version);
        let php = Runtime::Php.installed_folder(&root, &php_version).unwrap();
        assert!(!php.join(COMPOSER_DIR).exists());
        selection = load_selection(&root).unwrap();
        let launcher = sync_composer_launcher(&root, &selection)
            .unwrap()
            .unwrap()
            .join(LAUNCHER);
        let run_composer = |version: &str| {
            let output = Command::new(&launcher)
                .args(["--version", "--no-ansi", "--no-plugins", "--no-scripts"])
                .current_dir(sandbox.path())
                .output()
                .unwrap();
            let text = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                output.status.success() && text.contains(&format!("Composer version {version} ")),
                "{text}"
            );
            assert!(!text.contains("PHP Startup:"), "{text}");
            text
        };
        assert!(run_composer(&version).contains(&format!("PHP version {php_version}")));

        let other = Runtime::Composer.packages().last().unwrap().version;
        let depot = sandbox.path().join("source");
        download_release(&depot, Runtime::Composer, other);
        let source = Runtime::Composer
            .installed_folder(&depot, other)
            .unwrap()
            .join(PHAR);
        assert_eq!(
            install(
                &root,
                Runtime::Composer,
                None,
                Some(source.display().to_string()),
                &downloads,
                |_| {}
            )
            .unwrap(),
            other
        );
        assert_eq!(
            versions(&root, Runtime::Composer),
            [version.as_str(), other]
        );
        assert_eq!(load_selection(&root).unwrap()[&Runtime::Composer], version);
        selection.insert(Runtime::Composer, other.into());
        save_selection(&root, &selection).unwrap();
        fs::remove_file(php.join("php.ini")).unwrap(); // Exercise the launcher's CLI defaults.
        sync_composer_launcher(&root, &selection).unwrap();
        run_composer(other);
    }

    #[test]
    fn cancels_composer_download_without_installing_files() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path();
        let downloads = Downloads::default();
        let result = install(
            root,
            Runtime::Composer,
            Some(Runtime::Composer.packages()[0].version.into()),
            None,
            &downloads,
            |progress| {
                if let InstallProgress::Downloading {
                    artifact: Artifact::Composer,
                    id,
                    ..
                } = progress
                {
                    assert!(downloads.cancel(id));
                }
            },
        );
        assert!(matches!(result, Err(InstallError::Cancelled)));
        assert!(versions(root, Runtime::Composer).is_empty());
        assert!(
            fs::read_dir(root)
                .unwrap()
                .all(|entry| entry.unwrap().file_name() == "composer")
        );
    }

    #[test]
    #[ignore = "downloads the pinned vendor archives and requires the VC++ x64 runtime"]
    fn downloads_and_validates_pinned_stack() {
        let sandbox = tempfile::tempdir().unwrap();
        let downloads = sandbox.path().join("downloads");
        std::thread::scope(|scope| {
            for runtime in RUNTIMES {
                for package in runtime.packages() {
                    let root = &downloads;
                    scope.spawn(move || {
                        install(
                            root,
                            runtime,
                            Some(package.version.into()),
                            None,
                            &Downloads::default(),
                            |_| {},
                        )
                        .unwrap_or_else(|error| {
                            panic!("{runtime:?} {}: {error:?}", package.version)
                        });
                        assert!(runtime.installed_folder(root, package.version).is_some());
                    });
                }
            }
        });
        let imports = sandbox.path().join("imports");
        let version = install(
            &imports,
            Runtime::Php,
            None,
            Some(downloads.join("php/8.3.37").display().to_string()),
            &Downloads::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(version, "8.3.37");
        let php = Runtime::Php.installed_folder(&imports, &version).unwrap();
        assert!(!php.join(COMPOSER_DIR).exists());
        assert!(php_config::has_cli_ini(&php));
        assert_eq!(versions(&downloads, Runtime::Php), ["8.4.28", "8.3.37"]);
    }
}
