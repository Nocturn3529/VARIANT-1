import {ChatComposer} from "./chat/ChatComposer";
import {lazy} from "react";
import {LazySurface} from "./ui/LazySurface";
import {ChatBrowserStatus} from "./chat/ChatBrowserStatus";
import {ChatRecoveryStatus} from "./chat/ChatRecoveryStatus";
import {ChatMessageList} from "./chat/ChatMessageList";
import {ChatNotice} from "./chat/ChatNotice";
import {useChatSelection} from "./chatStore";
import {useHistoryMatch} from "./state/sessionStore";

const Handoff = lazy(() => import("./deferred/destinations").then(module => ({default: module.ChatHandoffStatus})));

function ChatHandoffStatus() {
  const required = useChatSelection(state => !!state.runtime?.nativeHandoff);
  return required ? <LazySurface label="Python tool recovery" fallback={null}><Handoff/></LazySurface> : null;
}

function TurnError() {
  const error = useChatSelection(state => state.lastError);
  const sessionId = useChatSelection(state => state.sessionId);
  const match = useHistoryMatch();
  if (!error || (match?.hit.id === sessionId && match?.window)) return null;
  return <ChatNotice key={JSON.stringify([sessionId, error])} icon="error" tone="error" className="chat-turn-error"
    title={error} label="Task error" dismissLabel="Dismiss task error"/>;
}

export function ChatDestination() {
  return <>
    <ChatMessageList/>
    <ChatComposer>
      <TurnError/>
      <ChatHandoffStatus/>
      <ChatBrowserStatus/>
      <ChatRecoveryStatus/>
    </ChatComposer>
  </>;
}

export default ChatDestination;
