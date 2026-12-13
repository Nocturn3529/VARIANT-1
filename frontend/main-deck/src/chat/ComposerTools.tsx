import {useState, type RefObject} from "react";
import {AnchoredPopover} from "../ui/AnchoredPopover";
import {Icon, type IconName} from "../ui/Icon";
import {getSessionState} from "../state/sessionStore";
import {getChatState, getComposerRevision, notifyChat} from "./stateCore";
import {addChatPathAttachment, addPeerMention} from "./attachments";
import {useComposerPeers} from "./composerMentions";
import type {ChatAttachment} from "./types";

type ComposerTool = "add" | "mentions" | "commands";
type Tab = {id: string; title: string; url: string};

async function pickFolder(chatId: string) {
  const revision = getComposerRevision(chatId);
  try {
    const path = await window.variant1Deck?.pickFolder?.();
    const state = getChatState();
    if (!path || state.sessionId !== chatId || getSessionState().pendingAction || state.turnActive
      || state.goal.composing || getComposerRevision(chatId) !== revision) return;
    addChatPathAttachment(path, true);
  } catch {
    if (getChatState().sessionId === chatId) notifyChat("Could not open the folder picker.");
  }
}

export function ComposerTools({chatId, anchor, goal, running, expanded, onToggleEditor, tabs, attachments, onClose, onFiles, onPeerDialog,
  onCommand, onTab, onFinish}: {
  running: boolean;
  expanded: boolean;
  onToggleEditor: () => void;
  chatId: string;
  anchor: RefObject<HTMLButtonElement | null>;
  goal: boolean;
  tabs: Tab[];
  attachments: ChatAttachment[];
  onClose: () => void;
  onFinish: () => void;
  onFiles: () => void;
  onPeerDialog: () => void;
  onCommand: (name: "/goal" | "/system-status") => void;
  onTab: (tab: Tab) => void;
}) {
  const [page, setPage] = useState<ComposerTool>("add");
  const [search, setSearch] = useState("");
  const {peers, status} = useComposerPeers(chatId, page === "mentions" ? search : undefined, attachments);
  const matches = tabs.filter(tab => (tab.title + " " + tab.url).toLowerCase().includes(search.toLowerCase()));
  const title = running ? "Message tools" : page === "add" ? "Add to this message" : page === "commands" ? "Commands" : "Mention a peer or tab";
  const action = (icon: IconName, name: string, choose: () => void, hint = "", disabled = false) =>
    <button type="button" onClick={choose} disabled={disabled}>
      <Icon name={icon}/><span>{name}</span>{hint && <small>{hint}</small>}
    </button>;
  return <AnchoredPopover className="composer-tools" id="composer-tools" anchor={anchor} width={282}
    label={title} onClose={onClose} focusSelector={page === "mentions" ? "input" : `[data-page="${page}"] button:enabled`}>
    <div data-page={page} onKeyDown={event => {
      if (event.nativeEvent.isComposing || !["ArrowDown", "ArrowUp"].includes(event.key)) return;
      const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>("button:enabled,input"));
      const index = items.indexOf(event.target as HTMLElement);
      event.preventDefault();
      items[(index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length]?.focus();
    }}>
      <h2>{title}</h2>
      {page === "add" && !running && <>
        {action("attach", "Attach files", () => {onFinish(); onFiles();}, "", goal)}
        {action("folder", "Attach folder", () => {onFinish(); void pickFolder(chatId);}, "", goal || !window.variant1Deck?.pickFolder)}
        {action("peers", "Mention a peer or tab", () => setPage("mentions"), "@", goal)}
        {action("terminal", "Commands", () => setPage("commands"), "/")}
        {goal && <p>Leave Goal mode to attach context.</p>}
      </>}
      {page === "add" && action("unfold", expanded ? "Collapse editor" : "Expand editor", onToggleEditor, expanded ? "Esc" : "")}
      {page === "commands" && <>
        {action("goal", "/goal", () => onCommand("/goal"), goal ? "Leave goal mode" : "Set a goal")}
        {action("overview", "/system-status", () => onCommand("/system-status"), "System overview", goal)}
      </>}
      {page === "mentions" && <>
        <input type="search" aria-label="Find a peer or browser tab" placeholder="Find a peer or tab…" maxLength={200}
          value={search} onChange={event => setSearch(event.currentTarget.value)}/>
        <p>Mentions add context to this draft. To message another chat, open Peers.</p>
        {peers.map(peer => <button key={peer.peer_id} type="button" title={peer.peer_id} onClick={() => {
          if (addPeerMention(chatId, peer)) onFinish();
        }}><Icon name="peers"/><span>{peer.display_name}</span><small>Peer</small></button>)}
        {!peers.length && <p role="status">{status}</p>}
        {matches.map(tab => <button type="button" key={tab.id} title={tab.url} onClick={() => onTab(tab)}>
          <Icon name="browser"/><span>{tab.title || tab.url}</span><small>Browser tab</small>
        </button>)}
      </>}
      {page !== "commands" && action("peers", "Open Peers", () => {anchor.current?.focus(); onClose(); onPeerDialog();}, "Inbox and messages")}
    </div>
  </AnchoredPopover>;
}
