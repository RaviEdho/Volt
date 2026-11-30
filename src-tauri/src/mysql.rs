use crate::local::{CREATE_NO_WINDOW, read_tail, resolve_folder};
use serde::Serialize;
use std::{
    ffi::OsString,
    fs, io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent},
};

const ADDRESS: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 3307));
const PASSWORD_MARKER: &str = "A temporary password is generated for root@localhost: ";
const ROOT_PASSWORD_FILE: &str = "root_password.txt";

fn root_password_path(data_dir: &Path) -> PathBuf {
    data_dir.parent().map_or_else(
        || PathBuf::from(ROOT_PASSWORD_FILE),
        |parent| {
            parent.join(format!(
                "{}-{ROOT_PASSWORD_FILE}",
                data_dir.file_name().map_or_else(
                    || "mysql".to_owned(),
                    |name| name.to_string_lossy().into_owned()
                )
            ))
        },
    )
}

fn load_saved_root_password(data_dir: &Path) -> Option<String> {
    fs::read_to_string(root_password_path(data_dir))
        .ok()
        .map(|password| password.trim().to_owned())
        .filter(|password| !password.is_empty())
}

fn save_root_password(data_dir: &Path, password: &str) -> Result<(), String> {
    let parent = data_dir.parent().ok_or_else(|| {
        format!(
            "Could not locate the parent of Volt’s MySQL data folder: {}",
            data_dir.display()
        )
    })?;
    create_managed_directory(parent)
        .map_err(|error| format!("Could not prepare Volt’s MySQL data folder: {error}"))?;
    fs::write(root_password_path(data_dir), format!("{password}\r\n"))
        .map_err(|error| format!("Could not save the MySQL root password: {error}"))
}

#[derive(Default)]
pub struct MySql {
    run: Option<Run>,
    ready: bool,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    running: bool,
    ready: bool,
    error: Option<String>,
    logs: String,
    data_dir: PathBuf,
    root_password: Option<String>,
    root_password_missing: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    status: Status,
    temporary_password: Option<String>,
}

struct Run {
    child: Child,
    workspace: TempDir,
    data_dir: PathBuf,
}

impl MySql {
    pub fn start(&mut self, storage: &Path, folder: &str) -> Started {
        let status = self.status(storage);
        if status.running {
            return Started {
                status,
                temporary_password: None,
            };
        }
        self.run = None;
        self.ready = false;
        let mut temporary_password = None;
        self.error = self
            .start_inner(storage, folder, &mut temporary_password)
            .err();
        Started {
            status: self.status(storage),
            temporary_password,
        }
    }

    fn start_inner(
        &mut self,
        storage: &Path,
        folder: &str,
        password: &mut Option<String>,
    ) -> Result<(), String> {
        let base = resolve_folder(folder, "MySQL")?;
        let executable = base.join("bin/mysqld.exe");
        if !executable.is_file() {
            return Err("Select the MySQL folder containing bin/mysqld.exe.".into());
        }
        verify_version(&executable)?;
        if accepts_connections() {
            return Err(format!(
                "{ADDRESS} is already in use. Stop the other server before starting Volt’s MySQL."
            ));
        }
        let parent = storage
            .parent()
            .ok_or("Could not locate the parent of Volt’s MySQL data folder.")?;
        create_managed_directory(parent)
            .map_err(|error| format!("Could not prepare Volt’s MySQL data folder: {error}"))?;
        *password = initialize_if_needed(parent, storage, &executable, &base)?;
        if let Some(password) = password.as_ref() {
            save_root_password(storage, password)?;
        }
        let mut run = Run::launch(&executable, &base, storage)?;
        let result = run.wait_for_ready().map_err(|error| match run.stop() {
            Ok(()) => error,
            Err(stop_error) => format!("{error} MySQL is still running: {stop_error}"),
        });
        self.ready = result.is_ok();
        self.run = Some(run);
        result
    }

    pub fn is_running(&mut self) -> bool {
        self.run
            .as_mut()
            .is_some_and(|run| !matches!(run.child.try_wait(), Ok(Some(_))))
    }

