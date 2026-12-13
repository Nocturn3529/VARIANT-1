import {forgetPeerChat} from "../peers/peerStore";
import {disposeTerminalChat} from "../context/terminalStore";
import {forgetChatPreviews} from "../workbench/previewStore";
import {forgetChatWorkbench} from "../workbench/workbenchStore";
import {detachedChatId} from "../runtime/viewIdentity";
import {forgetDeletedChatState} from "../chat/stateCore";

export function releaseDeletedChat(chatId:string):void {
  forgetDeletedChatState(chatId);
  forgetPeerChat(chatId);
  const detached=detachedChatId();
  if(detached){if(detached===chatId){disposeTerminalChat(chatId);window.variant1Deck?.close?.();}return;}
  const previews=forgetChatPreviews(chatId);
  forgetChatWorkbench(chatId,previews);
  disposeTerminalChat(chatId);
  void window.variant1Deck?.manageChatWindow?.(chatId,"close").catch(()=>{ });
}
