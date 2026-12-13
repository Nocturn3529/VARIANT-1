import type { WsCommand } from "./protocol";
import {useSyncExternalStore} from "react";
import {detachedChatId} from "./runtime/viewIdentity";
import { createModuleStore } from "./state/createModuleStore";
import { getSessionState } from "./state/sessionStore";
import { activeBrowserDownloads, finalizingBrowserDownloads } from "./workbench/browserDownloads";
import type { AboutState, DoctorFinding, RuntimeApi, RuntimeContext, UpdateState } from "./types";

export type AboutStoreState = AboutState & {
  updatesModalOpen: boolean;
  updateLogs: string[];
};

export const UPDATE_LOG_LIMIT = 120;

const store = createModuleStore<AboutStoreState>({
  initialState: {
    connected: false,
    version: "",
    packaged: false,
    updateLabel: "Development build",
    updateChecking: false,
    updateCheckComplete: false,
    update: null,
    updatesModalOpen: false,
    updateLogs: [],
    paths: {},
    health: {
      backend: "Waiting",
      backendDetail: "Local backend",
      model: "Waiting",
      modelDetail: "No model selected",
      sessionContext: "Waiting",
      sessionContextDetail: "On-demand session history",
      scheduler: "Waiting",
      schedulerDetail: "0 scheduled tasks",
    },
    findings: null,
  },
});

let updateApi: RuntimeApi | null = null;
let stopUpdateFeed: (() => void) | null = null;

export function setAboutContext(next: RuntimeContext) {
  store.setContext(next);
  const api = next.api || null;
  if (api === updateApi) return;
  stopUpdateFeed?.();
  updateApi = api;
  stopUpdateFeed = api?.onUpdateState?.(applyUpdate) || null;
  void api?.getUpdateState?.().then(state => { if (state) applyUpdate(state); }).catch(() => {});
}

export function updateLabelFor(update: UpdateState | null, packaged: boolean): string {
  if (!update) return packaged ? "Installed build" : "Development build";
  switch (update.status) {
    case "unavailable":
      return update.reason === "dev_mode" ? "Development build"
        : update.reason === "unconfigured" ? "Update feed not configured" : "Updates unavailable";
    case "checking": return "Checking for updates…";
    case "up-to-date": return "Up to date";
    case "available": return `Update ${update.version} available`;
    case "downloading": return `Downloading ${update.version} · ${Math.round(update.percent)}%`;
    case "downloaded": return `Update ${update.version} ready to install`;
    case "installing": return "Restarting to install…";
    case "error": return "Update check failed";
    default: return packaged ? "Installed build" : "Development build";
  }
}