    pub fn stop(&mut self, storage: &Path) -> Status {
        if let Some(run) = &mut self.run {
            match run.stop() {
                Ok(()) => {
                    self.error = None;
                    self.ready = false;
                }
                Err(error) => self.error = Some(format!("Could not shut down MySQL: {error}")),
            }
        }
        self.status(storage)
    }

    /// Reset root@localhost to a fresh temporary password, following the
    /// official MySQL reset procedure: stop the server, restart it with
    /// `--skip-grant-tables --init-file`, and let the init file run the
    /// ALTER USER before the server is usable. The new temporary password
    /// is saved beside the data directory and returned so the UI can show
    /// it immediately.
    pub fn reset_root_password(&mut self, storage: &Path, folder: &str) -> Started {
        if let Some(run) = &mut self.run {
            let _ = run.stop();
        }
        self.run = None;
        self.ready = false;
        self.error = None;
        let mut temporary_password = None;
        let result = self.reset_inner(storage, folder, &mut temporary_password);
        self.error = result.err();
        Started {
            status: self.status(storage),
            temporary_password,
        }
    }

    fn reset_inner(
        &mut self,
        storage: &Path,
        folder: &str,
        password: &mut Option<String>,
    ) -> Result<(), String> {
        let base = resolve_folder(folder, "MySQL")?;
        let executable = base.join("bin/mysqld.exe");
        if !executable.is_file() {
            return Err("Select the MySQL folder containing bin/mysqld.exe.".into());
        }
        verify_version(&executable)?;
        if accepts_connections() {
            return Err(format!(
                "{ADDRESS} is already in use. Stop the other server before resetting Volt’s MySQL root password."
            ));
        }
        let parent = storage
            .parent()
            .ok_or("Could not locate the parent of Volt’s MySQL data folder.")?;
        create_managed_directory(parent)
            .map_err(|error| format!("Could not prepare Volt’s MySQL data folder: {error}"))?;
        let metadata = fs::symlink_metadata(storage).map_err(|_| {
            format!(
                "{} is not an initialized MySQL data folder. Start MySQL first.",
                storage.display()
            )
        })?;
        verify_directory(&metadata)
            .map_err(|error| format!("Invalid MySQL data folder: {error}"))?;
        if !storage.join("mysql.ibd").is_file() {
            return Err(format!(
                "{} isn’t an initialized MySQL data folder. Start MySQL first.",
                storage.display()
            ));
        }
        let temporary = generate_temporary_password();
        // Write the reset SQL to a temporary file. It is removed as soon as the server has started.
        let reset_folder = tempfile::Builder::new()
            .prefix("volt-mysql-reset-")
            .tempdir()
            .map_err(|error| {
                format!("Could not create a temporary folder for the reset: {error}")
            })?;
        let init_file = reset_folder.path().join("init.sql");
        fs::write(
            &init_file,
            format!(
                "ALTER USER 'root'@'localhost' IDENTIFIED WITH caching_sha2_password BY '{}';\n",
                sql_literal(&temporary)
            ),
        )
        .map_err(|error| format!("Could not write the reset file: {error}"))?;
        let mut run = Run::launch_for_reset(&executable, &base, storage, &init_file)?;
        let result = run.wait_for_ready().map_err(|error| match run.stop() {
            Ok(()) => error,
            Err(stop_error) => format!("{error} MySQL is still running: {stop_error}"),
        });
        if result.is_err() {
            drop(reset_folder);
            return result;
        }
        // The init file executes before the server reports "ready for connections". The reset folder (and its password file) is then removed, and Volt keeps the running server.
        save_root_password(storage, &temporary)?;
        *password = Some(temporary);
        drop(reset_folder);
        self.ready = true;
        self.run = Some(run);
        Ok(())
    }

