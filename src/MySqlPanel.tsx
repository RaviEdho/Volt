import { invoke, isTauri } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import ServiceSwitch from "./ServiceSwitch";

type Status = {
  running: boolean;
  ready: boolean;
  error: string | null;
  logs: string;
  dataDir: string;
  rootPassword: string | null;
  rootPasswordMissing: boolean;
};

type Started = { status: Status; temporaryPassword: string | null };
const desktop = isTauri();

export default function MySqlPanel({ installed, onRunningChange }: {
  installed: boolean;
  onRunningChange: (running: boolean) => void;
}) {
  const [status, setStatus] = useState<Status | null>(null);
  const [busy, setBusy] = useState<"start" | "stop" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [password, setPassword] = useState<{ value: string; dataDir: string } | null>(null);
  const [showPassword, setShowPassword] = useState(false);
  const [confirmReset, setConfirmReset] = useState(false);
  const [resetting, setResetting] = useState(false);

  useEffect(() => {
    if (!desktop || busy) return;
    let active = true;
    let checking = false;
    async function refresh() {
      if (checking) return;
      checking = true;
      try {
        const next = await invoke<Status>("mysql_status");
        if (active) {
          setStatus(next);
          if (next.rootPassword) { const rootPassword = next.rootPassword; setPassword(previous => previous?.value === rootPassword && previous.dataDir === next.dataDir ? previous : { value: rootPassword, dataDir: next.dataDir }); }
          else if (!next.rootPasswordMissing) setPassword(previous => previous?.dataDir === next.dataDir ? previous : null);
          else setPassword({ value: "", dataDir: next.dataDir });
        }
      } catch (error) {
        if (active) setError(String(error));
      } finally {
        checking = false;
      }
    }
    void refresh();
    const timer = window.setInterval(refresh, 2000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [busy]);

  async function resetPassword() {
    setResetting(true);
    setError(null);
    try {
      const next = await invoke<Started>("reset_mysql_password");
      setStatus(next.status);
      if (next.temporaryPassword) {
        setPassword({ value: next.temporaryPassword, dataDir: next.status.dataDir });
        setShowPassword(false);
      } else if (next.status.rootPassword) {
        setPassword({ value: next.status.rootPassword, dataDir: next.status.dataDir });
      }
      setConfirmReset(false);
    } catch (error) {
      setError(String(error));
      setConfirmReset(false);
    } finally {
      setResetting(false);
    }
  }

  async function act(action: "start" | "stop") {
    setBusy(action);
    setError(null);
    try {
      if (action === "start") {
        const next = await invoke<Started>("start_mysql");
        setStatus(next.status);
        if (next.temporaryPassword) { setPassword({ value: next.temporaryPassword, dataDir: next.status.dataDir }); setShowPassword(false); }
        else if (next.status.rootPassword) setPassword({ value: next.status.rootPassword, dataDir: next.status.dataDir });
        else if (next.status.rootPassword) setPassword({ value: next.status.rootPassword, dataDir: next.status.dataDir });
        else if (next.status.ready && next.status.rootPasswordMissing) setPassword({ value: "", dataDir: next.status.dataDir });
        else if (next.status.ready) setPassword(previous => previous?.dataDir === next.status.dataDir ? previous : null);
      } else {
        setStatus(await invoke<Status>("stop_mysql"));
      }
    } catch (error) {
      setError(String(error));
    } finally {
      setBusy(null);
    }
  }

  const running = status?.running ?? false;
  useEffect(() => { onRunningChange(running || !!busy); }, [busy, running, onRunningChange]);
  const message = busy ? null : error ?? status?.error;
  const label = busy === "start" ? "Starting…"
    : busy === "stop" ? "Stopping…"
    : status?.ready ? "Running"
    : running ? "Not ready"
    : message ? "Error"
    : !desktop ? "Unavailable"
    : !status ? "Checking…"
    : "Stopped";
  const tone = busy ? "busy" : status?.ready ? "ready" : running || message ? "warning" : "neutral";

  return (
    <>
      <ServiceSwitch
        label="MySQL server"
        status={label}
        tone={tone}
        running={running}
        disabled={!desktop || !status || !!busy || (!running && !installed)}
        onChange={enabled => void act(enabled ? "start" : "stop")}
      />
      {message && <p className="notice error" role="alert">{message}</p>}
      {password && (
        <details className="disclosure credential">
          <summary>Saved root password</summary>
          <div className="disclosure-body">
            {password.value ? (<>
              <label>Root password
                <span className="password-row">
                  <input className="mono" value={password.value} readOnly autoComplete="off" spellCheck={false} type={showPassword ? "text" : "password"} onFocus={event => event.target.select()} />
                  <button type="button" aria-pressed={showPassword} onClick={() => setShowPassword(previous => !previous)}>{showPassword ? "Hide" : "Show"}</button>
                </span>
              </label>
              <dl className="metadata"><div><dt>Data folder</dt><dd><code>{password.dataDir}</code></dd></div></dl>
              <p className="note">Saved in Volt for this MySQL data folder. Change it on first login; the saved copy stays available here.</p>
              {confirmReset ? (
                <div className="reset-confirm">
                  <p className="notice error">Resetting will stop MySQL, generate a new temporary root password, and start MySQL again. The previous password will no longer work.</p>
                  <div className="actions">
                    <button type="button" disabled={resetting} onClick={() => void resetPassword()}>{resetting ? "Resetting…" : "Confirm reset"}</button>
                    <button type="button" disabled={resetting} onClick={() => setConfirmReset(false)}>Cancel</button>
                  </div>
                </div>
              ) : (
                <div className="actions"><button type="button" disabled={resetting} onClick={() => setConfirmReset(true)}>Reset password</button></div>
              )}
            </>) : (<>
              <p className="notice error" role="alert">Volt’s saved root password for this data folder is missing. MySQL was not reset. If the temporary password was already changed, use the current root password. Otherwise, use a password reset.</p>
              <dl className="metadata"><div><dt>Data folder</dt><dd><code>{password.dataDir}</code></dd></div></dl>
              {confirmReset ? (
                <div className="reset-confirm">
                  <p className="notice error">Resetting will stop MySQL, generate a new temporary root password, and start MySQL again. The previous password will no longer work.</p>
                  <div className="actions">
                    <button type="button" disabled={resetting} onClick={() => void resetPassword()}>{resetting ? "Resetting…" : "Confirm reset"}</button>
                    <button type="button" disabled={resetting} onClick={() => setConfirmReset(false)}>Cancel</button>
                  </div>
                </div>
              ) : (
                <div className="actions"><button type="button" disabled={resetting} onClick={() => setConfirmReset(true)}>Reset password</button></div>
              )}
            </>)}
          </div>
        </details>
      )}
      {installed && status?.dataDir && (
        <details className="disclosure">
          <summary>Data folder</summary>
          <div className="disclosure-body"><code className="data-path">{status.dataDir}</code></div>
        </details>
      )}
      {status?.logs && <details className="disclosure" open={!!status.error}>
        <summary>MySQL logs</summary>
        <div className="disclosure-body"><pre>{status.logs}</pre></div>
      </details>}
    </>
  );
}
