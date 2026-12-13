import {dockChat, openDetachedChat, useChatWindows} from "../workbench/chatWindowStore";
import {focusChat,openChatView,chatViewId,useChatViews} from "../workbench/chatViewStore";
import {chooseChatProject,useChatProjects} from "../state/chatProjectStore";
import {macKeyboard} from "../ui/keyboardShortcuts";
import {Icon} from "../ui/Icon";
import {getCachedChatState, getDisplayedChatState, subscribe} from "../chat/stateCore";
import {focusMainComposer, useSurfaceDocument} from "../ui/SurfaceDocument";
import {createPortal} from "react-dom";
import {useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore} from "react";
import {
  deleteSessionConfirmed,
  renameSession,
  requestNewSession,
  setOpenSessionMenu,
  setSessionArchived,
  setSessionPinned,
  setSessionSearchQuery,
  openHistoryMatch, getSessionState,
  retrySessionNavigation,
  returnToDisplayedSession,
  useSessionState,
  type SessionSummary,
  type SessionSearchHit,
} from "../state/sessionStore";
import {closeMobileHistory, navigateTo} from "../state/appStore";
import {EmptyState} from "../ui/EmptyState";
import {ConfirmDialog} from "../ui/ConfirmDialog";
import {TextInputDialog} from "../ui/TextInputDialog";
import {useQuestionChatIds} from "../state/clarificationStore";

function groupFor(session: SessionSummary): string {
  if (session.archived) return "Archived";
  if (session.pinned) return "Pinned";
  const raw = Number(session.updatedAt || 0);
  const time = raw > 1e12 ? raw : raw * 1000;
  const age = Date.now() - time;
  if (!time || age < 86400_000) return "Today";
  if (age < 7 * 86400_000) return "Previous 7 days";
  return "Older";
}

