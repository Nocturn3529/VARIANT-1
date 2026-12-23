import {createModuleStore} from "./state/createModuleStore";
import {asRecord, createRequestIdFactory} from "./state/storePrimitives";
import {REACT_MODULE_MESSAGE_TYPES} from "./protocol";
import type {DeckRuntime} from "./runtime/DeckRuntime";
import type {RuntimeContext} from "./types";

type Activation = Readonly<{
  schema: "variant1.plugin-activation.v1";
  revision: string;
  package_id: string;
  version: string;
  package_digest: string;
  active_digest: string;
  active_version: string;
  pins: number;
  dev_mounts: number;
  kinds: readonly string[];
}>;

type Pending = {operation: string; review?: Activation; enabled?: boolean};

export type PluginRow = Readonly<{
  review: Activation | null;
  package_id: string;
  name: string;
  version: string;
  active: boolean;
  description: string;
  contribution_count: number;
  contribution_kinds: string[];
  status: string;
  error: string;
  source_path: string;
}>;

type PluginsState = Readonly<{
  connected: boolean;
  plugins: PluginRow[];
  pending: Readonly<Record<string, Pending>>;
  loading: boolean;
  error: string;
  scanSummary: string;
}>;

const store = createModuleStore<PluginsState>({
  initialState: {
    connected: false,
    plugins: [],
    pending: {},
    loading: false,
    error: "",
    scanSummary: "",
  },
});

const nextRequestId = createRequestIdFactory("deck-plugins");

function validVersion(value: unknown): value is string {
  return typeof value === "string" && value.length <= 128 &&
    /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*)?$/.test(value);
}

function validDigest(value: unknown): value is string {
  return typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
}

function validCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 && value <= 0xffffffff;
}

function parseReview(value: unknown): Activation | null {
  const item = asRecord(value);
  const {schema, revision, package_id, version, package_digest,
    active_digest, active_version, pins, dev_mounts, kinds} = item;
  if (Object.keys(item).length !== 10 || schema !== "variant1.plugin-activation.v1" ||
      !validDigest(revision) || !validVersion(version) || !validDigest(package_digest) ||
      typeof package_id !== "string" || !/^[a-z0-9][a-z0-9._-]{1,127}$/.test(package_id) ||
      !(active_digest === "" && active_version === "" ||
        validDigest(active_digest) && validVersion(active_version)) ||
      (active_digest === package_digest) !== (active_version === version) ||
      !validCount(pins) || !validCount(dev_mounts) ||
      !Array.isArray(kinds) || kinds.length > 18 || kinds.some((kind, i) =>
        typeof kind !== "string" || !/^[a-z_]{1,32}$/.test(kind) || (i && kind <= kinds[i - 1]))) return null;
  return Object.freeze({schema, revision, package_id, version, package_digest, active_digest,
    active_version, pins, dev_mounts, kinds: Object.freeze([...kinds])});
}

function parsePlugin(value: unknown): PluginRow | null {
  const row = asRecord(value);
  const packageId = String(row.package_id || "").trim();
  if (!packageId) return null;
  const review = parseReview(row.activation_review);
  return {
    review: review && row.status === "ready" && !row.error && row.package_id === review.package_id &&
      row.version === review.version && row.package_digest === review.package_digest &&
      row.active_digest === review.active_digest && row.active === (review.active_digest === review.package_digest) &&
      JSON.stringify(row.contribution_kinds) === JSON.stringify(review.kinds) ? review : null,
    package_id: packageId,
    name: String(row.name || packageId),
    version: String(row.version || ""),
    active: !!row.active,
    description: String(row.description || ""),
    contribution_count: Number(row.contribution_count || 0),
    contribution_kinds: Array.isArray(row.contribution_kinds)
      ? row.contribution_kinds.map(String).filter(Boolean)
      : [],
    status: String(row.status || "ready"),
    error: String(row.error || ""),
    source_path: String(row.source_path || ""),
  };
}

function parsePlugins(value: unknown): PluginRow[] {
  if (!Array.isArray(value)) return [];
  return value.map(parsePlugin).filter((item): item is PluginRow => item !== null);
}

