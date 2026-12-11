import {useEffect} from "react";
import {Button} from "./ui/Button";
import {refreshDesktopStatus, requestDesktopPermissions, useDesktopStatus, type DesktopStatus, type LinuxWindowBackend} from "./desktopStore";

const STATE_LABEL: Record<DesktopStatus["driver"]["state"], string> = {
  running: "Running",
  stopped: "Ready",
  error: "Needs attention",
  unavailable: "Unavailable",
  waiting_permissions: "Waiting for permission",
};

const LINUX_WINDOW_BACKENDS: Record<LinuxWindowBackend, {label: string; note: string}> = {
  wayland: {
    label: "Native Wayland",
    note: "Native Wayland control requires a window the backend can identify. Screen capture and input depend on the target app and compositor. If your app is missing, try opening it in an X11 session.",
  },
  xwayland: {
    label: "XWayland",
    note: "XWayland exposes only X11 windows. If your target app is missing, reopen it with its X11 backend or sign in to an X11 session.",
  },
  x11: {
    label: "X11",
    note: "The X11 backend targets X11 windows it can identify. Screen capture and input depend on the target app and its permissions.",
  },
  unavailable: {
    label: "Display unavailable",
    note: "The backend has no usable display connection. Start VARIANT-1 from a supported graphical session, then refresh.",
  },
};

function grant(value: boolean | null): string {
  return value === true ? "Allowed" : value === false ? "Not allowed" : "Checked when CuaDriver first starts";
}

function PlatformNotes({status}: {status: DesktopStatus}) {
  if (status.platform === "darwin") {
    return <p className="platform-note">VARIANT-1 controls apps through CuaDriver. Allow CuaDriver under System Settings › Privacy &amp; Security › Accessibility and Screen Recording. The permissions belong to CuaDriver, so they stay in place when VARIANT-1 updates.</p>;
  }
  if (status.platform === "linux") {
    const session = status.sessionType === "wayland" ? "Wayland session" : status.sessionType === "x11" ? "X11 session" : "Linux session";
    let note = "The backend has not reported which apps it can control.";
    if (!status.driver.available) note = "The backend needs CuaDriver to check window access.";
    else if (status.windowBackend) note = LINUX_WINDOW_BACKENDS[status.windowBackend].note;
    return <p className="platform-note">{session}{status.desktop ? ` (${status.desktop})` : ""}. {note}</p>;
  }
  return <p className="platform-note">VARIANT-1 controls apps through CuaDriver. Windows doesn't let a normal app control windows running as administrator, so elevated apps can't be controlled.</p>;
}

export function DesktopSettings() {
  const {connected, status, pending, requesting, error} = useDesktopStatus();
  const waiting = status?.driver.state === "waiting_permissions";

  useEffect(() => { if (connected) refreshDesktopStatus(); }, [connected]);
  useEffect(() => {
    if (!waiting || !connected) return;
    const id = setInterval(() => refreshDesktopStatus(), 2000);
    return () => clearInterval(id);
  }, [waiting, connected]);

  const permissions = status?.permissions;
  const missing = !!permissions && (permissions.accessibility !== true || permissions.screenRecording !== true);
  const driverReady = status?.driver.state === "running" || status?.driver.state === "stopped";
  const showWindowBackend = status?.platform === "linux" && status.driver.available && driverReady;
  let badge = connected ? "Checking" : "Offline";
  if (showWindowBackend) badge = status.windowBackend ? LINUX_WINDOW_BACKENDS[status.windowBackend].label : "Window access unknown";
  else if (status) badge = STATE_LABEL[status.driver.state];
  return <section className="about-card desktop-card deck-instrument">
    <header className="deck-instrument__header">
      <div>
        <span className="deck-instrument__eyebrow">DESKTOP CONTROL</span>
        <h3 className="deck-instrument__title">CuaDriver</h3>
      </div>
      <span className={driverReady && !showWindowBackend ? "platform-badge platform-badge--ready" : "platform-badge"}>
        {badge}
      </span>
    </header>
    {status ? <>
      <PlatformNotes status={status}/>
      <div className="deck-data-list">
        <div className="deck-data-row"><span><strong>Driver</strong><small>{`CuaDriver ${status.driver.version}`.trim()}</small></span><em>{STATE_LABEL[status.driver.state]}</em></div>
        {status.driver.error ? <div className="deck-data-row"><span><strong>Last problem</strong><small>{status.driver.error}</small></span></div> : null}
        {status.platform === "darwin" ? <>
          <div className="deck-data-row"><span><strong>Accessibility</strong><small>Lets CuaDriver click and type in other apps.</small></span><em>{grant(permissions?.accessibility ?? null)}</em></div>
          <div className="deck-data-row"><span><strong>Screen Recording</strong><small>Lets CuaDriver see other apps' windows.</small></span><em>{grant(permissions?.screenRecording ?? null)}</em></div>
        </> : null}
      </div>
    </> : null}
    {error ? <p className="runtime-error" role="alert">{error}</p> : null}
    <div className="desktop-card__actions">
      {status?.canRequestPermissions && (missing || waiting) ? <Button tone="primary" disabled={!connected || !!pending || waiting} onClick={requestDesktopPermissions}>
        {waiting ? "Waiting for your answer in macOS…" : requesting ? "Asking macOS…" : "Allow CuaDriver"}
      </Button> : null}
      <Button tone="quiet" disabled={!connected || !!pending} onClick={refreshDesktopStatus}>{pending && !requesting ? "Checking…" : "Refresh"}</Button>
    </div>
  </section>;
}