function logStamp(at = new Date()): string {
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(at.getHours())}:${pad(at.getMinutes())}:${pad(at.getSeconds())}`;
}

export function updateLogLine(previous: UpdateState | null, next: UpdateState): string {
  const same = previous?.status === next.status && previous?.version === next.version;
  switch (next.status) {
    case "checking": return same ? "" : "Checking for updates";
    case "up-to-date": return same ? "" : `Up to date (${next.currentVersion || "current build"})`;
    case "available":
      return same && previous?.installMode === next.installMode ? ""
        : `Update ${next.version} available · ${next.installMode === "in-app" ? "in-app download" : "manual install from the release page"}`;
    case "downloading": {
      const quarter = Math.floor(Math.max(0, Math.min(100, next.percent)) / 25);
      if (!same) return `Downloading ${next.version}${next.percent ? ` · ${Math.round(next.percent)}%` : ""}`;
      return previous && quarter > Math.floor(previous.percent / 25) ? `Downloading ${next.version} · ${quarter * 25}%` : "";
    }
    case "downloaded":
      return same && previous?.error === next.error ? ""
        : next.error ? `Install failed: ${next.error}` : `Update ${next.version} downloaded · ready to install`;
    case "installing": return same ? "" : "Restarting to install";
    case "error": return same && previous?.error === next.error ? "" : `Update error: ${next.error || "the check did not finish"}`;
    case "unavailable": return same && previous?.reason === next.reason ? "" : `Updates unavailable (${next.reason || "unknown reason"})`;
    default: return "";
  }
}

function withLogLine(logs: string[], line: string): string[] {
  return line ? [...logs, `[${logStamp()}] ${line}`].slice(-UPDATE_LOG_LIMIT) : logs;
}

function applyUpdate(update: UpdateState) {
  const current = store.getState();
  store.setState({update, updateLabel: updateLabelFor(update, current.packaged),
    updateChecking: update.status === "checking", updateCheckComplete: update.status !== "idle",
    updateLogs: withLogLine(current.updateLogs, updateLogLine(current.update, update))});
}

export function openUpdatesModal() {
  if (detachedChatId()) {
    const handoff = store.getContext()?.api?.openDeckUpdates;
    if (!handoff) { notifyAbout("Software updates are available in the main window."); return; }
    void handoff().then(result => {
      if (!result?.ok) notifyAbout("Could not open software updates in the main window.");
    }).catch(() => notifyAbout("Could not open software updates in the main window."));
    return;
  }
  const {update, updateChecking} = store.getState();
  store.setState({updatesModalOpen: true});
  if (!store.getState().version) void loadAboutInfo();
  if ((!update || update.status === "idle") && !updateChecking && store.getContext()?.api?.checkForUpdates) void checkForUpdates();
}

export function closeUpdatesModal() {
  if (store.getState().update?.status === "installing") return;
  store.setState({updatesModalOpen: false});
}

export async function downloadUpdate() {
  const result = await store.getContext()?.api?.downloadUpdate?.();
  if (result && !result.ok && result.reason !== "cancelled") notifyAbout("The update could not be downloaded");
}

export function cancelUpdateDownload() {
  void store.getContext()?.api?.cancelUpdateDownload?.();
}

export function openUpdateRelease() {
  void store.getContext()?.api?.openUpdateRelease?.();
}

export function restartInterruptions(): string {
  const tasks = getSessionState().workingSessionIds.length;
  const verifying = finalizingBrowserDownloads();
  const downloads = activeBrowserDownloads() - verifying;
  return [
    tasks ? `${tasks} running ${tasks === 1 ? "task" : "tasks"} will stop` : "",
    downloads ? `${downloads} browser ${downloads === 1 ? "download" : "downloads"} will be cancelled` : "",
    verifying ? `restart will wait for ${verifying} browser ${verifying === 1 ? "download" : "downloads"} to finish verification` : "",
  ].filter(Boolean).join(" and ");
}

export async function installUpdate() {
  const interrupted = restartInterruptions();
  if (interrupted && !window.confirm(`Restart VARIANT-1 to install the update? ${interrupted[0].toUpperCase()}${interrupted.slice(1)}.`)) return;
  const result = await store.getContext()?.api?.installUpdate?.();
  if (result && !result.ok && result.reason !== "cancelled") notifyAbout(result.error || "The update is not ready to install");
}

export function setAboutConnection(status: string) {
  const open = status === "connected";
  const state = store.getState();
  store.setState({connected: open, health: {...state.health, backend: open ? "Connected" : "Offline",
    backendDetail: open ? "Authenticated local WebSocket" : "Backend connection unavailable"}});
}

export function sendAbout(payload: WsCommand) {
  return store.send(payload);
}

export function notifyAbout(message: string) {
  store.getContext()?.notify(message);
}

function applyHealthFromConfig(message: Record<string, unknown>) {
  const state = store.getState();
  const type = String(message.type || "");
  const work = (message.work || {}) as Record<string, unknown>;
  const modelReady = message.model_ready != null
    ? !!message.model_ready
    : type === "hello"
      ? !!message.engine_ready
      : message.ready != null
      ? !!message.ready
      : state.health.model === "Ready";
  const model = String(
    message.mode === "cloud"
      ? message.cloud_model || message.model || "Cloud model"
      : message.model || state.health.modelDetail,
  );
  const contextKnown = "session_context" in message;
  const workKnown = message.work != null && typeof message.work === "object";
  store.setState({
    connected: true,
    health: {
      backend: "Connected",
      backendDetail: "Authenticated local WebSocket",
      model: modelReady ? "Ready" : "Not ready",
      modelDetail: model,
      sessionContext: contextKnown ? (message.session_context ? "Healthy" : "Unavailable") : state.health.sessionContext,
      sessionContextDetail: contextKnown
        ? "On-demand session history"
        : state.health.sessionContextDetail,
      scheduler: workKnown
        ? (work.scheduler_running ? "Running" : "Stopped")
        : state.health.scheduler,
      schedulerDetail: workKnown
        ? `${Number(work.active_jobs || 0)} active jobs`
        : state.health.schedulerDetail,
    },
  });
}

export function ingestAbout(message: Record<string, unknown>) {
  const type = String(message.type || "");
  if (type === "config" || type === "engine" || type === "hello") {
    applyHealthFromConfig(message);
    return;
  }
  if (type === "doctor:result") {
    const findings = Array.isArray(message.findings)
      ? (message.findings as DoctorFinding[])
      : [];
    store.setState({findings});
    notifyAbout(message.summary === "ok" ? "Health check passed" : "Health check complete");
  }
}

export async function loadAboutInfo() {
  try {
    const priorUpdate = store.getState().update;
    const info = await store.getContext()?.api?.getAppInfo?.();
    if (!info) return;
    const current = store.getState();
    store.setState({
      version: String(info.version || ""),
      packaged: !!info.packaged,
      updateLabel: current.updateChecking || current.updateCheckComplete
        ? current.updateLabel
        : info.packaged ? "Installed build" : "Development build",
      paths: {...(info.paths || {})},
    });
    if (info.update && current.update === priorUpdate) applyUpdate(info.update);
  } catch {
  }
}

export function refreshAbout() {
  sendAbout({type: "config:get"});
  void loadAboutInfo();
}

export async function checkForUpdates() {
  store.setState({updateChecking: true, updateLabel: "Checking…"});
  try {
    const result = await store.getContext()?.api?.checkForUpdates?.();
    if (result?.state) {
      applyUpdate(result.state);
      return;
    }
    if (!result) {
      store.setState({updateChecking: false, updateCheckComplete: true,
        updateLabel: "Update check unavailable"});
      return;
    }
    let label = "Update check unavailable";
    if (result.ok) {
      label = result.available && result.version
        ? `Update ${result.version} available`
        : "Up to date";
    }
    else if (result.reason === "dev_mode") label = "Development build";
    else if (result.reason === "unconfigured") label = "Update feed not configured";
    store.setState(prev => ({...prev, updateLabel: label, updateChecking: false, updateCheckComplete: true,
      updateLogs: withLogLine(prev.updateLogs, label)}));
  } catch {
    store.setState(prev => ({...prev, updateLabel: "Update check unavailable", updateChecking: false,
      updateCheckComplete: true, updateLogs: withLogLine(prev.updateLogs, "Update check unavailable")}));
  }
}

export async function openAboutPath(key: string) {
  const result = await store.getContext()?.api?.openAppPath?.(key);
  if (!result?.ok) notifyAbout(result?.reason || "Could not open path");
}

export function runHealthCheck() {
  const sent=store.getState().connected && sendAbout({type: "doctor:run"});
  notifyAbout(sent ? "Running health checks…" : "Could not start the health check. Reconnect and try again.");
}

export function useAboutState() {
  return store.useStore();
}

const modalOpen = () => store.getState().updatesModalOpen;
export function useUpdatesModalOpen() {
  return useSyncExternalStore(store.subscribe, modalOpen, modalOpen);
}
