import {automationDraft,triggerError,type AutomationDraft} from "./automationSchedule";
import {createReconnectRefresh, pushWireStatus} from "./connectionUi";
import type {WsCommand} from "./protocol";
import {createModuleStore} from "./state/createModuleStore";
import type {RuntimeContext} from "./types";

export type AutomationTrigger = {
  type?: string;
  time?: string;
  day?: string;
  seconds?: number;
  expr?: string;
  path?: string;
  event?: string;
  title_contains?: string;
  token?: string;
};

export type AutomationRuntime = {
  runtime_id: string;
  assignment_state: "pinned" | "unassigned";
  lifecycle_state: string;
  action_surface: string;
  trust_profile: string;
  graph_revision: string;
  catalog_release_id: string;
  busy: boolean;
  mutation_enabled: false;
  kernel: {
    state: string;
    generation?: number;
    pid?: number | null;
  };
  warning: string;
  error: string;
};

export type AutomationItem = {
  id: string;
  create_request_id?: string;
  name: string;
  prompt: string;
  enabled: boolean;
  schedule: string;
  schedule_error?: string;
  schedule_runnable?: boolean;
  last_run?: number | string | null;
  trigger: AutomationTrigger;
  misfire_policy: "latest" | "skip";
  runtime?: AutomationRuntime;
};

export type AutomationRun = {
  automation_id: string;
  status: string;
  summary: string;
  started_at?: number;
  finished_at?: number;
};

export type AutomationFilter = "all" | "active" | "scheduled" | "event";

type LibraryAction={
  id:string; requestId:string; action:"run"|"update"|"remove"; phase:"sending"|"checking"|"unknown";
};
const actionTimers=new Map<string,ReturnType<typeof setTimeout>>();

type AutomationState = Readonly<{
  connected: boolean;
  items: AutomationItem[];
  history: AutomationRun[];
  historyCount: number;
  filter: AutomationFilter;
  builderOpen: boolean;
  editing: AutomationItem | null;
  draft: AutomationDraft;
  actions: Record<string,LibraryAction>;
  editorGeneration: number;
  pendingSave: SaveAttempt | null;
  unconfirmedSave: {attempt:SaveAttempt; readId:string; checked:boolean} | null;
  saveError: string;
}>;
type AutomationFields=Pick<AutomationItem,"name"|"prompt"|"trigger"|"misfire_policy">;
type SaveAttempt={requestId:string; createId:string; generation:number; label:string; target:string; fields:AutomationFields};
let saveTimer:ReturnType<typeof setTimeout>|undefined;

const store = createModuleStore<AutomationState>({
  initialState: {
    connected: false,
    items: [],
    history: [],
    historyCount: 0,
    filter: "all",
    builderOpen: false,
    editing: null,
    draft: automationDraft(null),
    actions: {},
    editorGeneration: 0,
    pendingSave: null,
    unconfirmedSave: null,
    saveError: "",
  },
});
const patch = store.setState;
export const getAutomationState = store.getState;

function send(payload: WsCommand): boolean {
  return store.send(payload);
}

function parseItems(raw: unknown): AutomationItem[] {
  if (!Array.isArray(raw)) return [];
  return raw.map(entry => {
    const row = (entry || {}) as Record<string, unknown>;
    const trigger = row.trigger && typeof row.trigger === "object"
      ? row.trigger as AutomationTrigger
      : {};
    const misfirePolicy: AutomationItem["misfire_policy"] =
      row.misfire_policy === "skip" ? "skip" : "latest";
    const runtimeRow = row.runtime && typeof row.runtime === "object"
      ? row.runtime as Record<string, unknown>
      : null;
    const kernelRow = runtimeRow?.kernel && typeof runtimeRow.kernel === "object"
      ? runtimeRow.kernel as Record<string, unknown>
      : {};
    const runtime: AutomationRuntime | undefined = runtimeRow ? {
      runtime_id: String(runtimeRow.runtime_id || ""),
      assignment_state: runtimeRow.assignment_state === "pinned" ? "pinned" : "unassigned",
      lifecycle_state: String(runtimeRow.lifecycle_state || ""),
      action_surface: String(runtimeRow.action_surface || ""),
      trust_profile: String(runtimeRow.trust_profile || ""),
      graph_revision: String(runtimeRow.graph_revision || ""),
      catalog_release_id: String(runtimeRow.catalog_release_id || ""),
      busy: !!runtimeRow.busy,
      mutation_enabled: false,
      kernel: {
        state: String(kernelRow.state || "absent"),
        generation: kernelRow.generation == null ? undefined : Number(kernelRow.generation),
        pid: kernelRow.pid == null ? null : Number(kernelRow.pid),
      },
      warning: String(runtimeRow.warning || ""),
      error: String(runtimeRow.error || ""),
    } : undefined;
    return {
      id: String(row.id || ""),
      create_request_id: typeof row.create_request_id==="string" ? row.create_request_id : undefined,
      name: String(row.name || "Untitled automation"),
      prompt: String(row.prompt || ""),
      enabled: !!row.enabled,
      schedule: String(row.schedule || "Unknown trigger"),
      schedule_error: String(row.schedule_error || ""),
      schedule_runnable: row.schedule_runnable == null ? !!row.enabled : !!row.schedule_runnable,
      last_run: row.last_run as number | string | null | undefined,
      trigger,
      misfire_policy: misfirePolicy,
      runtime,
    };
  }).filter(item => item.id);
}

