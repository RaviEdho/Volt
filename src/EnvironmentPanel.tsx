import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { type CSSProperties, type ReactNode, useCallback, useEffect, useState } from "react";
import Icon from "./Icon";

export type RuntimeId = "php" | "apache" | "mysql" | "composer";
export type ManagedFolders = Partial<Record<RuntimeId, string>>;

type RuntimeEntry = {
  id: string;
  label: string;
  version: string;
  folder: string;
};
type Runtime = {
  id: RuntimeId;
  folder: string;
  downloads: { version: string; sizeBytes: number }[];
  entries: RuntimeEntry[];
  activeId: string | null;
  activeFolder: string | null;
  phpCliConfigured: boolean;
};
type Status = {
  runtimes: Runtime[];
  pathEnabled: boolean;
  pathError: string | null;
  composerLauncher: string | null;
  composerError: string | null;
};
type RunAction = (message: string, action: () => Promise<Status | void>) => Promise<void>;
type RunInstall = (args: { component: RuntimeId; version: string | null; source: string | null }) => Promise<Status | void>;
type Artifact = "runtime" | "composer";
type Transfer = { phase: "downloading"; artifact: Artifact; id: number; downloadedBytes: number; totalBytes: number };
type InstallProgress =
  | Transfer
  | { phase: "verifying"; artifact: Artifact }
  | { phase: "installing" };

const runtimeIds: RuntimeId[] = ["apache", "php", "mysql", "composer"];
const runtimeInfo = {
  apache: { name: "Apache", icon: "server", endpoint: "127.0.0.1:8080" },
  php: { name: "PHP", icon: "code", endpoint: null },
  mysql: { name: "MySQL", icon: "database", endpoint: "127.0.0.1:3307" },
  composer: { name: "Composer", icon: "terminal", endpoint: null },
} as const;
const desktop = isTauri();
const versionLabel = (id: string) => id === "legacy" ? "Existing install" : id;
const megabytes = new Intl.NumberFormat(undefined, { style: "unit", unit: "megabyte", maximumFractionDigits: 1 });
const downloadSize = (bytes: number) => megabytes.format(bytes / 1_000_000);

function DownloadProgress({ label, transfer }: { label: string; transfer: Transfer }) {
  const { downloadedBytes, totalBytes } = transfer;
  const percent = Math.min(downloadedBytes / totalBytes * 100, 100);
  const size = `${downloadSize(downloadedBytes)} / ${downloadSize(totalBytes)}`;
  return (
    <div className="download-progress">
      <div className="download-track" role="progressbar" aria-label={label} aria-valuenow={Math.floor(percent)} aria-valuetext={size}>
        <div className="download-fill" style={{ "--download-width": `${percent}%` } as CSSProperties} />
      </div>
      <span aria-hidden="true">{size} · {Math.floor(percent)}%</span>
    </div>
  );
}

