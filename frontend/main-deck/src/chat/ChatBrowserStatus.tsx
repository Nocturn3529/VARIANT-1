import {useEffect, useState} from "react";
import {detachedChatId} from "../runtime/viewIdentity";
import {selectOrOpenBrowser} from "../workbench/previewStore";
import {revealPreviewPane} from "../workbench/workbenchStore";
import {useChatSelection} from "../chatStore";
import {observeBrowserChat, refreshBrowserChat, resolveBrowserOperation, useBrowserSettings,
  browserNoticeKey, dismissBrowserNotice, type BrowserReadiness} from "../browserSettingsStore";
import {navigateTo, selectSettingsCategory} from "../state/appStore";
import {Button} from "../ui/Button";
import {Icon} from "../ui/Icon";
import {ChatNotice} from "./ChatNotice";

export const BROWSER_STATE_LABELS: Record<BrowserReadiness, string> = {
  idle: "Browser not started", selection_required: "Choose a browser profile", login_required: "Browser sign-in needed",
  profile_locked: "Browser profile locked", connection_failed: "Browser connection failed", connecting: "Connecting browser…",
  ready: "Browser ready", cancelled: "Browser request cancelled", unknown: "Browser status unavailable",
};

export function BrowserReadinessActions({chatId, showSelection = true, compact = false}: {
  chatId: string; showSelection?: boolean; compact?: boolean;
}) {
  const settings = useBrowserSettings();
  const chat = settings.chats[chatId];
  const pending = !!settings.pending[`resolve:${chatId}`] || !!settings.pending[`selection:${chatId}`];
  if (!chat) return null;
  return <div className="browser-state-actions">
    {chat.selection.mode === "embedded" && !detachedChatId() && <Button tone="quiet"
      onClick={() => revealPreviewPane(selectOrOpenBrowser(chatId))}>
      {compact ? "Open browser" : "Open this chat's browser"}
    </Button>}
    {showSelection && chat.actions.includes("select_profile") && <Button tone="quiet" disabled={!settings.connected || pending} onClick={() => {
      selectSettingsCategory("browser"); navigateTo("settings");
    }}>{compact ? "Settings" : "Browser settings"}</Button>}
    {chat.pending_operation_id && chat.actions.includes("retry") && <Button tone="quiet" disabled={!settings.connected || pending}
      onClick={() => resolveBrowserOperation(chatId, "retry")}>
      {pending ? "Checking…" : compact ? "Retry" : "Retry connection"}
    </Button>}
    {chat.pending_operation_id && chat.actions.includes("cancel") && <Button tone="quiet" disabled={!settings.connected || pending}
      onClick={() => resolveBrowserOperation(chatId, "cancel")}>{compact ? "Cancel" : "Cancel browser request"}</Button>}
    {!compact && settings.errors[`resolve:${chatId}`] && <span role="alert">{settings.errors[`resolve:${chatId}`]}</span>}
  </div>;
}

export function ChatBrowserStatus() {
  const chatId = useChatSelection(state => state.sessionId);
  const settings = useBrowserSettings();
  useEffect(() => { observeBrowserChat(chatId); return () => observeBrowserChat(null); }, [chatId]);
  const chat = chatId ? settings.chats[chatId] : undefined;
  const readError = settings.errors[`state:${chatId}`];
  const error = readError || (chat?.pending_operation_id && settings.errors[`resolve:${chatId}`]);
  // Brief startup and reconnection are routine. A repeated snapshot of the
  // same launch must neither restart the grace period nor start a polling loop.
  const connecting = settings.connected && chat?.state === "connecting" && !chat.pending_operation_id
    ? JSON.stringify([chatId, chat.browser_session_id, chat.selection.mode]) : "";
  const [slow, setSlow] = useState("");
  useEffect(() => {
    setSlow("");
    if (!connecting || !chatId) return;
    const show = setTimeout(() => setSlow(connecting), 2500);
    const check = setTimeout(() => refreshBrowserChat(chatId), 15000);
    return () => { clearTimeout(show); clearTimeout(check); };
  }, [connecting, chatId]);

  if (!chatId || !settings.connected || settings.dismissed[chatId] === browserNoticeKey(chatId)) return null;
  if (!error && (!chat || ["idle", "ready", "cancelled"].includes(chat.state) || (connecting && slow !== connecting))) return null;
  const checking = !!settings.pending[`state:${chatId}`];
  const title = readError ? "Couldn't check browser" : chat ? BROWSER_STATE_LABELS[chat.state] : "Browser status unavailable";
  return <ChatNotice key={chatId} icon="browser" className="chat-browser-status" label="Browser activity"
    title={title} detail={error || chat?.message} foldDetail={!error} tone={error || chat?.state === "connection_failed" ? "error" : connecting ? "neutral" : "warning"}
    dismissLabel="Dismiss browser notice" onDismiss={() => dismissBrowserNotice(chatId)}>
    <BrowserReadinessActions chatId={chatId} compact/>
    <button type="button" className="chat-notice__icon" disabled={checking} aria-label={checking ? "Checking connection" : "Check connection"}
      aria-busy={checking} title="Check connection" onClick={() => refreshBrowserChat(chatId)}><Icon name="refresh"/></button>
  </ChatNotice>;
}
