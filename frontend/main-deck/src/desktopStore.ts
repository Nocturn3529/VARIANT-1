import type {DesktopPermissionOnboarding, RuntimeContext} from "./types";
import {createModuleStore} from "./state/createModuleStore";
import {asRecord, createRequestIdFactory} from "./state/storePrimitives";

export type DesktopDriverState = "running" | "stopped" | "error" | "unavailable" | "waiting_permissions";
const WINDOW_BACKENDS = ["wayland", "xwayland", "x11", "unavailable"] as const;
export type LinuxWindowBackend = typeof WINDOW_BACKENDS[number];

export type DesktopStatus = Readonly<{
  platform: string;
  driver: Readonly<{available: boolean; version: string; state: DesktopDriverState; error: string}>;
  canRequestPermissions: boolean;
  permissions: Readonly<{accessibility: boolean | null; screenRecording: boolean | null}> | null;
  sessionType: "wayland" | "x11" | null;
  windowBackend: LinuxWindowBackend | null;
  desktop: string | null;
}>;

type State = Readonly<{
  connected: boolean;
  status: DesktopStatus | null;
  pending: string;
  requesting: boolean;
  error: string;
}>;

const store = createModuleStore<State>({
  initialState: {connected: false, status: null, pending: "", requesting: false, error: ""},
  applyConnection: (state, connected) => ({...state, connected, status: connected ? state.status : null}),
});
const nextId = createRequestIdFactory("desktop-ui");
const STATES: readonly DesktopDriverState[] = ["running", "stopped", "error", "unavailable", "waiting_permissions"];
let timer: ReturnType<typeof setTimeout> | undefined;
let pendingOnboarding: DesktopPermissionOnboarding | undefined;

export const useDesktopStatus = store.useStore;
export const getDesktopStatus = store.getState;
export const setDesktopContext = (context: RuntimeContext) => store.setContext(context);

function finish(error = ""): void {
  clearTimeout(timer); timer = undefined;
  pendingOnboarding = undefined;
  store.setState({pending: "", requesting: false, error});
}

export function setDesktopConnection(status: string): void {
  const connected = status === "connected";
  const wasConnected = store.getState().connected;
  store.setConnected(connected);
  if (!connected && store.getState().pending) finish("Connection interrupted.");
  const context = store.getContext();
  const onboarding = context?.api?.desktopPermissionOnboarding;
  if (connected && !wasConnected && context?.isOpen?.() && onboarding?.pending()) request("desktop:status", onboarding);
}

function request(type: "desktop:status" | "desktop:permissions:request", onboarding?: DesktopPermissionOnboarding): boolean {
  const state = store.getState();
  if (state.pending) return false;
  if (!state.connected) { store.setState({error: "Backend offline."}); return false; }
  const requesting = type === "desktop:permissions:request";
  const id = nextId(requesting ? "permissions" : "status");
  if (onboarding && requesting && !onboarding.claim(id)) return false;
  pendingOnboarding = onboarding;
  store.setState({pending: id, requesting, error: ""});
  timer = setTimeout(() => { if (store.getState().pending === id) finish("No response received. Refresh to try again."); }, 15000);
  if (!store.send({type, request_id: id})) {
    if (requesting) onboarding?.release(id);
    finish("Request could not be sent.");
    return false;
  }
  return true;
}

export const refreshDesktopStatus = () => request("desktop:status");
export const requestDesktopPermissions = () => !!store.getState().status?.canRequestPermissions && request("desktop:permissions:request");

function flag(value: unknown): boolean | null {
  return typeof value === "boolean" ? value : null;
}

export function parseDesktopStatus(message: Record<string, unknown>): DesktopStatus {
  const driver = asRecord(message.driver);
  const permissions = message.permissions && typeof message.permissions === "object" ? asRecord(message.permissions) : null;
  const state = STATES.find(item => item === driver.state) || "unavailable";
  return {
    platform: String(message.platform || ""),
    driver: {available: driver.available === true, version: String(driver.version || ""), state, error: String(driver.error || "")},
    canRequestPermissions: message.platform === "darwin" && driver.available === true && message.can_request_permissions === true,
    permissions: permissions ? {accessibility: flag(permissions.accessibility), screenRecording: flag(permissions.screen_recording)} : null,
    sessionType: message.session_type === "wayland" || message.session_type === "x11" ? message.session_type : null,
    windowBackend: WINDOW_BACKENDS.find(backend => backend === message.window_backend) ?? null,
    desktop: typeof message.desktop === "string" && message.desktop ? message.desktop : null,
  };
}

function onboardDesktopPermissions(onboarding: DesktopPermissionOnboarding, status: DesktopStatus, responseId: string): void {
  if (status.platform !== "darwin" || !status.canRequestPermissions || !status.driver.available) return;
  const granted = status.permissions?.accessibility === true && status.permissions.screenRecording === true;
  if (granted || status.driver.state === "waiting_permissions") onboarding.claim(responseId);
  else request("desktop:permissions:request", onboarding);
}

export function ingestDesktop(message: Record<string, unknown>): void {
  const {pending, requesting} = store.getState();
  if (!pending || message.type !== "desktop:status" || message.request_id !== pending) return;
  const onboarding = pendingOnboarding;
  const started = asRecord(message.permission_request).started;
  if (message.ok === false) {
    if (requesting && started !== true) onboarding?.release(pending);
    finish(String(asRecord(message.error).message || "Desktop status is unavailable."));
    return;
  }
  const status = parseDesktopStatus(message);
  store.setState({status});
  finish(started === false && status.driver.state === "waiting_permissions" ? "macOS is already waiting for your answer in CuaDriver's prompt." : "");
  if (onboarding && !requesting && message.ok === true) onboardDesktopPermissions(onboarding, status, pending);
}
