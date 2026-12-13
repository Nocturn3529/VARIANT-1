import type {WsCommand} from "./protocol";
import {createModuleStore} from "./state/createModuleStore";
import {registerChatProjectionCleanup,registerChatProjectionRetention} from "./state/chatProjectionLifecycle";
import type {RuntimeContext} from "./types";
import {readModelRoute, rememberModel, type NewChatModel} from "./chat/modelCatalog";

export type SessionContextCategory = Readonly<{
  id: string;
  label: string;
  tokens: number;
  percent: number;
}>;

export type ComposerModelOption = Readonly<{
  id: string;
  label: string;
  detail: string;
  vision: boolean;
  selectable: boolean;
  reasoningEfforts: string[];
  reasoningSupported?: boolean;
  defaultReasoningEffort?: string;
  reasoningMandatory?: boolean;
  reasoningDefaultEnabled?: boolean;
  reasoningToggle?: boolean;
}>;

export type ComposerModelProvider = Readonly<{
  id: string;
  name: string;
  mode: "local" | "cloud";
  description: string;
  models: ComposerModelOption[];
  supportsReasoning: boolean;
  supportsVision: boolean;
  discovery: string;
  warning: string;
}>;

export type SessionContextState = Readonly<{
  connected: boolean;
  sessionId: string;
  status: "empty" | "ready";
  capturedAt: number | null;
  lastKnown?: boolean;
  route: "local" | "cloud" | "";
  provider: string;
  model: string;
  modelConfigured: boolean | null;
  reasoningEffort: string;
  reasoningEnabled?: boolean;
  reasoningEfforts: string[];
  measurement: string;
  categoryMeasurement: string;
  usedTokens: number;
  contextLimitTokens: number | null;
  availableTokens: number | null;
  outputReserveTokens: number;
  cachedInputTokens: number;
  cachedInputTokensReported: boolean;
  percentUsed: number;
  categories: SessionContextCategory[];
  modelOptionsStatus: "idle" | "loading" | "ready" | "error";
  modelOptionsError: string;
  modelOptionsRequestId: string;
  modelProviders: ComposerModelProvider[];
  newChatModel?: NewChatModel;
  localModel?: string;
  settingsPending: Readonly<{requestId:string;operation:"mode:set"|"reasoning:effort:set";label:string;checking:boolean}> | null;
  settingsError: string;
  settingsErrorLabel: string;
}>;

const CATEGORY_ORDER = [
  ["messages", "Messages"],
  ["tools", "Tools"],
  ["skills", "Skills"],
  ["mcps", "MCPs"],
  ["plugins", "Plugins"],
  ["memory", "Memory"],
  ["other", "Other"],
] as const;

const store = createModuleStore<SessionContextState>({
  initialState: emptyState(""),
});
const cache = new Map<string, SessionContextState>();
const contextReads = new Map<string, string>();
const settingsTimers = new Map<string,ReturnType<typeof setTimeout>>();
const settingsChecks = new Map<string,{requestId:string;settingRequestId:string}>();
const modelTimers = new Map<string,ReturnType<typeof setTimeout>>();
registerChatProjectionRetention(id=>!!getContextForSession(id).settingsPending || modelTimers.has(id) || settingsTimers.has(id));
registerChatProjectionCleanup(id=>{
  contextReads.delete(id);
  clearTimeout(modelTimers.get(id));modelTimers.delete(id);
  clearTimeout(settingsTimers.get(id));settingsTimers.delete(id);settingsChecks.delete(id);cache.delete(id);
  if(store.getState().sessionId===id)store.replaceState(emptyState(""));
});

function number(value: unknown): number {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? Math.max(0, parsed) : 0;
}

function optionalNumber(value: unknown): number | null {
  if (value === null || value === undefined || value === "") return null;
  return number(value);
}

function emptyUsage() {
  return {
    status: "empty" as const,
    capturedAt: null,
    lastKnown: false,
    measurement: "pending",
    categoryMeasurement: "estimated",
    usedTokens: 0,
    contextLimitTokens: null,
    availableTokens: null,
    outputReserveTokens: 0,
    cachedInputTokens: 0,
    cachedInputTokensReported: false,
    percentUsed: 0,
    categories: CATEGORY_ORDER.map(([id, label]) => ({
      id, label, tokens: 0, percent: 0,
    })),
  };
}