function SessionMenu({
  session,
  position,
  returnFocus,
  onRename,
  onRequestDelete,
}: {
  session: SessionSummary;
  position: {left: number; top: number};
  returnFocus: HTMLButtonElement | null;
  onRename: () => void;
  onRequestDelete: () => void;
}) {
  const primary = useSessionState().displayedSessionId === session.id;
  const tiled = useChatViews().some(row => row.id === session.id);
  const detached = useChatWindows().windows.some(row => row.chat_id === session.id);
  const ownerDocument = useSurfaceDocument();
  const ownerWindow = ownerDocument.defaultView || window;
  const menuRef = useRef<HTMLDivElement>(null);
  const restoreFocusRef = useRef(false);
  const [measuredPosition, setMeasuredPosition] = useState<{left: number; top: number; placement: "top" | "bottom"}>({...position, placement: "bottom"});

  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!menu) return;
    const place = () => {
      // Use layout dimensions so the opening scale animation cannot eat the edge gutter.
      const rect = menu.getBoundingClientRect();
      const width = Math.max(menu.offsetWidth, rect.width);
      const height = Math.max(menu.offsetHeight, rect.height);
      const anchor = returnFocus?.getBoundingClientRect();
      const rawTop = anchor ? anchor.bottom + 4 : position.top;
      const top = Math.max(8, Math.min(rawTop, ownerWindow.innerHeight - height - 8));
      const placement: "top" | "bottom" = anchor && top < anchor.top ? "top" : "bottom";
      const next = {
        left: Math.max(8, Math.min((anchor?.right ?? position.left) - width, ownerWindow.innerWidth - width - 8)),
        top,
        placement,
      };
      setMeasuredPosition(previous => previous.left === next.left && previous.top === next.top && previous.placement === next.placement ? previous : next);
    };
    const resize = new ResizeObserver(place);
    resize.observe(menu); ownerWindow.addEventListener("resize", place); ownerWindow.addEventListener("scroll", place, true);
    place();
    return () => {resize.disconnect();ownerWindow.removeEventListener("resize", place);ownerWindow.removeEventListener("scroll", place, true);};
  }, [returnFocus, position.left, position.top, ownerWindow]);

  useEffect(() => {
    const closeFromPointer = () => setOpenSessionMenu(null);
    ownerDocument.addEventListener("pointerdown", closeFromPointer);
    requestAnimationFrame(() => {
      menuRef.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
    });
    return () => {
      ownerDocument.removeEventListener("pointerdown", closeFromPointer);
      if (restoreFocusRef.current && returnFocus?.isConnected) {
        requestAnimationFrame(() => returnFocus.focus());
      }
    };
  }, [returnFocus, ownerDocument]);

  const close = (restoreFocus = true) => {
    restoreFocusRef.current = restoreFocus;
    setOpenSessionMenu(null);
  };

  const activate = (action: () => void) => {
    action();
    close();
  };

  function rename() {
    onRename();
    close(false);
  }

  return createPortal(
    <div
      ref={menuRef}
      id="runtime-session-menu"
      className="runtime-session-menu deck-pop"
      data-placement={measuredPosition.placement}
      role="menu"
      style={{left: measuredPosition.left, top: measuredPosition.top}}
      onPointerDown={event => event.stopPropagation()}
      onKeyDown={event => {
        const items = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
        const current = items.indexOf(ownerDocument.activeElement as HTMLButtonElement);
        let next = current;
        if (event.key === "ArrowDown") next = (current + 1 + items.length) % items.length;
        else if (event.key === "ArrowUp") next = (current - 1 + items.length) % items.length;
        else if (event.key === "Home") next = 0;
        else if (event.key === "End") next = items.length - 1;
        else if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          close();
          return;
        } else if (event.key === "Tab") {
          event.preventDefault();
          event.stopPropagation();
          close();
          return;
        } else return;
        event.preventDefault();
        items[next]?.focus();
      }}
    >
      {detached ? <button className="runtime-session-menu__item" role="menuitem" onClick={() => activate(() => openChatView(session.id, session.title))}>Dock chat</button> : <>
        {!primary && (tiled ? <button className="runtime-session-menu__item" role="menuitem" onClick={() => activate(() => focusChat(session.id))}>Focus chat</button> : <>
          <button className="runtime-session-menu__item" role="menuitem" onClick={() => activate(() => openChatView(session.id, session.title, "right"))}>Open beside</button>
          <button className="runtime-session-menu__item" role="menuitem" onClick={() => activate(() => openChatView(session.id, session.title, "bottom"))}>Open below</button>
        </>)}
        {window.variant1Deck?.openChatWindow && <button className="runtime-session-menu__item" role="menuitem" onClick={() => activate(() => void openDetachedChat(session.id, session.title))}>Detach chat</button>}
      </>}
      <button className="runtime-session-menu__item" role="menuitem" type="button" onClick={rename}>
        Rename
      </button>
      <button
        className="runtime-session-menu__item"
        role="menuitem"
        type="button"
        onClick={() => activate(() => setSessionPinned(session.id, !session.pinned))}
      >
        {session.pinned ? "Unpin" : "Pin"}
      </button>
      <button
        className="runtime-session-menu__item"
        role="menuitem"
        type="button"
        onClick={() => activate(() => setSessionArchived(session.id, !session.archived))}
      >
        {session.archived ? "Unarchive" : "Archive"}
      </button>
      <button
        className="runtime-session-menu__item runtime-session-menu__item--danger"
        role="menuitem"
        type="button"
        onClick={() => {
          onRequestDelete();
          close(false);
        }}
      >
        Delete
      </button>
    </div>,
    returnFocus?.closest(".workbench-group") || ownerDocument.body,
  );
}

function SessionActivity({id}: {id: string}) {
  // Background turns can pause while another conversation is displayed.
  // Subscribe only to the small status shown here, never to the token stream.
  const label = useSyncExternalStore(subscribe, () => {
    if (!getDisplayedChatState().connected) return "Reconnecting";
    const chat = getCachedChatState(id);
    if (chat?.stopPending) return "Stopping";
    if (chat?.pause?.state === "paused") return "Paused";
    if (chat?.pause?.state === "pausing") return "Pausing";
    return "Working";
  });
  if (label !== "Working") return <span className="history-item__status" role="img" aria-label={label} title={label}>
    <Icon name={label === "Reconnecting" ? "refresh" : label === "Stopping" ? "stop" : "pause"}/>
  </span>;
  return <span className="history-pulse" role="img" aria-label="Working" title="Agent working">
    <i/><i/><i/><i/><i/><i/><i/><i/>
  </span>;
}