function parseHistory(raw: unknown): AutomationRun[] {
  if (!Array.isArray(raw)) return [];
  return raw.map(entry => {
    const row = (entry || {}) as Record<string, unknown>;
    return {
      automation_id: String(row.automation_id || ""),
      status: String(row.status || "unknown"),
      summary: String(row.summary || ""),
      started_at: row.started_at == null ? undefined : Number(row.started_at),
      finished_at: row.finished_at == null ? undefined : Number(row.finished_at),
    };
  });
}

export function setAutomationContext(next: RuntimeContext) {
  store.setContext(next);
}

const refreshOnConnection = createReconnectRefresh(()=>{
  refreshAutomations();
  for(const action of Object.values(store.getState().actions))if(action.action==="run")checkAutomationRun(action.id);
});
export function setAutomationConnection(status: string) {
  if (status!=="connected") {
    interruptSave();
    for(const action of Object.values(store.getState().actions))if(action.phase!=="unknown")interruptAction(action);
    const recovery=store.getState().unconfirmedSave;
    if(recovery && (recovery.readId || recovery.checked)) {
      patch({unconfirmedSave:{...recovery,readId:"",checked:false}});
    }
  }
  refreshOnConnection(status);
  pushWireStatus("automations", status, connected => patch({connected}));
}

function interruptSave() {
  const attempt=store.getState().pendingSave;
  if(!attempt)return;
  clearTimeout(saveTimer);
  patch({pendingSave:null,unconfirmedSave:{attempt,readId:"",checked:false},
    saveError:"Save confirmation was lost. Check the saved definition before retrying."});
}

export function refreshAutomationDefinitions() {
  const recovery=store.getState().unconfirmedSave;
  if(!recovery)return send({type:"automation:list"});
  const readId=crypto.randomUUID();
  patch({unconfirmedSave:{...recovery,readId,checked:false}});
  return send({type:"automation:list",request_id:readId});
}