function emptyState(sessionId: string): SessionContextState {
  return {
    connected: false,
    sessionId,
    route: "",
    provider: "",
    model: "",
    modelConfigured: null,
    reasoningEffort: "",
    reasoningEfforts: [],
    ...emptyUsage(),
    modelOptionsStatus: "idle",
    modelOptionsError: "",
    modelOptionsRequestId: "",
    modelProviders: [],
    settingsPending: null,
    settingsError: "",
    settingsErrorLabel: "",
  };
}

function parseSnapshot(message: Record<string, unknown>): SessionContextState | null {
  const sessionId = String(message.session_id || "").trim();
  if (!sessionId) return null;
  if (message.request_id) {
    if (message.request_id !== contextReads.get(sessionId)) return null;
    contextReads.delete(sessionId);
  }
  const byId = new Map<string, SessionContextCategory>();
  for (const value of Array.isArray(message.categories) ? message.categories : []) {
    if (!value || typeof value !== "object") continue;
    const row = value as Record<string, unknown>;
    const id = String(row.id || "").trim().toLowerCase();
    if (!id) continue;
    byId.set(id, {
      id,
      label: String(row.label || id),
      tokens: Math.round(number(row.tokens)),
      percent: Math.min(100, number(row.percent)),
    });
  }
  const existing = cache.get(sessionId) || (
    store.getState().sessionId === sessionId ? store.getState() : emptyState(sessionId)
  );
  const sameModel = existing.route === String(message.route || "") && existing.provider === String(message.provider || "")
    && existing.model === String(message.model || "");
  const capturedAt = optionalNumber(message.captured_at);
  if (sameModel && capturedAt !== null && existing.capturedAt !== null && capturedAt < existing.capturedAt) return null;
  const limit = optionalNumber(message.context_limit_tokens);
  const used = Math.round(number(message.used_tokens));
  const snapshot: SessionContextState = {
    connected: store.getState().connected,
    sessionId,
    status: message.status === "ready" ? "ready" : "empty",
    capturedAt,
    route: message.route === "cloud" ? "cloud" : message.route === "local" ? "local" : "",
    provider: String(message.provider || ""),
    model: String(message.model || ""),
    modelConfigured: typeof message.model_configured === "boolean" ? message.model_configured
      : sameModel ? existing.modelConfigured : null,
    reasoningEffort: String(message.reasoning_effort || ""),
    reasoningEnabled: typeof message.reasoning_enabled === "boolean" ? message.reasoning_enabled : undefined,
    reasoningEfforts: (Array.isArray(message.reasoning_efforts)
      ? message.reasoning_efforts
      : []).map(value => String(value || "")).filter(Boolean),
    measurement: String(message.measurement || "estimated"),
    categoryMeasurement: String(message.category_measurement || "estimated"),
    usedTokens: used,
    contextLimitTokens: limit,
    availableTokens: limit && message.used_tokens != null ? Math.max(0, limit - used) : optionalNumber(message.available_tokens),
    outputReserveTokens: Math.round(number(message.output_reserve_tokens)),
    cachedInputTokens: Math.round(number(message.cached_input_tokens)),
    cachedInputTokensReported: typeof message.cached_input_tokens_reported === "boolean"
      ? message.cached_input_tokens_reported : number(message.cached_input_tokens) > 0,
    percentUsed: Math.min(100, limit && message.used_tokens != null ? used * 100 / limit : number(message.percent_used)),
    categories: CATEGORY_ORDER.map(([id, label]) => byId.get(id) || {
      id, label, tokens: 0, percent: 0,
    }),
    modelOptionsStatus: existing.modelOptionsStatus,
    modelOptionsError: existing.modelOptionsError,
    modelOptionsRequestId: existing.modelOptionsRequestId,
    modelProviders: existing.modelProviders,
    newChatModel: existing.newChatModel,
    localModel: existing.localModel,
    settingsPending: existing.settingsPending,
    settingsError: existing.settingsError,
    settingsErrorLabel: existing.settingsErrorLabel,
  };
  // A refresh may have no measurement yet. An actual smaller input, including
  // a new turn without the previous tool outputs, must still replace the old one.
  if (sameModel && existing.status === "ready" && snapshot.status === "empty") {
    return {...existing, lastKnown: true, connected: snapshot.connected, cachedInputTokensReported: false,
      modelConfigured: snapshot.modelConfigured, reasoningEffort: snapshot.reasoningEffort,
      reasoningEnabled: snapshot.reasoningEnabled, reasoningEfforts: snapshot.reasoningEfforts};
  }
  return snapshot;
}

