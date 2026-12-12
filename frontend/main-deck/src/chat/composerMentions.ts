import {useEffect} from "react";
import {peerRequestKey, requestPeer, usePeers} from "../peers/peerStore";
import type {ChatAttachment} from "./types";

// The directory is read only after an explicit @ or menu action. Inboxes stay in the Peers dialog.
export function useComposerPeers(chatId: string | null, search: string | undefined, attachments: ChatAttachment[]) {
  const state = usePeers();
  const scope = state.scopes[chatId || ""];
  const query = search?.trim().slice(0, 200);
  const enabled = !!chatId && query !== undefined && state.connected;
  const read = state.requests[peerRequestKey(chatId || "", {operation: "list"})];
  useEffect(() => {
    if (!enabled) return;
    const timer = window.setTimeout(() => requestPeer(chatId, {operation: "list", query}), 120);
    return () => window.clearTimeout(timer);
  }, [enabled, query, chatId, scope?.changed]);
  const peers = enabled && scope?.query === query
    ? scope.peerIds.map(id => state.peers[id]).filter(peer => peer && peer.peer_id !== scope.peerId && peer.chat_id !== chatId
      && !attachments.some(item => item.id === "peer:" + peer.peer_id))
    : [];
  return {peers, status: !state.connected ? "Reconnect to find peers." : read?.error?.message
    || (scope?.query !== query || read?.phase === "pending" ? "Finding peers…" : "No matching peers.")};
}
