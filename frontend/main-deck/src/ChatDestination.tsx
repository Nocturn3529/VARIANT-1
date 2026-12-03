import {ChatComposer} from "./chat/ChatComposer";
import {ChatBrowserStatus} from "./chat/ChatBrowserStatus";
import {ChatRecoveryStatus} from "./chat/ChatRecoveryStatus";
import {ChatMessageList} from "./chat/ChatMessageList";

export function ChatDestination() {

  return <>
    <div className="chat-notices"><ChatBrowserStatus/><ChatRecoveryStatus/></div>
    <ChatMessageList />
    <ChatComposer />
  </>;
}

export default ChatDestination;