function parseModelProviders(value: unknown): ComposerModelProvider[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap(item => {
    if (!item || typeof item !== "object") return [];
    const row = item as Record<string, unknown>;
    const id = String(row.id || "").trim();
    const mode = row.mode === "local" ? "local" : "cloud";
    if (!id) return [];
    const models = (Array.isArray(row.models) ? row.models : []).flatMap<ComposerModelOption>(value => {
      if (typeof value === "string") {
        const model = value.trim();
        return model ? [{
          id: model, label: model, detail: "", vision: false,
          selectable: true, reasoningEfforts: [],
        }] : [];
      }
      if (!value || typeof value !== "object") return [];
      const model = value as Record<string, unknown>;
      const modelId = String(model.id || "").trim();
      if (!modelId) return [];
      const efforts = model.reasoning_supported !== false && Array.isArray(model.reasoning_efforts) ? model.reasoning_efforts.filter(
        (effort): effort is string => typeof effort === "string" && !!effort && !(model.reasoning_mandatory === true && ["none","off"].includes(effort)),
      ) : [];
      return [{
        id: modelId,
        label: String(model.label || modelId),
        detail: String((model.selectable===false && model.disabled_reason) || model.detail || ""),
        vision: !!model.vision,
        selectable: model.selectable !== false,
        reasoningEfforts: efforts,
        reasoningSupported: model.reasoning_supported === true,
        defaultReasoningEffort: typeof model.default_reasoning_effort === "string" && efforts.includes(model.default_reasoning_effort)
          ? model.default_reasoning_effort : undefined,
        reasoningMandatory: model.reasoning_supported !== false && model.reasoning_mandatory === true,
        reasoningToggle: model.reasoning_supported !== false && model.reasoning_toggle === true && model.reasoning_mandatory !== true && !efforts.length,
        reasoningDefaultEnabled: typeof model.reasoning_default_enabled === "boolean" ? model.reasoning_default_enabled : undefined,
      } satisfies ComposerModelOption];
    });
    return [{
      id,
      name: String(row.name || id),
      mode,
      description: String(row.description || ""),
      models,
      supportsReasoning: !!row.supports_reasoning,
      supportsVision: !!row.supports_vision,
      discovery: String(row.discovery || ""),
      warning: String(row.warning || ""),
    } satisfies ComposerModelProvider];
  });
}

export function currentCatalogModel(context: SessionContextState): ComposerModelOption | undefined {
  const provider = context.modelProviders.find(row => row.mode === context.route &&
    row.id === (context.route === "local" ? "local" : context.provider));
  if (context.route !== "local") return provider?.models.find(model => model.id === context.model);
  const pathKey = (value: string) => {
    const path = value.trim();
    if (/^(?:[a-z]:[\\/]|[\\/]{2})/i.test(path)) return path.replace(/\\/g, "/").toLowerCase();
    return path;
  };
  return provider?.models.find(model => pathKey(model.id) === pathKey(context.model));
}

// A cold local runtime can load on demand. Only an explicit catalog
// refusal or an unconfigured cloud route prevents a new submission.
export function modelBlockReason(context:SessionContextState):string {
  const selected=currentCatalogModel(context);
  if(selected?.selectable===false)return selected.detail || "Saved model unavailable. Choose a model to send.";
  if(context.route==="cloud" && context.modelConfigured===false) {
    const provider=context.modelProviders.find(row=>row.mode==="cloud" && row.id===context.provider);
    return `Connect ${provider?.name || context.provider || "your provider"} in Settings → Providers or add an API key.`;
  }
  return "";
}

export function setSessionContextContext(next: RuntimeContext): void {
  store.setContext(next);
}

export function setSessionContextConnection(status: string): void {
  const connected = status === "connected";
  const state = store.getState();
  if (connected === state.connected) return;
  store.setState({connected});
  if(!connected) {
    contextReads.clear();
    for(const timer of modelTimers.values()) clearTimeout(timer);
    modelTimers.clear();
    for(const timer of settingsTimers.values()) clearTimeout(timer);
    settingsTimers.clear();settingsChecks.clear();
    for(const [id,value] of cache) if(value.settingsPending) updateSettingsState(id,{settingsPending:{...value.settingsPending,checking:true}});
  } else {
    for(const [id,value] of cache) if(value.settingsPending) checkSessionSettings(id);
  }
}