function send(
  operation: string,
  payload: {type: string; [key: string]: unknown},
  approval?: {review: Activation; enabled: boolean},
): boolean {
  if (store.getState().loading) return false;
  const request_id = nextRequestId(operation);
  if (!store.send({...payload, request_id})) {
    store.setState({error: "Plugin runtime is offline", loading: false});
    return false;
  }
  const state = store.getState();
  store.setState({
    pending: {...state.pending, [request_id]: {operation, ...approval}},
    loading: true,
    error: "",
  });
  return true;
}

export function setPluginsContext(context: RuntimeContext): void {
  if (store.getContext() && store.getContext() !== context) setPluginsConnection("disconnected");
  store.setContext(context);
}

export function setPluginsConnection(status: string, visible = true): void {
  const connected = status === "connected";
  store.setState({connected, plugins: [], pending: {}, loading: false, error: "", scanSummary: ""});
  if (connected && visible) refreshPlugins();
}

export function registerPluginsPanel(runtime: DeckRuntime): void {
  const id = "react-runtime-plugins";
  runtime.register({
    id,
    messageTypes: REACT_MODULE_MESSAGE_TYPES[id],
    start: setPluginsContext,
    stop() { setPluginsConnection("offline"); },
    connection(ctx, status) {
      setPluginsConnection(status, ctx.view === "settings" && ctx.settingsCategory === "plugins");
    },
    settingsCategory(ctx, category) {
      if (category === "plugins" && ctx.isOpen?.()) refreshPlugins();
    },
    handle(_ctx, message) { ingestPlugins(message); },
  });
}

export function refreshPlugins(): boolean {
  return send("list", {type: "extension-v2:list", limit: 500, guarded_activation: true});
}

export function rescanPlugins(): boolean {
  return store.getState().connected &&
    send("rescan", {type: "extension-v2:rescan", guarded_activation: true});
}

export function setPluginEnabled(plugin: PluginRow, enabled: boolean): boolean {
  const state = store.getState();
  const review = plugin?.review;
  if (!state.connected || !review || !state.plugins.includes(plugin) || typeof enabled !== "boolean" ||
      (enabled ? plugin.active : !review.active_digest && !review.pins)) return false;
  return send("set-enabled", {
    type: "extension-v2:set-enabled",
    package_id: review.package_id,
    enabled,
    guarded_activation: true,
    activation_review: review,
  }, {review, enabled});
}

export async function openPluginsFolder(): Promise<boolean> {
  try {
    const result = await store.getContext()?.api?.openAppPath?.("plugins");
    if (!result?.ok) {
      store.setState({error: result?.reason || "Could not open the plugins folder"});
      return false;
    }
    return true;
  } catch {
    store.setState({error: "Could not open the plugins folder"});
    return false;
  }
}

export function ingestPlugins(message: Record<string, unknown>): void {
  const type = String(message.type || "");
  if (type !== "extension-v2:accepted" && type !== "extension-v2:rejected") return;
  const requestId = message.request_id;
  const state = store.getState();
  if (typeof requestId !== "string" || !Object.hasOwn(state.pending, requestId)) return;
  const {operation, review, enabled} = state.pending[requestId];
  if (message.schema !== "variant1.extension-command.v2" || message.operation !== operation) return;
  store.setState({pending: {}, loading: false});
  if (type === "extension-v2:rejected") {
    store.setState({plugins: [], error: String(message.error || "Plugin operation failed")});
    return;
  }
  const result = message.result;
  if (operation === "list") {
    store.setState({plugins: parsePlugins(result), error: ""});
    return;
  }
  if (operation === "rescan") {
    const payload = asRecord(result);
    const scan = asRecord(payload.scan);
    const errors = Array.isArray(scan.errors) ? scan.errors.length : 0;
    store.setState({
      plugins: parsePlugins(payload.plugins),
      scanSummary: errors
        ? `Scan finished with ${errors} error${errors === 1 ? "" : "s"}`
        : `Scan finished · ${Number(scan.discovered || 0)} found`,
      error: "",
    });
    return;
  }
  if (operation === "set-enabled") {
    const payload = asRecord(result);
    const choice = parseReview(payload.activation_review);
    if (!review || payload.package_id !== review.package_id || payload.active !== enabled ||
        JSON.stringify(choice) !== JSON.stringify(review)) {
      store.setState({plugins: [], error: "Change unconfirmed. Refresh the list before trying again."});
      return;
    }
    store.setState({plugins: [], error: ""});
    refreshPlugins();
  }
}

export function usePluginsState(): PluginsState {
  return store.useStore();
}

export function getPluginsState(): PluginsState {
  return store.getState();
}
