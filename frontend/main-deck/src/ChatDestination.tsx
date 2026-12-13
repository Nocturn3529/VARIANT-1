import {ChatComposer} from "./chat/ChatComposer";
import {ChatBrowserStatus} from "./chat/ChatBrowserStatus";
import {ChatRecoveryStatus} from "./chat/ChatRecoveryStatus";
import {ChatMessageList} from "./chat/ChatMessageList";
import {ChatNotice} from "./chat/ChatNotice";
import {useChatSelection} from "./chatStore";
import {useHistoryMatch} from "./state/sessionStore";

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
      <ChatBrowserStatus/>
      <ChatRecoveryStatus/>
    </ChatComposer>
  </>;
}

export default ChatDestination;