export function ingestAutomations(message: Record<string, unknown>) {
  if ((message.type==="automation:accepted" || message.type==="automation:error") && receiveAction(message))return;
  if (message.type === "automation:accepted") {
    const {pendingSave, editorGeneration} = store.getState();
    const requestId = String(message.request_id || "");
    if (pendingSave && requestId === pendingSave.requestId && pendingSave.generation === editorGeneration) {
      clearTimeout(saveTimer);
      store.getContext()?.notify(pendingSave.label, "utility:automations");
      closeAutomationBuilder();
    }
    return;
  }
  if (message.type === "automation:error") {
    const {pendingSave, editorGeneration} = store.getState();
    const requestId = String(message.request_id || "");
    if (pendingSave && requestId === pendingSave.requestId && pendingSave.generation === editorGeneration) {
      clearTimeout(saveTimer);
      const detail = typeof message.error === "string" ? message.error : typeof message.message === "string" ? message.message : "Automation was not saved";
      if (detail === "automation_not_found" && pendingSave.target) {
        patch({editing: null, pendingSave: null, unconfirmedSave: null,
          saveError: "This automation was deleted. You can create a new definition from your draft."});
        refreshAutomationDefinitions();
        return;
      }
      if(detail==="automation_create_conflict" && pendingSave.createId) {
        interruptSave();refreshAutomationDefinitions();return;
      }
      patch({pendingSave: null, saveError: detail});
      store.getContext()?.notify(detail, "utility:automations");
    }
    return;
  }
  if (message.type === "automations") {
    const items = parseItems(message.items);
    const recovery=store.getState().unconfirmedSave;
    if(recovery && message.request_id && message.request_id===recovery.readId && Array.isArray(message.items)) {
      const {attempt}=recovery;
      const saved=items.find(item=>attempt.target ? item.id===attempt.target : item.create_request_id===attempt.createId);
      if(saved) {
        const matches=saved.name===attempt.fields.name && saved.prompt===attempt.fields.prompt &&
          saved.misfire_policy===attempt.fields.misfire_policy &&
          Object.entries(attempt.fields.trigger).every(([key,value])=>saved.trigger[key as keyof AutomationTrigger]===value);
        patch({editing:saved,unconfirmedSave:null,saveError:matches
          ? "The saved definition matches the submitted settings. Your draft is available to edit."
          : "The saved definition differs from your submission. Review your draft before saving."});
      } else if (attempt.target) {
        patch({editing:null,unconfirmedSave:null,
          saveError:"This automation is absent from the refreshed list. You can create a new definition from your draft."});
      } else {
        patch({unconfirmedSave:{...recovery,checked:true},
          saveError:"The refreshed list has no record of this creation. You can retry the same request."});
      }
    }
    patch({items, connected: true});
    return;
  }
  if (message.type === "automations:history") {
    const history = parseHistory(message.items);
    patch({
      history,
      historyCount: Number(message.count ?? history.length),
      connected: true,
    });
  }
}

export function refreshAutomations() {
  refreshAutomationDefinitions();
  send({type: "automations:history", limit: 100});
}

export function setAutomationFilter(filter: AutomationFilter) {
  patch({filter});
}

export function openAutomationBuilder(item: AutomationItem | null = null) {
  clearTimeout(saveTimer);
  patch({builderOpen: true, editing: item, draft:automationDraft(item), editorGeneration: store.getState().editorGeneration + 1, pendingSave: null, unconfirmedSave:null, saveError: ""});
}

export function closeAutomationBuilder() {
  clearTimeout(saveTimer);
  patch({builderOpen: false, editing: null, draft:automationDraft(null), editorGeneration: store.getState().editorGeneration + 1, pendingSave: null, unconfirmedSave:null, saveError: ""});
}

export function changeAutomationDraft(fields:Partial<AutomationDraft>) {
  const state=store.getState();
  if(state.builderOpen && !state.pendingSave)patch({draft:{...state.draft,...fields}});
}

export function saveAutomation(fields: AutomationFields) {
  const state = store.getState();
  if (!state.builderOpen || state.pendingSave || (state.unconfirmedSave && !state.unconfirmedSave.checked)) return false;
  const name = fields.name.trim();
  const prompt = fields.prompt.trim();
  if (!name || !prompt) {
    patch({saveError: "Add both a name and an instruction"});
    return false;
  }
  const invalid=triggerError(fields.trigger);
  if(invalid){patch({saveError:invalid});return false;}
  const payload = {
    name,
    prompt,
    trigger: fields.trigger,
    misfire_policy: fields.misfire_policy,
  };
  const requestId = crypto.randomUUID();
  const createId=state.editing ? "" : state.unconfirmedSave?.attempt.createId || requestId;
  patch({pendingSave: {requestId,createId, generation: state.editorGeneration, label: state.editing ? "Automation updated" : "Automation created",
    target:state.editing?.id || "", fields:payload}, unconfirmedSave:state.unconfirmedSave ? {...state.unconfirmedSave,readId:""} : null, saveError: ""});
  saveTimer=setTimeout(()=>{
    if(store.getState().pendingSave?.requestId!==requestId)return;
    interruptSave();refreshAutomationDefinitions();
  },20_000);
  let sent = false;
  if (state.editing) {
    sent = send({type: "automation:update", request_id: requestId, id: state.editing.id, ...payload});
  } else {
    sent = send({type: "automation:add", request_id: requestId, create_request_id:createId, enabled: true, ...payload});
  }
  if (!sent) {
    clearTimeout(saveTimer);
    if (store.getState().pendingSave?.requestId === requestId) patch({pendingSave: null, saveError: "Backend offline — automation was not saved"});
    return false;
  }
  return true;
}

