import {getSessionState} from "../state/sessionStore";
import type {RuntimeContext} from "../types";
import {browserCommandDiagnostics, isBrowserRecoveryAction, runWorkbenchBrowserCommand, waitForWorkbenchBrowser, workbenchBrowserTargets} from "./browserBridge";
import {findStartedDownload, isDownloadCommand} from "./browserDownloads";
import {BrowserCommandError, browserDeadline, checkBrowserRequest} from "./browserLifecycle";
import {adoptBrowserTab, allowedBrowserUrl, closeAgentRunTabs, closePreview, getPreviewState, markAgentTab, noteAgentRun, noteBrowserShown, openBrowser, reconcileAgentTabs, selectedBrowserId, selectPreview} from "./previewStore";
import {browserDetachedForOwner,isWorkbenchPaneDetached,isWorkbenchPaneVisible,revealPreviewPane,rightPanelsHidden} from "./workbenchStore";
import {browserKeyInput} from "./browserKeyboard";

let context: RuntimeContext | null = null;
let connection = "offline";
let generation = 0;
const pending = new Set<AbortController>();

export function setBrowserHostContext(next: RuntimeContext) { context = next; }

export function setBrowserHostConnection(status: string) {
  if (connection === status) return;
  connection = status; generation++;
  for (const request of pending) request.abort(new BrowserCommandError("HOST_DISCONNECTED", "Browser host connection changed; request cancelled", "connection"));
  pending.clear();
  if (typeof document !== "undefined") document.body.dataset.browserHost = status === "connected" ? "registering" : "offline";
  context?.api?.log?.(`[browser-host] connection=${status} generation=${generation}`);
  if (status === "connected") context?.send({type: "browser:host:register"});
}

const agentTabs = new Map<string, string>();

function dockHidden(tabId: string, owner: string): boolean {
  return rightPanelsHidden(owner) && !isWorkbenchPaneDetached(`preview:${tabId}`);
}

function shownToOwner(tabId: string, owner: string): boolean {
  return (browserDetachedForOwner(tabId) || owner === (getSessionState().displayedSessionId || "")) && !dockHidden(tabId, owner)
    && isWorkbenchPaneVisible(`preview:${tabId}`);
}

function showSurface(tabId: string, reason: "opening" | "activation"): boolean {
  const tab = getPreviewState().tabs.find(t => t.id === tabId);
  if (!tab || tab.target.kind !== "url") return false;
  const owner = tab.ownerChatId || "";
  if (owner !== (getSessionState().displayedSessionId || "") && !browserDetachedForOwner(tabId)) return false;
  if (reason === "activation" && dockHidden(tabId, owner)) return false;
  if (!revealPreviewPane(tabId, {fromAgent: true})) return false;
  selectPreview(tabId);
  noteBrowserShown(tabId);
  return true;
}

// An internal blank can be created by a read or connection recovery. Only
// its first real navigation counts as opening it for the person in this chat.
function opensBlankTab(tabId: string, command: Record<string, unknown>): boolean {
  if (!command.owner_chat_id || command.internal === true || (command.action !== "navigate" && command.action !== "open")) return false;
  const {tabs, pages} = getPreviewState();
  const tab = tabs.find(item => item.id === tabId);
  return !!tab && !tab.openerId && !tab.shownByAgent && tab.target.url === "about:blank"
    && (!tab.committedUrl || tab.committedUrl === "about:blank")
    && (!pages[tabId]?.url || pages[tabId].url === "about:blank")
    && allowedBrowserUrl(command.url) !== "about:blank";
}

async function readySurface(tabId: string, signal: AbortSignal, requireDocument = true): Promise<void> {
  checkBrowserRequest(signal);
  if (!await waitForWorkbenchBrowser(tabId, 5000, signal, false, requireDocument)) throw new BrowserCommandError("GUEST_NOT_READY", "Browser tab did not reach the requested readiness; navigate or reload to recover", "ready");
  checkBrowserRequest(signal);
}

async function ensureCommandSurface(command: Record<string, unknown>, signal: AbortSignal): Promise<string> {
  const requested = String(command.tab_id || command.target_id || "");
  const ownerChatId=String(command.owner_chat_id || "");
  const tabs = getPreviewState().tabs.filter(tab => tab.target.kind === "url" && (tab.ownerChatId || "") === ownerChatId);
  if (requested && !tabs.some(tab => tab.id === requested)) throw new BrowserCommandError("TAB_NOT_FOUND", "Requested browser tab is not open");
  const tabId = requested || tabs.find(tab => tab.id === agentTabs.get(ownerChatId))?.id
    || selectedBrowserId(tabs)
    || openBrowser("about:blank", {newTab: true,ownerChatId,background:true,agentRun: String(command.run_id || "")});
  agentTabs.set(ownerChatId, tabId);
  if (opensBlankTab(tabId, command)) showSurface(tabId, "opening");
  await readySurface(tabId, signal, !isBrowserRecoveryAction(String(command.action || "state")));
  return tabId;
}