    pub fn status(&mut self, storage: &Path) -> Status {
        let mut running = false;
        let mut logs = String::new();
        if let Some(run) = &mut self.run {
            logs = run.logs();
            match run.child.try_wait() {
                Ok(None) => running = true,
                Ok(Some(exit)) => {
                    if self.ready {
                        self.error = Some(format!("MySQL exited unexpectedly ({exit})."));
                        self.ready = false;
                    }
                }
                Err(error) => {
                    running = true;
                    self.error = Some(format!("Could not check MySQL: {error}"));
                    self.ready = false;
                }
            }
        }
        let data_dir = self
            .run
            .as_ref()
            .filter(|_| running)
            .map_or_else(|| storage.to_path_buf(), |run| run.data_dir.clone());
        let root_password = load_saved_root_password(&data_dir);
        let root_password_missing = root_password.is_none() && data_dir.join("mysql.ibd").is_file();
        Status {
            running,
            ready: self.ready,
            error: self.error.clone(),
            logs,
            data_dir,
            root_password,
            root_password_missing,
        }
    }
}

fn create_managed_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    verify_directory(&fs::symlink_metadata(path)?)
}

fn verify_directory(metadata: &fs::Metadata) -> io::Result<()> {
    const REPARSE_POINT: u32 = 0x400;
    if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular directory, not a link or junction.",
        ));
    }
    Ok(())
}

fn server(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .arg("--no-defaults")
        .env_remove("MYSQLD_PARENT_PID")
        .env_remove("MYSQLD_WINDOWS_SERVICE")
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command
}

fn option(name: &str, path: &Path) -> OsString {
    let mut value = OsString::from(name);
    value.push(path.as_os_str());
    value
}

fn verify_version(executable: &Path) -> Result<(), String> {
    let version = server(executable)
        .arg("--version")
        .output()
        .map_err(|error| format!("Could not run MySQL: {error}"))?;
    let text = String::from_utf8_lossy(&version.stdout);
    if !version.status.success() {
        return Err(
            "Volt could not verify the selected MySQL/MariaDB version. Check the Visual C++ runtime.".into(),
        );
    }
    // Accept MySQL 5.7 / 8.0 / 8.4 and MariaDB (10.x). MariaDB may report
    // nothing on mysqld --version; verify via the client if needed.
    if is_supported(&text) {
        return Ok(());
    }
    if let Some(client) = executable.parent().map(|p| p.join("mysql.exe")) {
        if client.is_file() {
            if let Ok(out) = std::process::Command::new(&client)
                .args(["--no-defaults", "--version"])
                .output()
            {
                let client_text = String::from_utf8_lossy(&out.stdout);
                if out.status.success() && is_supported(&client_text) {
                    return Ok(());
                }
            }
        }
    }
    Err(
        "Volt supports MySQL 5.7, 8.0, 8.4 and MariaDB 10.x. Select a supported installation."
            .into(),
    )
}

fn is_supported(text: &str) -> bool {
    // mysqld Ver 8.4.13 for Win64 ...  or  mysql Ver 15.1 Distrib 10.11.8-MariaDB
    if let Some(pos) = text.find("Distrib ") {
        let rest = &text[pos + 8..];
        let version = rest
            .split_whitespace()
            .next()
            .unwrap_or("")
            .split('-')
            .next()
            .unwrap_or("");
        if let Some((a, _)) = version.split_once('.') {
            return a == "10";
        }
    }
    if let Some((_, rest)) = text.split_once(" Ver ") {
        let version = rest.split_whitespace().next().unwrap_or("");
        let version = version.trim_end_matches(['-', ',']);
        let version = version.split('-').next().unwrap_or(version);
        return matches!(version, v if v.starts_with("5.7.") || v.starts_with("8.0.") || v.starts_with("8.4.") || v.starts_with("10."));
    }
    false
}