function SessionButton({
  session,
  active,
  working,
  hasQuestion = false,
  menuOpen = false,
  onMenu,
  search,
}: {
  session: SessionSummary;
  active: boolean;
  working: boolean;
  hasQuestion?: boolean;
  menuOpen?: boolean;
  onMenu: (button: HTMLButtonElement) => void;
  search?: {hit: SessionSearchHit; index: number};
}) {
  const title = session.title || "New chat";
  return <div
    className={`history-item${active ? " active" : ""}${working ? " history-item--working" : ""}`}
    draggable
    onDragStart={event=>{event.dataTransfer.effectAllowed="move";event.dataTransfer.setData("application/x-variant1-pane",chatViewId(session.id));}}
    data-session-id={session.id}
    data-working={working ? "1" : undefined}
    data-needs-answer={hasQuestion ? "1" : undefined}
    title={title}
  >
    <button
      className="history-item__select"
      type="button"
      aria-current={active ? "true" : undefined}
      onClick={() => {
        if (search) dockChat(session.id, () => {
          if (getSessionState().searchResults?.[search.index] === search.hit) openHistoryMatch(search.index);
        });
        else focusChat(session.id);
        closeMobileHistory();
      }}
    >
      {search ? <span className="history-item__match"><span className="history-item__title">{title}</span>
        <small>{search.hit.kind === "title" ? "Conversation title" : search.hit.role === "user" ? "Input" : "VARIANT-1"}{search.hit.snippet ? " · " + search.hit.snippet : ""}</small>
      </span> : <span className="history-item__title">{title}</span>}
      {hasQuestion ? <span className="history-item__question" role="img" aria-label="Answer needed" title="Answer needed">?</span>
        : working ? <SessionActivity id={session.id}/> : null}
    </button>
    <button
      type="button"
      className="history-item__menu"
      aria-label={`Actions for ${title}`}
      aria-haspopup="menu"
      aria-expanded={menuOpen}
      onClick={event => onMenu(event.currentTarget)}
    >
      <Icon name="more"/>
    </button>
  </div>;
}

