use super::{Artifact, InstallError, InstallProgress};
use crate::local::{CREATE_NO_WINDOW, system_directory};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::Duration,
};

#[derive(Default)]
pub struct Downloads(Mutex<DownloadState>);

#[derive(Default)]
struct DownloadState {
    next_id: u32,
    active: Option<(u32, bool)>,
}

impl Downloads {
    fn start(&self) -> Result<Transfer<'_>, InstallError> {
        let mut state = self.0.lock().unwrap();
        if state.active.is_some() {
            return Err("Another download is already in progress.".into());
        }
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        state.active = Some((id, false));
        Ok(Transfer {
            downloads: self,
            id,
        })
    }

    pub fn cancel(&self, id: u32) -> bool {
        let mut state = self.0.lock().unwrap();
        if let Some((active_id, cancelled)) = &mut state.active
            && *active_id == id
        {
            *cancelled = true;
            return true;
        }
        false
    }
}

struct Transfer<'a> {
    downloads: &'a Downloads,
    id: u32,
}

impl Transfer<'_> {
    fn cancelled(&self) -> bool {
        self.downloads.0.lock().unwrap().active == Some((self.id, true))
    }

    // Close the cancellation window atomically before the caller starts verifying.
    fn finish(&self) -> bool {
        let mut state = self.downloads.0.lock().unwrap();
        if state.active.is_some_and(|(id, _)| id == self.id) {
            return state.active.take() == Some((self.id, true));
        }
        false
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

pub(super) fn download(
    url: &str,
    sha256: &str,
    size_bytes: u64,
    path: &Path,
    artifact: Artifact,
    downloads: &Downloads,
    report: &mut impl FnMut(InstallProgress),
) -> Result<(), InstallError> {
    let curl = system_directory()
        .map_err(|error| error.to_string())?
        .join("curl.exe");
    let mut command = Command::new(curl);
    command
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-redirs",
            "5",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "20",
            "--max-time",
            "900",
            "--max-filesize",
            "536870912",
            "--output",
        ])
        .arg(path)
        .arg(url);
    run_transfer(command, path, downloads, |id, downloaded_bytes| {
        report(InstallProgress::Downloading {
            artifact,
            id,
            downloaded_bytes,
            total_bytes: size_bytes,
        });
    })?;
    report(InstallProgress::Verifying { artifact });
    super::verify_hash(path, sha256)?;
    Ok(())
}

fn run_transfer(
    mut command: Command,
    path: &Path,
    downloads: &Downloads,
    mut report: impl FnMut(u32, u64),
) -> Result<(), InstallError> {
    // Write diagnostics to a temporary file so polling never blocks on a full stderr pipe.
    let mut stderr = tempfile::tempfile().map_err(|error| error.to_string())?;
    let stderr_handle = stderr.try_clone().map_err(|error| error.to_string())?;
    let transfer = downloads.start()?;
    report(transfer.id, 0);
    let mut child = command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_handle)
        .spawn()
        .map_err(|error| format!("Could not start Windows curl.exe: {error}"))?;
    let mut last_bytes = 0;
    let result = loop {
        if transfer.cancelled() {
            break Err(InstallError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Err(error) => break Err(format!("Could not wait for Windows curl.exe: {error}").into()),
            Ok(None) => {}
        }
        // Read file size via an open handle; directory metadata can lag behind writes on Windows.
        if let Ok(bytes) = File::open(path)
            .and_then(|file| file.metadata())
            .map(|meta| meta.len())
            && bytes > last_bytes
        {
            last_bytes = bytes;
            report(transfer.id, bytes);
        }
        thread::sleep(Duration::from_millis(100));
    };
    if result.is_err() {
        let _ = child.kill();
        child
            .wait()
            .map_err(|error| format!("Could not stop Windows curl.exe: {error}"))?;
    }
    if transfer.finish() {
        return Err(InstallError::Cancelled);
    }
    let status = result?;
    if !status.success() {
        let mut diagnostics = Vec::new();
        stderr
            .seek(SeekFrom::Start(0))
            .and_then(|_| stderr.take(8192).read_to_end(&mut diagnostics))
            .map_err(|error| error.to_string())?;
        let detail = String::from_utf8_lossy(&diagnostics);
        return Err(if detail.trim().is_empty() {
            format!("Download failed: curl.exe exited with {status}")
        } else {
            format!("Download failed: {}", detail.trim())
        }
        .into());
    }
    let bytes = fs::metadata(path).map_err(|error| error.to_string())?.len();
    if bytes != last_bytes {
        report(transfer.id, bytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn cancellation_is_scoped_to_the_active_transfer() {
        let downloads = Downloads::default();
        let first = downloads.start().unwrap();
        assert!(downloads.cancel(first.id));
        assert!(first.finish());
        let second = downloads.start().unwrap();
        drop(first);
        assert!(!downloads.cancel(second.id.wrapping_sub(1)));
        assert!(!second.finish());
        assert!(!downloads.cancel(second.id));
    }

    #[test]
    fn reports_real_bytes_and_stops_a_stalled_transfer() {
        let downloads = Downloads::default();
        let staging = tempfile::tempdir().unwrap();
        let path = staging.path().join("partial.zip");
        let mut child = Command::new(
            system_directory()
                .unwrap()
                .join("WindowsPowerShell/v1.0/powershell.exe"),
        );
        child.current_dir(staging.path()).args([
            "-NoProfile", "-NonInteractive", "-Command",
            "$f = [IO.File]::Open((Join-Path (Get-Location) 'partial.zip'), 'Create', 'Write', 'ReadWrite'); $f.Write([byte[]](1,2,3), 0, 3); $f.Flush(); Start-Sleep -Seconds 15; $f.Dispose()", 
        ]);
        let start = Instant::now();
        let mut updates = Vec::new();
        let result = run_transfer(child, &path, &downloads, |id, bytes| {
            updates.push(bytes);
            if bytes == 3 {
                assert!(downloads.cancel(id));
            }
        });
        assert!(matches!(result, Err(InstallError::Cancelled)));
        assert_eq!(updates, [0, 3]);
        assert!(start.elapsed() < Duration::from_secs(10));
        staging.close().unwrap();
        assert!(!path.exists());
    }
}