fn initialize_if_needed(
    storage: &Path,
    data: &Path,
    executable: &Path,
    base: &Path,
) -> Result<Option<String>, String> {
    match fs::symlink_metadata(data) {
        Ok(metadata) => {
            verify_directory(&metadata)
                .map_err(|error| format!("Invalid MySQL data folder: {error}"))?;
            if !data.join("mysql.ibd").is_file() {
                return Err(format!(
                    "{} exists but isn’t an initialized MySQL data folder. Volt won’t replace it.",
                    data.display()
                ));
            }
            return Ok(None);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(format!("Could not inspect the MySQL data folder: {error}")),
    }

    // Initialize off to the side; a failed initialization never becomes the live data directory.
    let staging = tempfile::Builder::new()
        .prefix("initialize-")
        .tempdir_in(storage)
        .map_err(|error| format!("Could not create MySQL’s staging folder: {error}"))?;
    let result = server(executable)
        .current_dir(base.join("bin"))
        .arg(option("--basedir=", base))
        .arg(option("--datadir=", staging.path()))
        .args(["--initialize", "--console", "--lc-messages=en_US"])
        .output()
        .map_err(|error| format!("Could not initialize MySQL: {error}"))?;
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stderr),
        String::from_utf8_lossy(&result.stdout)
    );
    if !result.status.success() {
        let details = output
            .lines()
            .filter(|line| !line.contains(PASSWORD_MARKER))
            .collect::<Vec<_>>();
        let start = details.len().saturating_sub(6);
        return Err(format!(
            "MySQL initialization failed ({}).\n{}",
            result.status,
            details[start..].join("\n")
        ));
    }
    let password = output.lines()
        .find_map(|line| line.split_once(PASSWORD_MARKER).map(|(_, password)| password.trim()))
        .filter(|password| !password.is_empty())
        .ok_or("MySQL did not report a temporary root password. Volt did not keep the new data folder.")?
        .to_owned();
    fs::rename(staging.path(), data)
        .map_err(|error| format!("Could not save the initialized MySQL data folder: {error}"))?;
    Ok(Some(password))
}

fn generate_temporary_password() -> String {
    const CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789!@#%^*_-";
    let mut bytes = [0u8; 20];
    // Windows CNG is already available through windows-sys. It supplies the random bytes without adding a new dependency.
    let mut handle = std::ptr::null_mut();
    let algorithm = "RNG"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let status = unsafe {
        windows_sys::Win32::Security::Cryptography::BCryptOpenAlgorithmProvider(
            &mut handle,
            algorithm.as_ptr(),
            std::ptr::null(),
            0,
        )
    };
    if status >= 0 && !handle.is_null() {
        let status = unsafe {
            windows_sys::Win32::Security::Cryptography::BCryptGenRandom(
                handle,
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                0,
            )
        };
        unsafe {
            windows_sys::Win32::Security::Cryptography::BCryptCloseAlgorithmProvider(handle, 0)
        };
        if status >= 0 {
            let mut password = String::with_capacity(bytes.len());
            for byte in bytes {
                password.push(CHARS[(byte as usize) % CHARS.len()] as char);
            }
            return password;
        }
    }
    // Fallback if CNG is unavailable: mix time, process id, and a deterministic stream.
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_nanos() as u64) ^ ((std::process::id() as u64) << 32))
        .unwrap_or(0x9e37);
    let mut password = String::with_capacity(bytes.len());
    for _ in 0..bytes.len() {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        let byte = (seed.wrapping_mul(0x2545F4914F6CDD1D) >> 56) as usize;
        password.push(CHARS[byte % CHARS.len()] as char);
    }
    password
}

fn sql_literal(password: &str) -> String {
    password.replace('\\', "\\\\").replace('\'', "\\'")
}