export function HistoryRail() {
  const sessionState = useSessionState();
  const questionChats = useQuestionChatIds();
  const [menuPosition, setMenuPosition] = useState({left: 8, top: 8});
  const [menuTrigger, setMenuTrigger] = useState<HTMLButtonElement | null>(null);
  const [deleting, setDeleting] = useState<SessionSummary | null>(null);
  const [renaming, setRenaming] = useState<SessionSummary | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const projectState=useChatProjects();
  const order = ["Pinned", "Today", "Previous 7 days", "Older", "Archived"];
  const groups = useMemo(() => {
    const projects=new Map<string,{label:string;items:SessionSummary[]}>();
    const unbound:SessionSummary[]=[];
    for(const item of sessionState.items) {
      const project=projectState.projects[item.id] !== undefined ? projectState.projects[item.id] : item.project;
      if(item.archived || !project){unbound.push(item);continue;}
      const group=projects.get(project.root) || {label:project.name,items:[]};group.items.push(item);projects.set(project.root,group);
    }
    return [...projects.entries()].map(([root,g])=>({...g,key:root})).concat(order.map(label=>({key:label,label,items:unbound.filter(item=>groupFor(item)===label)})).filter(g=>g.items.length));
  }, [sessionState.items,projectState.projects]);
  const openSession = sessionState.items.find(
    item => item.id === sessionState.openMenuId,
  );

  function openMenu(session: SessionSummary, button: HTMLButtonElement) {
    const rect = button.getBoundingClientRect();
    setMenuPosition({left: rect.right, top: rect.bottom + 4});
    setMenuTrigger(button);
    setOpenSessionMenu(session.id);
  }

  return <>
    <div className="history-panel__brand-slot"/>
    <div className="history-panel__header">
      <div>
        <span className="eyebrow">History</span>
        <h1>Agent sessions</h1>
      </div>

    </div>

    <button
      className="new-chat-button"
      type="button"
      id="new-chat"
      onClick={() => {
        if (requestNewSession()) {
          focusMainComposer();
          closeMobileHistory();
        }
      }}
    >
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>
      <span>New chat</span>
      <kbd>{macKeyboard() ? "⌘ N" : "Ctrl N"}</kbd>
    </button>

    <button type="button" className="history-utility-button" aria-haspopup="dialog" onClick={() => navigateTo("automations")}>
      <svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="8"/><path d="M12 7v5l3 2"/></svg><span>Automations</span>
    </button>

    <button className="history-utility-button" disabled={!sessionState.displayedSessionId || !!projectState.pending[sessionState.displayedSessionId]} onClick={()=>void chooseChatProject(sessionState.displayedSessionId || "")}><Icon name="folder"/><span>Choose project folder</span></button>
    {sessionState.displayedSessionId && projectState.errors[sessionState.displayedSessionId] ? <p role="alert">{projectState.errors[sessionState.displayedSessionId]}</p>:null}

    <label className="history-search" htmlFor="history-search-input">
      <svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="m20 20-4-4"/></svg>
      <input
        ref={searchRef}
        id="history-search-input"
        type="search"
        placeholder="Search conversations"
        autoComplete="off"
        value={sessionState.searchQuery}
        onChange={event => setSessionSearchQuery(event.target.value)}
      />
    </label>

    <div className="history-scroll scroll-fade-y" id="history-list" data-fixture-root="history">
      {sessionState.navigationError ? <section role="alert" className="history-group">
        <p>{sessionState.navigationError}</p>
        <button type="button" className="history-utility-button" onClick={retrySessionNavigation}>Retry opening</button>
        {sessionState.displayedSessionId ? <button type="button" className="history-utility-button" onClick={returnToDisplayedSession}>Return to visible chat</button> : null}
      </section> : null}
      {sessionState.loading ? <EmptyState title="Loading conversations…" /> : null}
      {!sessionState.loading && sessionState.error
        ? <EmptyState title={sessionState.error} />
        : null}
      {!sessionState.loading && !sessionState.error && sessionState.searchQuery.trim()
        ? <section className="history-group" data-group="Search results">
            <h2>Search results</h2>
            {(sessionState.searchResults || []).map((hit,index) => <SessionButton
              key={hit.nodeId || `${hit.id}-${hit.ts}-${index}`}
              session={hit}
              search={{hit,index}}
              active={sessionState.historyMatch?.index === index && hit.id === sessionState.displayedSessionId}
              working={sessionState.workingSessionIds.includes(hit.id)}
              hasQuestion={questionChats.includes(hit.id)}
              menuOpen={hit.id === sessionState.openMenuId}
              onMenu={button => openMenu(hit, button)}
            />)}
            {sessionState.searchResults?.length === 0
              ? <EmptyState title="No matching conversations" />
              : null}
          </section>
        : <>
            {groups.map(group => <section className="history-group" data-group={group.label} key={group.key}>
              <h2 title={group.key}>{group.label}</h2>
              {group.items.map(session => <SessionButton
                key={session.id}
                session={session}
                active={session.id === sessionState.displayedSessionId}
                working={sessionState.workingSessionIds.includes(session.id)}
                hasQuestion={questionChats.includes(session.id)}
                menuOpen={session.id === sessionState.openMenuId}
                onMenu={button => openMenu(session, button)}
              />)}
            </section>)}
          </>}
      {!sessionState.loading
        && !sessionState.error
        && !sessionState.searchQuery.trim()
        && !sessionState.items.length
        ? <EmptyState title="No conversations yet" />
        : null}
    </div>

    {openSession
      ? <SessionMenu session={openSession} position={menuPosition} returnFocus={menuTrigger} onRename={() => setRenaming(openSession)} onRequestDelete={() => setDeleting(openSession)}/>
      : null}
    {deleting ? <ConfirmDialog
      title="Delete conversation"
      message={`Remove "${deleting.title || "New chat"}" from chat history?`}
      detail="Deleting the original chat also removes its branches from history. Running work in the removed chats stops. Stored messages and some execution records stay on this device."
      confirmLabel="Delete"
      doneLabel="Deleted"
      danger
      workingLabel="Deleting…"
      onConfirm={() => deleteSessionConfirmed(deleting.id)}
      onCancel={() => setDeleting(null)}
    /> : null}
    {renaming ? <TextInputDialog title="Rename conversation" label="Title" initialValue={renaming.title || "New chat"}
      returnFocus={menuTrigger} onSubmit={title => renameSession(renaming.id, title)} onClose={() => setRenaming(null)}/> : null}
  </>;
}