function actionNotice(message:string) {
  store.getContext()?.notify(message,"utility:automations");
}

function trackAction(entry:LibraryAction) {
  clearTimeout(actionTimers.get(entry.id));
  actionTimers.delete(entry.id);
  patch({actions:{...store.getState().actions,[entry.id]:entry}});
  if(entry.phase!=="unknown")actionTimers.set(entry.id,setTimeout(()=>{
    if(store.getState().actions[entry.id]!==entry)return;
    if(entry.action==="run" && entry.phase==="sending")checkAutomationRun(entry.id);
    else interruptAction(entry);
  },20_000));
}

function finishAction(id:string) {
  clearTimeout(actionTimers.get(id));
  actionTimers.delete(id);
  const actions={...store.getState().actions};
  delete actions[id];
  patch({actions});
}

function interruptAction(entry:LibraryAction) {
  if(entry.action==="run")trackAction({...entry,phase:"unknown"});
  else {
    finishAction(entry.id);
    actionNotice("Change unconfirmed. Check the saved automation before retrying.");
    if(store.getState().connected)refreshAutomationDefinitions();
  }
}

function receiveAction(message:Record<string,unknown>):boolean {
  const entry=Object.values(store.getState().actions).find(row=>row.requestId===message.request_id);
  if(!entry)return false;
  const {id,action}=entry;
  if((message.action && message.action!==action) || (message.id && message.id!==id))return true;
  if(message.type==="automation:error") {
    if(action==="run" && message.error==="automation_run_unknown") {
      interruptAction(entry);
      return true;
    }
    finishAction(id);
    if(message.error==="automation_not_found") {
      actionNotice("This automation no longer exists.");
      refreshAutomationDefinitions();
    } else actionNotice(String(message.error || message.message || "Automation request failed."));
    return true;
  }
  if(message.action!==action || (action==="run" && message.id!==id))return true;
  if(action==="run") {
    if(typeof message.job_id!=="string" || !message.job_id.trim() || !message.status) {
      interruptAction(entry);
      return true;
    }
    actionNotice(message.status==="queued" ? "Automation queued" : "Automation run · "+String(message.status));
  }
  finishAction(id);
  return true;
}

function startAction(id:string,action:LibraryAction["action"],enabled?:boolean) {
  if(!id || store.getState().actions[id])return;
  const requestId=crypto.randomUUID();
  trackAction({action,id,requestId,phase:"sending"});
  const type=action==="run" ? "automation:run" : action==="remove" ? "automation:remove" : "automation:update";
  if(!send({type,id,request_id:requestId,...(enabled===undefined ? {} : {enabled})})) {
    finishAction(id);
    actionNotice("Backend offline. The request was not sent.");
  }
}

export function checkAutomationRun(id:string) {
  const entry=store.getState().actions[id];
  if(entry?.action!=="run" || entry.phase==="checking")return;
  trackAction({...entry,phase:"checking"});
  if(!send({type:"automation:run:get",id,request_id:entry.requestId}))interruptAction(entry);
}

export function dismissUnknownRun(id:string) {
  const entry=store.getState().actions[id];
  if(entry?.phase==="unknown" && window.confirm("This run may already have started. Allow another run despite the risk of duplicate work?"))finishAction(id);
}

export function runAutomation(id:string) {
  startAction(id,"run");
}

export function toggleAutomation(id:string,enabled:boolean) {
  startAction(id,"update",enabled);
}

export function removeAutomation(id:string,name:string) {
  if(!store.getState().actions[id] && window.confirm(`Delete automation “${name}”?`))startAction(id,"remove");
}

export function automationKind(item: AutomationItem): "scheduled" | "event" {
  return item.trigger.type === "webhook"
    ? "event"
    : "scheduled";
}

export function relativeAutomationTime(value: number | string | null | undefined): string {
  const timestamp = Number(value || 0);
  if (!timestamp) return "Never";
  const seconds = Math.max(0, Date.now() / 1000 - timestamp);
  if (seconds < 60) return "Now";
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ago`;
  if (seconds < 604800) return `${Math.floor(seconds / 86400)}d ago`;
  return new Date(timestamp * 1000).toLocaleDateString();
}

export function useAutomationState() {
  return store.useStore();
}