function RuntimeCard({ id, runtime, locked, busy, run, install, phpAvailable, composerLauncher, action, children }: {
  id: RuntimeId;
  runtime?: Runtime;
  locked: boolean;
  busy: boolean;
  run: RunAction;
  install: RunInstall;
  phpAvailable: boolean;
  composerLauncher?: string | null;
  action?: ReactNode;
  children?: ReactNode;
}) {
  const [selectedDownload, setSelectedDownload] = useState("");
  const { name, icon, endpoint } = runtimeInfo[id];
  const installedVersions = new Set((runtime?.entries ?? []).map(e => e.version));
  const available = runtime?.downloads.filter(({ version }) => !installedVersions.has(version)) ?? [];
  const download = available.find(({ version }) => version === selectedDownload) ?? available[0];
  const active = runtime?.activeId;
  const composer = id === "composer";

  const importRuntime = (directory = false) => run(`Importing ${name}…`, async () => {
    const source = await open(composer
      ? { title: "Select a Composer PHAR", filters: [{ name: "PHP archives", extensions: ["phar"] }] }
      : directory
        ? { title: `Select the extracted ${name} folder`, directory: true }
        : { title: `Select a ${name} ZIP`, filters: [{ name: "ZIP archives", extensions: ["zip"] }] });
    if (source === null) return;
    return install({ component: id, version: null, source });
  });

  return (
    <section className="runtime-card" aria-labelledby={`runtime-${id}`}>
      <div className="runtime-identity">
        <span className="runtime-icon"><Icon name={icon} /></span>
        <div>
          <h3 id={`runtime-${id}`}>{name}</h3>
          {endpoint ? <code className="endpoint">{endpoint}</code> : <span className="muted">{composer ? "CLI tool · uses active PHP" : "Apache module"}</span>}
        </div>
      </div>
      <label className="runtime-version" title={locked ? `Stop ${id === "mysql" ? "MySQL" : "Apache"} to switch versions.` : undefined}>
        <span>Active version</span>
        <select
          className="version-select"
          aria-label={`Active ${name} version`}
          aria-describedby={locked ? `runtime-${id}-locked` : undefined}
          value={active ?? ""}
          disabled={busy || locked || !runtime?.entries.length}
          onChange={event => {
            const version = event.target.value;
            void run(`Switching ${name}…`, () => invoke<Status>("select_runtime", { component: id, version }));
          }}
        >
          {!active && <option value="">{composerLauncher ? "PHP-bundled copy" : runtime ? "Not installed" : "—"}</option>}
          {active && !runtime?.entries.some(e => e.id === active) && <option value={active} disabled>{versionLabel(active)} (missing)</option>}
          {runtime?.entries.map(e => <option key={e.id} value={e.id}>{e.id === e.version ? e.version : `${e.version} (${e.id})`}</option>)}
        </select>
      </label>
      {locked && <span className="sr-only" id={`runtime-${id}-locked`}>Stop {id === "mysql" ? "MySQL" : "Apache"} to switch versions.</span>}
      {children}
      {runtime && (
        <div className="runtime-tools">
          <details className="disclosure runtime-install">
            <summary>Install / import</summary>
            <div className="disclosure-body">
              {download && (
                <div className="actions">
                  <select className="version-select" aria-label={`${name} version to download`} value={download.version} disabled={busy} onChange={event => setSelectedDownload(event.target.value)}>
                    {available.map(({ version, sizeBytes }) => (
                      <option key={version} value={version}>{version} · {downloadSize(sizeBytes)}</option>
                    ))}
                  </select>
                  <button type="button" disabled={busy} onClick={() => void run(
                    `Downloading ${name} ${download.version}…`,
                    () => install({ component: id, version: download.version, source: null }),
                  )}>{composer ? "Download PHAR" : "Download ZIP"}</button>
                </div>
              )}
              <div className="actions">
                <button type="button" disabled={busy || (composer && !phpAvailable)} onClick={() => void importRuntime()}>{composer ? "Import PHAR…" : "Import ZIP…"}</button>
                {!composer && <button type="button" disabled={busy} onClick={() => void importRuntime(true)}>Import folder…</button>}
              </div>
              {composer && !phpAvailable && <p className="note">Select an installed PHP version to import or run Composer.</p>}
              {id === "php" && runtime.activeFolder && !runtime.phpCliConfigured && (
                <div className="actions">
                  <button type="button" disabled={busy} onClick={() => void run(
                    "Configuring PHP CLI…",
                    () => invoke<Status>("configure_php_cli"),
                  )}>Set up PHP CLI</button>
                  <span className="note">Enable Laravel and database extensions for command-line PHP.</span>
                </div>
              )}
              <p className="note">{composer ? "Only import Composer 1 or 2 releases you trust. Volt runs the PHAR with PHP to check the version." : "Only import binaries you trust. Volt runs them to check the version. PHP 7/8 TS, MySQL 5.7/8.0/8.4, MariaDB 10.x and Apache 2.4 are supported."}</p>
              <dl className="metadata">
                <div>
                  <dt>{runtime.activeFolder ? "Install path" : "Runtime folder"}</dt>
                  <dd><code>{runtime.activeFolder ?? runtime.folder}</code></dd>
                </div>
                {composerLauncher && <div>
                  <dt>Launcher</dt>
                  <dd><code>{composerLauncher}</code></dd>
                </div>}
              </dl>
            </div>
          </details>
          {action}
        </div>
      )}
    </section>
  );
}