impl Run {
    fn launch_for_reset(
        executable: &Path,
        base: &Path,
        data: &Path,
        init_file: &Path,
    ) -> Result<Self, String> {
        let workspace = tempfile::Builder::new()
            .prefix("volt-mysql-reset-")
            .tempdir()
            .map_err(|error| format!("Could not prepare MySQL’s reset log folder: {error}"))?;
        let log = fs::File::create(workspace.path().join("mysql.log"))
            .map_err(|error| format!("Could not open MySQL’s reset log: {error}"))?;
        let stderr = log.try_clone().map_err(|error| error.to_string())?;
        let args = vec![
            option("--basedir=", base),
            option("--datadir=", data),
            "--console".into(),
            "--bind-address=127.0.0.1".into(),
            "--port=3307".into(),
            "--skip-grant-tables".into(),
            option("--init-file=", init_file),
            "--shared-memory".into(),
            "--lc-messages=en_US".into(),
        ];
        let child = server(executable)
            .current_dir(base.join("bin"))
            .args(&args)
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|error| format!("Could not launch MySQL for the reset: {error}"))?;
        Ok(Self {
            child,
            workspace,
            data_dir: data.to_path_buf(),
        })
    }

    fn launch(executable: &Path, base: &Path, data: &Path) -> Result<Self, String> {
        let workspace = tempfile::Builder::new()
            .prefix("volt-mysql-")
            .tempdir()
            .map_err(|error| format!("Could not prepare MySQL’s log folder: {error}"))?;
        let log = fs::File::create(workspace.path().join("mysql.log"))
            .map_err(|error| format!("Could not open MySQL’s startup log: {error}"))?;
        let stderr = log.try_clone().map_err(|error| error.to_string())?;
        // Read the version once for MariaDB legacy-window detection.
        let version_text = match std::process::Command::new(executable)
            .args(["--no-defaults", "--version"])
            .output()
        {
            Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
            Err(_) => String::new(),
        };
        let is_57 = version_text.contains("5.7.");
        let mut args = vec![
            option("--basedir=", base),
            option("--datadir=", data),
            "--console".into(),
            "--bind-address=127.0.0.1".into(),
            "--port=3307".into(),
        ];
        if !is_57 {
            args.extend([
                "--skip-named-pipe".into(),
                "--skip-shared-memory".into(),
                "--skip-log-bin".into(),
            ]);
        }
        if version_text.contains("8.0.")
            || version_text.contains("8.4.")
            || version_text.contains("MariaDB")
        {
            args.push("--mysqlx=OFF".into());
        }
        if version_text.contains("8.4.") {
            args.extend([
                "--persisted-globals-load=OFF".into(),
                "--upgrade=NONE".into(),
                // --no-monitor also avoids the brief console window that
                // MySQL 8.4's monitor process flashes on Windows.
                "--no-monitor".into(),
            ]);
        }
        if version_text.contains("8.0.") || version_text.contains("MariaDB") {
            args.push("--skip-log-bin".into());
        }
        args.push("--lc-messages=en_US".into());
        // --no-monitor is 8.4+; omit on older builds.
        let child = server(executable)
            .current_dir(base.join("bin"))
            .args(&args)
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|error| format!("Could not launch MySQL: {error}"))?;
        Ok(Self {
            child,
            workspace,
            data_dir: data.to_path_buf(),
        })
    }

    fn logs(&self) -> String {
        read_tail(&self.workspace.path().join("mysql.log")).unwrap_or_default()
    }

    fn wait_for_ready(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if let Some(exit) = self.child.try_wait().map_err(|error| error.to_string())? {
                return Err(format!(
                    "MySQL exited during startup ({exit}). See the MySQL log."
                ));
            }
            if self.logs().contains("ready for connections") && accepts_connections() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(150));
        }
        Err(format!(
            "MySQL did not become ready at {ADDRESS} within 25 seconds."
        ))
    }

    fn stop(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_some() {
            return Ok(());
        }
        // MySQL 8.4's Windows --no-monitor process listens on this per-PID event.
        // Older builds (5.7 / 8.0 / MariaDB) don't, so their stop falls through
        // to the force-kill below.
        let name = format!("MYSQLShutdown{}\0", self.child.id())
            .encode_utf16()
            .collect::<Vec<_>>();
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if !event.is_null() {
            let sent = unsafe { SetEvent(event) };
            unsafe { CloseHandle(event) };
            if sent != 0 && self.wait_exited(Duration::from_secs(20)) {
                return Ok(());
            }
        }
        // The graceful signal never reached the server (or it hasn't exited):
        // force-kill the child we own rather than leave it running after
        // Volt exits.
        self.force_stop()
    }

    fn wait_exited(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(100));
                }
                _ => return false,
            }
        }
    }

    fn force_stop(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_some() {
            return Ok(());
        }
        match self.child.kill() {
            Ok(()) => {
                self.child.wait()?;
                Ok(())
            }
            Err(error) => {
                if self.child.try_wait()?.is_some() {
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("Volt could not stop MySQL while exiting: {error}");
        }
    }
}

fn accepts_connections() -> bool {
    TcpStream::connect_timeout(&ADDRESS, Duration::from_millis(150)).is_ok()
}

#[cfg(test)]
#[path = "mysql_smoke.rs"]
mod smoke;