function updateSettingsState(id:string,partial:Partial<SessionContextState>) {
  const state=getContextForSession(id),next={...state,...partial};cache.set(id,next);
  if(store.getState().sessionId===id) store.replaceState(next);
}
function clearSettingsTimer(id:string) {clearTimeout(settingsTimers.get(id));settingsTimers.delete(id);}
function checkSessionSettings(id:string) {
  clearSettingsTimer(id);
  const pending=getContextForSession(id).settingsPending;
  if(!pending || !store.getContext()?.isOpen?.()) return;
  const requestId="settings-check-"+globalThis.crypto.randomUUID();
  settingsChecks.set(id,{requestId,settingRequestId:pending.requestId});
  updateSettingsState(id,{settingsPending:{...pending,checking:true}});
  store.send({type:"session:settings:get",session_id:id,request_id:requestId});
  settingsTimers.set(id,setTimeout(()=>checkSessionSettings(id),5000));
}

export function dismissSettingsError(id:string):void {
  if(getContextForSession(id).settingsError) updateSettingsState(id,{settingsError:"",settingsErrorLabel:""});
}

export function changeSessionSettings(id:string,command:WsCommand & {type:"mode:set"|"reasoning:effort:set"},label:string):boolean {
  const current=getContextForSession(id);
  if(!id || current.settingsPending || store.getContext()?.isOpen?.()===false) return false;
  const requestId="composer-setting-"+globalThis.crypto.randomUUID();
  updateSettingsState(id,{settingsPending:{requestId,operation:command.type,label,checking:false},settingsError:"",settingsErrorLabel:""});
  if(!store.send({...command,id,request_id:requestId})) {
    updateSettingsState(id,{settingsPending:null,settingsError:"Could not send this change. Reconnect and try again.",settingsErrorLabel:label});return false;
  }
  settingsTimers.set(id,setTimeout(()=>checkSessionSettings(id),15000));
  return true;
}

function settingRoute(value:unknown,previous:SessionContextState):Partial<SessionContextState> {
  if(!value || typeof value!=="object")return {};
  const row=value as Record<string,unknown>,mode=row.mode || row.route;
  const route=mode==="local"||mode==="cloud" ? mode : previous.route;
  const provider=typeof row.provider==="string" ? row.provider : previous.provider;
  const model=typeof row.model==="string" ? row.model : previous.model;
  const sameRoute=route===previous.route && provider===previous.provider && model===previous.model;
  return {route,provider,model,
    modelConfigured:sameRoute ? previous.modelConfigured : null,
    ...(!sameRoute && emptyUsage()),
    reasoningEffort:typeof row.reasoning_effort==="string" ? row.reasoning_effort : sameRoute ? previous.reasoningEffort : "",
    reasoningEnabled:typeof row.reasoning_enabled==="boolean" ? row.reasoning_enabled : undefined};
}

export function requestSessionContext(sessionId: string | null, activate = true): void {
  const id = String(sessionId || "").trim();
  let state = store.getState();
  if (activate && id !== state.sessionId) {
    const cached = cache.get(id);
    state = cached
      ? {...cached, connected: state.connected}
      : {...emptyState(id), connected: state.connected};
    store.replaceState(state);
  }
  const context = store.getContext();
  if (id && (state.connected || context?.isOpen?.())) {
    const request_id = "context-" + globalThis.crypto.randomUUID();
    contextReads.set(id, request_id);
    if (!store.send({type: "chat:context", id, request_id} satisfies WsCommand)) contextReads.delete(id);
  }
}

export function requestModelOptions(
  sessionId: string | null,
  {refresh = false}: {refresh?: boolean} = {},
): string {
  const id = String(sessionId || "").trim();
  if (!id) return "";
  requestSessionContext(id);
  const requestId = `model-options-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 9)}`;
  const state = store.getState();
  clearTimeout(modelTimers.get(id));
  modelTimers.set(id,setTimeout(()=>{
    const value=getContextForSession(id);
    if(value.modelOptionsRequestId===requestId && value.modelOptionsStatus==="loading") updateSettingsState(id,{modelOptionsStatus:"error",modelOptionsError:"Loading models is taking longer than expected. Retry or choose a cached model."});
    modelTimers.delete(id);
  },15000));
  store.setState({
    modelOptionsStatus: "loading",
    modelOptionsError: "",
    modelOptionsRequestId: requestId,
  });
  if (!store.send({
    type: "model:options",
    id,
    request_id: requestId,
    refresh,
  } satisfies WsCommand)) {
    clearTimeout(modelTimers.get(id));modelTimers.delete(id);
    store.setState({
      modelOptionsStatus: "error",
      modelOptionsError: "VARIANT-1 is offline.",
      modelOptionsRequestId: "",
    });
    return "";
  }
  cache.set(id, {...state,
    modelOptionsStatus: "loading",
    modelOptionsError: "",
    modelOptionsRequestId: requestId,
  });
  return requestId;
}