export function ingestBrowserHost(message: Record<string, unknown>) {
  if (message.type === "browser:host:registered") {
    if (connection === "connected" && typeof document !== "undefined") document.body.dataset.browserHost = "registered";
    if (Array.isArray(message.active_runs)) reconcileAgentTabs(new Set(message.active_runs
      .map(run => String((run as Record<string, unknown> | null)?.run_id || "")).filter(Boolean)));
    return;
  }
  if (message.type !== "browser:host:command" || !context || connection !== "connected") return;
  const owner = context;
  const receivedGeneration = generation;
  const controller = new AbortController();
  const signal = controller.signal;
  pending.add(controller);
  const id = String(message.id || "");
  const command = message.command && typeof message.command === "object" ? {...message.command as Record<string, unknown>} : {};
  const action = String(command.action || "state");
  const ownerChatId=String(command.owner_chat_id || "");
  const runId = String(command.run_id || "");
  const targets=()=>workbenchBrowserTargets(ownerChatId);
  const started = Date.now();
  let diagnostics = browserCommandDiagnostics(command);
  const work = async () => {
    checkBrowserRequest(signal);
    const explicit=String(command.tab_id || command.target_id || "");
    const existing=getPreviewState().tabs.find(t=>t.id===explicit);
    if (existing && (existing.target.kind !== "url" || (existing.ownerChatId || "") !== ownerChatId)) {
      throw new BrowserCommandError("TAB_NOT_FOUND","Requested browser tab is not in this chat");
    }
    if (action === "cleanup_run") {
      const closed = closeAgentRunTabs(ownerChatId, runId);
      if (closed.includes(agentTabs.get(ownerChatId) || "")) agentTabs.delete(ownerChatId);
      return {ok: true, closed, tabs: targets()};
    }
    if (existing && runId) noteAgentRun(existing.id, runId);
    if (action === "mark_page") {
      const mark = String(command.mark || "");
      if (mark !== "deliverable" && mark !== "handoff") throw new BrowserCommandError("INVALID_MARK", "mark must be deliverable or handoff");
      if (!existing || existing.target.kind !== "url") throw new BrowserCommandError("TAB_NOT_FOUND", "Browser tab is not open");
      return {ok: true, marked: markAgentTab(existing.id, mark, runId), target: targets().find(tab => tab.id === existing.id)};
    }
    if (action === "keys") browserKeyInput(command.keys);
    if (isDownloadCommand(action)) {
      if (!existing) throw new BrowserCommandError("TAB_NOT_FOUND","Downloads require an open tab in this chat");
      return runWorkbenchBrowserCommand({...command, tab_id:existing.id}, {signal});
    }
    if (action === "new_page") {
      const created = Date.now();
      // Present a new page once, before waiting for any network activity.
      // A later user hide must win even if the page is still loading.
      const displayed = ownerChatId === (getSessionState().displayedSessionId || "");
      // The legacy webview host needs its first page on screen for native input.
      // Unscoped retained guests still support explicit background capture.
      const unscoped = (command.visible === true || !owner.api?.workbenchBrowser) && !rightPanelsHidden(ownerChatId);
      const reveal = !existing && command.internal !== true && displayed && (!!ownerChatId || unscoped);
      const url = String(command.url || "about:blank");
      const tabId = explicit || openBrowser(url, {newTab: true, ownerChatId, background: !reveal, agentRun: runId});
      if (explicit && !existing) adoptBrowserTab(tabId, url, ownerChatId, !reveal, runId);
      command.tab_id = tabId; agentTabs.set(ownerChatId, tabId);
      if (reveal || (!existing && command.internal !== true && ownerChatId && browserDetachedForOwner(tabId))) {
        showSurface(tabId, "opening");
      }
      try { await readySurface(tabId, signal); }
      catch (error) {
        const download = await findStartedDownload(tabId, url, created, signal);
        if (!download) throw error;
      }
      diagnostics = browserCommandDiagnostics(command);
      return {ok: true, shown: shownToOwner(tabId, ownerChatId), target: targets().find(tab => tab.id === tabId), tabs: targets()};
    }
    if (action === "close_page") {
      const tabId = String(command.tab_id || command.target_id || "");
      if (tabId) closePreview(tabId);
      return {ok: true, tabs: targets()};
    }
    if (action === "activate_page") {
      const tabId = String(command.tab_id || command.target_id || "");
      if (!getPreviewState().tabs.some(tab => tab.id === tabId && tab.target.kind === "url")) throw new BrowserCommandError("TAB_NOT_FOUND", "Browser tab is not open");
      agentTabs.set(ownerChatId, tabId);
      const shown = command.visible === true && showSurface(tabId, "activation");
      await readySurface(tabId, signal, false);
      diagnostics = browserCommandDiagnostics(command);
      return {ok: true, shown: shown && shownToOwner(tabId, ownerChatId),
        target: targets().find(tab => tab.id === tabId), tabs: targets()};
    }
    if (action === "tabs") return {ok: true, tabs: targets()};
    command.tab_id = await ensureCommandSurface(command, signal);
    if (runId) noteAgentRun(String(command.tab_id), runId);
    diagnostics = browserCommandDiagnostics(command);
    return runWorkbenchBrowserCommand(command, {signal});
  };
  return browserDeadline(work(), 25000, "request", signal).catch(error => {
    const code = error instanceof BrowserCommandError ? error.code : "BROWSER_COMMAND_FAILED";
    const phase = error instanceof BrowserCommandError ? error.phase : action;
    const detail = error instanceof Error ? error.message : String(error);
    return {ok: false, code, phase, error: `${detail} [${code}; ${phase}; guest=${diagnostics.guest_generation ?? "?"}; document=${diagnostics.document_generation ?? "?"}; host=${receivedGeneration}]`};
  }).then(result => {
    const receipt = {...result, diagnostics: {...diagnostics, host_generation: receivedGeneration, elapsed_ms: Date.now() - started, end: browserCommandDiagnostics(command)}};
    const current = receivedGeneration === generation && connection === "connected" && !signal.aborted;
    if (current) owner.send({type: "browser:host:result", id, result: receipt});
    owner.api?.log?.(`[browser-host] ${JSON.stringify({id, action, ...receipt.diagnostics, ok: result.ok, delivered: current, ...("code" in result ? {code: result.code} : {})})}`);
  }).finally(() => { pending.delete(controller); controller.abort(); });
}
