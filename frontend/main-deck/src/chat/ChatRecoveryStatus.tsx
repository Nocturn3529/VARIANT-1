import {dismissRecoveryNotice} from "./recovery";
import {resumeOrphanedTask, useChatState} from "../chatStore";
import {useSessionState} from "../state/sessionStore";
import {ChatNotice} from "./ChatNotice";

export function ChatRecoveryStatus() {
  const chat = useChatState(), task = chat.orphanedTask;
  const navigating = !!useSessionState().pendingAction;
  const owner = String(task?.session_id || task?.chat_id || "");
  if (!task || !owner || owner !== chat.sessionId || chat.turnActive) return null;
  return <ChatNotice icon="clock" title="Interrupted task" detail={String(task.goal || "Saved checkpoint available.")}
    className="chat-recovery-banner" dismissLabel="Dismiss recovery notice" onDismiss={dismissRecoveryNotice}>
    <button type="button" disabled={!chat.connected || navigating} onClick={resumeOrphanedTask}>Resume task</button>
  </ChatNotice>;
}