export function ingestSessionContext(message: Record<string, unknown>): void {
  if(message.type==="session:settings:ack" || message.type==="session:settings:snapshot") {
    const id=String(message.session_id || ""),state=getContextForSession(id),pending=state.settingsPending;
    if(!pending)return;
    if(message.type==="session:settings:ack") {
      if(message.request_id!==pending.requestId || message.operation!==pending.operation || !["applied","rejected"].includes(String(message.status)))return;
    } else {
      const check=settingsChecks.get(id);
      if(!check || check.requestId!==message.request_id || check.settingRequestId!==pending.requestId)return;
      if(message.pending!==false) {clearSettingsTimer(id);settingsTimers.set(id,setTimeout(()=>checkSessionSettings(id),1000));return;}
    }
    clearSettingsTimer(id);settingsChecks.delete(id);
    const error=String(message.error || (message.status==="rejected" ? "This change could not be applied." : ""));
    const confirmed = readModelRoute(message.route);
    if (!error && pending.operation === "mode:set" && confirmed?.model) rememberModel(confirmed);
    updateSettingsState(id,{...settingRoute(message.route,state),settingsPending:null,settingsError:error,settingsErrorLabel:error ? pending.label : ""});
    store.send({type:"chat:runtime:get",id});
    requestSessionContext(id,store.getState().sessionId===id);return;
  }
  if (message.type === "model:options" || message.type === "model:options:error") {
    const sessionId = String(message.session_id || "").trim();
    if (!sessionId) return;
    const existing = cache.get(sessionId) || (
      store.getState().sessionId === sessionId ? store.getState() : emptyState(sessionId)
    );
    const requestId = String(message.request_id || "");
    if (requestId && requestId !== existing.modelOptionsRequestId) return;
    clearTimeout(modelTimers.get(sessionId));modelTimers.delete(sessionId);
    const failed = message.type === "model:options:error";
    const defaultRoute = readModelRoute(message.default);
    const next: SessionContextState = {
      ...existing,
      modelOptionsStatus: failed ? "error" : "ready",
      modelOptionsError: failed ? String(message.error || "Could not load the model catalog.") : "",
      modelOptionsRequestId: "",
      modelProviders: failed ? existing.modelProviders : parseModelProviders(message.providers),
      newChatModel: failed ? existing.newChatModel : defaultRoute && {...defaultRoute, automatic: message.default_source === "fallback"},
      localModel: failed ? existing.localModel : typeof message.local_model === "string" ? message.local_model : "",
    };
    cache.set(sessionId, next);
    if (store.getState().sessionId === sessionId) store.replaceState(next);
    return;
  }
  if (message.type !== "chat:context") return;
  const parsed = parseSnapshot(message);
  if (!parsed) return;
  cache.set(parsed.sessionId, parsed);
  if (parsed.sessionId !== store.getState().sessionId) return;
  store.replaceState(parsed);
}

export function getSessionContextState(): SessionContextState {
  return store.getState();
}

export function acceptNewChatModel(model: NewChatModel): void {
  // The default is global. An acknowledgement must never overwrite the
  // current session's model or reset its context measurement.
  for (const [id, state] of cache) cache.set(id, {...state, newChatModel: model});
  store.setState({newChatModel: model});
}
export function getContextForSession(id: string): SessionContextState {
  return store.getState().sessionId === id ? store.getState() : cache.get(id) || emptyState(id);
}

export function useSessionContextState(): SessionContextState {
  return store.useStore();
}

export function __resetSessionContextStoreForTests(): void {
  for(const timer of modelTimers.values()) clearTimeout(timer);
  modelTimers.clear();
  for(const timer of settingsTimers.values()) clearTimeout(timer);
  settingsTimers.clear();settingsChecks.clear();
  store.setContext(null);
  cache.clear();
  contextReads.clear();
  store.replaceState(emptyState(""));
}