export default function EnvironmentPanel({ onChange, apacheRunning, mysqlRunning, apacheControls, mysqlControls, apacheAction }: {
  onChange: (folders: ManagedFolders) => void;
  apacheRunning: boolean;
  mysqlRunning: boolean;
  apacheControls: ReactNode;
  mysqlControls: ReactNode;
  apacheAction: ReactNode;
}) {
  const [status, setStatus] = useState<Status | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [progress, setProgress] = useState<InstallProgress | null>(null);
  const [cancelingId, setCancelingId] = useState<number | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const update = useCallback((next: Status) => {
    setStatus(next);
    const folders: ManagedFolders = {};
    for (const runtime of next.runtimes) if (runtime.activeFolder) folders[runtime.id] = runtime.activeFolder;
    onChange(folders);
  }, [onChange]);

  useEffect(() => {
    if (!desktop) return;
    let active = true;
    void invoke<Status>("environment_status").then(next => { if (active) update(next); })
      .catch(error => { if (active) setError(String(error)); });
    return () => { active = false; };
  }, [update]);

  const run: RunAction = async (message, action) => {
    setBusy(message);
    setNotice(null);
    setError(null);
    try {
      const next = await action();
      if (next) update(next);
    } catch (error) {
      setError(String(error));
    } finally {
      setProgress(null);
      setCancelingId(null);
      setBusy(null);
    }
  };

  const install: RunInstall = async args => {
    const onProgress = new Channel<InstallProgress>(setProgress);
    try {
      const next = await invoke<Status | null>("install_runtime", { ...args, onProgress });
      if (next) return next;
      setNotice("Download canceled.");
    } finally {
      // Ignore delayed updates once the command has settled.
      onProgress.onmessage = () => {};
    }
  };

  const cancelDownload = async (id: number) => {
    setCancelingId(id);
    try {
      if (await invoke<boolean>("cancel_download", { id })) return;
    } catch (error) {
      setError(String(error));
    }
    setCancelingId(previous => previous === id ? null : previous);
  };

  const phpAvailable = !!status?.runtimes.find(runtime => runtime.id === "php")?.activeFolder;
  const transfer = progress?.phase === "downloading" ? progress : null;
  const canceling = transfer !== null && cancelingId === transfer.id;
  const message = progress?.phase === "verifying"
    ? (progress.artifact === "composer" ? "Verifying Composer checksum…" : "Verifying ZIP checksum…")
    : progress?.phase === "installing" ? "Installing files…"
    : transfer?.artifact === "composer" ? "Downloading Composer…"
    : busy ?? "Loading runtimes…";

  return (
    <section aria-labelledby="environment-heading">
      <div className="section-heading">
        <h2 id="environment-heading">Environment</h2>
        <div className="actions">
          <button type="button" disabled={!desktop || !!busy} onClick={() => void run("Opening runtimes…", () => invoke<void>("open_runtime_folder"))}>
            <Icon name="folder" /> Open runtimes
          </button>
          <button
            className="path-button"
            type="button"
            aria-pressed={status?.pathEnabled ?? false}
            aria-describedby="path-hint"
            title="Add active versions to your user PATH. Applies to new terminals."
            disabled={!status || !!busy}
            onClick={() => {
              const enabled = !status?.pathEnabled;
              void run("Updating user PATH…", () => invoke<Status>("set_environment_path", { enabled }));
            }}
          >
            User PATH {status && <span aria-hidden="true">{status.pathEnabled ? "On" : "Off"}</span>}
          </button>
          <span className="sr-only" id="path-hint">Add active versions to your user PATH. Applies to new terminals.</span>
          <button type="button" disabled={!desktop || !!busy} onClick={() => void run("Scanning runtimes…", () => invoke<Status>("environment_status"))}>
            <Icon name="refresh" /> Rescan
          </button>
        </div>
      </div>
      {(busy || (desktop && !status && !error)) && (
        <div className="notice">
          <div className="download-heading">
            <p role="status">{canceling ? "Canceling download…" : message}</p>
            {transfer && <button type="button" disabled={canceling} onClick={() => void cancelDownload(transfer.id)}>Cancel download</button>}
          </div>
          {transfer && <DownloadProgress key={transfer.id} label={message} transfer={transfer} />}
        </div>
      )}
      {notice && <p className="notice" role="status">{notice}</p>}
      {(error ?? status?.pathError) && <p className="notice error" role="alert">{error ?? status?.pathError}</p>}
      {status?.composerError && <p className="notice error" role="alert">{status.composerError}</p>}
      <div className="panel">
        {runtimeIds.map(id => (
          <RuntimeCard
            key={id}
            id={id}
            runtime={status?.runtimes.find(runtime => runtime.id === id)}
            locked={id === "mysql" ? mysqlRunning : id !== "composer" && apacheRunning}
            busy={!!busy}
            run={run}
            install={install}
            phpAvailable={phpAvailable}
            composerLauncher={id === "composer" ? status?.composerLauncher : null}
            action={id === "apache" ? apacheAction : null}
          >
            {id === "apache" ? apacheControls : id === "mysql" ? mysqlControls : null}
          </RuntimeCard>
        ))}
      </div>
    </section>
  );
}
