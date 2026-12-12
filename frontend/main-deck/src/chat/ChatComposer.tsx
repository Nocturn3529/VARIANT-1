import {Icon, type IconName} from "../ui/Icon";
import {Tip} from "../ui/Tip";
import {
  lazy,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type RefObject,
} from "react";
import {
  addChatFiles,
  cancelChatTurn,
  notifyChat,
  removeChatAttachment,
  setChatDraft,
  useChatSelection,
  shallowChatSelection,
  getChatState,
  type ChatAttachment,
} from "../chatStore";
import {cancelMic, toggleMic, useMicState} from "../state/micStore";
import {
  requestSessionContext,
  modelBlockReason,
  getContextForSession,
  changeSessionSettings,
  dismissSettingsError,
  useSessionContextState,
  type SessionContextState,
} from "../sessionContextStore";
import {ClarificationCard} from "./ClarificationCard";
import {getSessionState,useSessionState} from "../state/sessionStore";
import {addBrowserReference, removeBrowserReference, setChatDelivery, submitUserInput} from "./composer";
import type {ChatBrowserReference} from "./types";
import {keepBrowserTab, usePreviewState} from "../workbench/previewStore";
import {workbenchBrowserTargets} from "../workbench/browserBridge";
import {useAppState} from "../state/appStore";
import {openLocalEngine, useLocalEngine} from "../localEngine";
import {getComposerRevision,turnApi} from "./stateCore";
import {keepUnsentCopy, retryDeliveryCheck} from "./executionRecovery";
import {currentPause,requestChatPause} from "./pause";
import {ActivityDock} from "./ActivityDock";
import {goalCommandDraft} from "./goalCommand";
import {setGoalComposing} from "./goals";
import {goalLength, MAX_GOAL_OBJECTIVE} from "../protocol/goals";
import {ComposerGoalStatus,GoalReplaceDialog} from "./ComposerGoal";
import {queueAdmissionPending} from "./inputQueue";
import {addPeerMention, invalidatePendingChatAttachments} from "./attachments";
import {useComposerPeers} from "./composerMentions";
import type {ComposerTool} from "./ComposerTools";
import {
  ModelPickerControl,
  reasoningEffortLabel,
  type ComposerModelSelection,
} from "./ModelPicker";
import {MicGlyph} from "./ComposerMotion";
import {PeerControl} from "../peers/PeerControl";
import {LazySurface} from "../ui/LazySurface";
import {openModelSetup, useModelSetup} from "../state/modelSetup";

const ComposerTools = lazy(() => import("../deferred/destinations").then(module => ({default: module.ComposerTools})));
const ComposerContextPanel = lazy(() => import("../deferred/destinations").then(module => ({default: module.ComposerContextPanel})));

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

function chipIcon(item: ChatAttachment): IconName {
  if (item.kind === "image") return "image";
  if (item.kind === "folder" || item.mime === "inode/directory") return "folder";
  if (item.kind === "peer") return "peers";
  if (/\.(tsx?|jsx?|py|rs|go|java|cpp|html)$/i.test(item.name)) return "code";
  return "file";
}

function ComposerChips({attachments, references, disabled}: {attachments: ChatAttachment[]; references: ChatBrowserReference[]; disabled: boolean}) {
  if (!attachments.length && !references.length) return null;
  return <div className="composer__chips" id="composer-chips">
    {references.map(item => (
      <button
        key={`tab:${item.tabId}`}
        type="button"
        className="context-chip context-chip--tab"
        onClick={() => { if (!disabled) removeBrowserReference(item.tabId); }}
        title={disabled ? item.url : `Remove mention of ${item.url}`}
        disabled={disabled}
        aria-label={`Remove mention ${item.title || item.url}`}
      >
        <Icon className="context-chip__icon" name="browser"/>
        <span className="context-chip__label">{item.title || item.url}</span>
        <Icon name="close" className="context-chip__remove"/>
      </button>
    ))}
    {attachments.map(item => (
      <button
        key={item.id}
        type="button"
        className={`context-chip${item.kind === "image" ? " context-chip--image" : ""}`}
        onClick={() => { if (!disabled) removeChatAttachment(item.id); }}
        title={`${item.kind === "peer" ? item.text : item.path || item.name}${item.size ? " · " + formatBytes(item.size) : ""}`}
        disabled={disabled}
        aria-label={`Remove ${item.kind === "peer" ? "mention" : "attachment"} ${item.name}`}
      >
        {item.kind === "image" && item.previewUrl
          ? <img className="context-chip__thumb" src={item.previewUrl} alt="" />
          : <Icon className="context-chip__icon" name={chipIcon(item)}/>}
        <span className="context-chip__label">{item.name}</span>
        <Icon name="close" className="context-chip__remove"/>
      </button>
    ))}
  </div>;
}

const COMPOSER_COMMANDS = [
  {
    name: "/system-status",
    description: "Show current device resource status",
  },
  {
    name: "/goal",
    description: "Set a goal for VARIANT-1 to keep working toward",
  },
] as const;

type ComposerCommand = (typeof COMPOSER_COMMANDS)[number];

type ComposerMenuItem = {key: string; name: string; description: string};

function ComposerCommandMenu({
  items,
  label,
  onChoose,
  activeIndex,
  onHighlight,
}: {
  items: readonly ComposerMenuItem[];
  label: string;
  onChoose: (index: number) => void;
  activeIndex: number;
  onHighlight: (index:number) => void;
}) {
  if (!items.length) return null;

  return <div
    className="composer-command-menu"
    id="composer-command-menu"
    role="listbox"
    aria-label={label}
  >
    {items.map((command,index) => (
      <button
        type="button"
        role="option"
        id={`composer-command-${index}`}
        aria-selected={index===activeIndex}
        tabIndex={-1}
        key={command.key}
        onMouseDown={event => event.preventDefault()}
        onClick={() => onChoose(index)}
        onMouseEnter={() => onHighlight(index)}
      >
        <strong>{command.name}</strong>
        <span>{command.description}</span>
      </button>
    ))}
  </div>;
}

function ContextMeter({
  context,
  sessionId,
  open,
  buttonRef,
  onToggle,
  onClose,
}: {
  context: SessionContextState;
  sessionId: string | null;
  open: boolean;
  buttonRef: RefObject<HTMLButtonElement | null>;
  onToggle: () => void;
  onClose: () => void;
}) {
  const measured=context.status==="ready" && !!context.contextLimitTokens;
  const dominantCategory = context.categories.reduce(
    (dominant, category) => category.tokens > dominant.tokens ? category : dominant,
    context.categories[0],
  )?.id || "other";
  return <div className="composer__context">
    <button
      type="button"
      className="context-meter-button"
      id="context-meter-button"
      ref={buttonRef}
      aria-haspopup="dialog"
      aria-expanded={open}
      aria-controls="context-meter-menu"
      aria-label={measured ? `Session context: ${context.percentUsed.toFixed(0)}% used` : context.status === "ready" ? "Session context: window unknown" : "Session context: awaiting measurement"}
      title="Session context"
      disabled={!sessionId}
      onClick={onToggle}
    >
      <span
        className={`context-meter-ring${context.percentUsed >= 85 ? " is-tight" : ""}`}
        data-context-category={dominantCategory}
        aria-hidden="true"
        style={{
          "--context-fill": `${context.percentUsed * 3.6}deg`,
        } as CSSProperties}
      ><i /></span>
      <span>{measured ? `${context.percentUsed.toFixed(0)}%` : "Context"}</span>
    </button>
    {open ? <LazySurface fallback={null} label="Session context" onDismiss={onClose}>
      <ComposerContextPanel context={context} sessionId={sessionId} buttonRef={buttonRef} onClose={onClose} dominantCategory={dominantCategory}/>
    </LazySurface> : null}
  </div>;
}

function SettingNotice({label, error, onChoose, onDismiss}: {label: string; error: string; onChoose: () => void; onDismiss: () => void}) {
  const title = label ? `Couldn't switch to ${label}.` : "Couldn't apply that change.";
  return <div className="composer-setting-notice deck-pop" role="alert">
    <Icon name="error"/>
    <p className="composer-setting-notice__text" title={`${title} ${error}`}><strong>{title}</strong> {error}</p>
    <button type="button" className="composer-setting-notice__choose" onClick={onChoose}>Choose another model</button>
    <button type="button" className="composer-setting-notice__close" aria-label="Dismiss" title="Dismiss" onClick={onDismiss}><Icon name="close"/></button>
  </div>;
}

type DeliveryNotice = {ticket: string; label: string; failed?: boolean};

function DeliveryRecovery({sessionId, notices}: {sessionId: string | null; notices: DeliveryNotice[]}) {
  if (!notices.length) return null;
  return <div className="composer-delivery-recovery">
    {notices.map(({ticket, label, failed}) => (
      <div className="composer-status" role="group" aria-label={label} key={ticket}>
        <span role="status"><strong>{label}</strong> · {failed
          ? "Delivery is unconfirmed. Sending a copy may duplicate work."
          : "Checking delivery…"}</span>
        {failed && <>
          <button type="button" onClick={() => retryDeliveryCheck(sessionId, ticket)}>Check delivery</button>
          <button type="button" onClick={() => keepUnsentCopy(sessionId, ticket)}>Keep unsent copy</button>
        </>}
      </div>
    ))}
  </div>;
}

export function ChatComposer() {
  const navigating = !!useSessionState().pendingAction;
  const {
    draft, turnActive, connected, attachments, references, attachmentsPreparing, deliveryMode, stopPending, queuedFollowUps, sessionId, messages, pendingActiveInputs, runtime, inputQueue,
  } = useChatSelection(state=>({draft:state.draft,turnActive:state.turnActive,connected:state.connected,attachments:state.attachments,references:state.references,attachmentsPreparing:state.attachmentsPreparing,deliveryMode:state.deliveryMode,stopPending:state.stopPending,queuedFollowUps:state.queuedFollowUps,sessionId:state.sessionId,messages:state.messages,pendingActiveInputs:state.pendingActiveInputs,runtime:state.runtime,inputQueue:state.inputQueue,pause:state.pause}),shallowChatSelection);
  const {goalComposing,goalPending}=useChatSelection(state=>({goalComposing:!!state.goal.composing,goalPending:!!state.goal.pending}),shallowChatSelection);
  const initialSend=useChatSelection(state=>state.initialSubmission);
  const waitingForMessage = !goalComposing && initialSend;
  const deliveryNotices: DeliveryNotice[] = [];
  if (connected && !navigating && !goalComposing) {
    if (initialSend?.checkFailed) deliveryNotices.push({ticket: initialSend.id, label: "Message", failed: true});
    for (const input of pendingActiveInputs) {
      if (!input.uncertain) continue;
      const text = input.text.trim().replace(/\s+/g, " ");
      const excerpt = text.length > 64 ? text.slice(0, 64) + "…" : text;
      deliveryNotices.push({ticket: input.optimisticTurnId, failed: input.checkFailed,
        label: `${input.delivery === "steer" ? "Steer" : "Queue"} · ${excerpt}`});
    }
  }
  const composerRevision = getComposerRevision(sessionId || "");
  const {phase: micPhase, sessionTitle: micChat, error: micError} = useMicState();
  const pendingIds = new Set(pendingActiveInputs.filter(input => !input.uncertain).map(input => input.localId));
  const queued = turnActive ? messages.filter(message => message.role === "user" && (message.activeInputState === "queued" || (message.localId && pendingIds.has(message.localId)))) : [];
  const sessionContext = useSessionContextState();
  const composerContext=getContextForSession(sessionId || "");
  const settingsOpen=useAppState().view==="settings";
  const missingModel=(!turnActive || goalComposing) ? modelBlockReason(composerContext) : "";
  const pendingSetting=composerContext.settingsPending;
  const resumeSetup = useModelSetup().canResume && (!turnActive || goalComposing);
  const engine=useLocalEngine();
  const setupLabel = resumeSetup ? "Open model setup without sending your draft" : undefined;
  const engineNote=!resumeSetup && composerContext.route==="local" && engine.missing;
  const pauseControl=currentPause();
  const paused=pauseControl?.state==="paused" && pauseControl.synced;
  const pauseUnknown=pauseControl?.synced===false;
  const pauseBusy=!!pauseControl?.pending || pauseControl?.state==="pausing";
  const activeOwner=turnApi().snapshot();
  const pauseIdentity=!!(activeOwner.admissionId || activeOwner.runId || runtime?.activeAdmissionId || runtime?.activeRunId);
  const pauseStatus=pauseUnknown ? "Checking task pause state…" : pauseControl?.pending
    ? pauseControl.pending.action==="resume" ? "Resuming task…" : "Requesting pause…"
    : pauseControl?.state==="pausing" ? "Pausing after current step…"
    : paused ? "Paused · Messages stay queued until you resume" : "";
  const composerStatus=!connected ? "Offline · Your draft is kept" : navigating ? "Opening conversation…" : waitingForMessage
    ? waitingForMessage.checkFailed ? "" :
      waitingForMessage.uncertain ? "Checking whether your message was received…" : "Waiting for the task to start…"
    : stopPending ? "Stopping task…" : pauseStatus ||
    (pendingSetting ? "Waiting for model confirmation" : resumeSetup ? "Choose a model to send your first message." : missingModel ||
      (!turnActive && !engineNote && composerContext.route==="local" && composerContext.modelConfigured===false
        ? "Local model is not loaded. Check the selection in Settings → Local models." : ""));
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const zoneRef = useRef<HTMLElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const filePickerOwner = useRef<string | null>(null);
  const modelButtonRef = useRef<HTMLButtonElement | null>(null);
  const contextButtonRef = useRef<HTMLButtonElement | null>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const mentionButton = useRef<HTMLButtonElement>(null);
  const commandButton = useRef<HTMLButtonElement>(null);
  const [tool, setTool] = useState<ComposerTool | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [caret, setCaret] = useState<number | null>(null);
  const [queueTarget, setQueueTarget] = useState<HTMLDivElement | null>(null);
  const [dragOver, setDragOver] = useState(false);
  const [modelMenuOpen, setModelMenuOpen] = useState(false);
  const [contextMenuOpen, setContextMenuOpen] = useState(false);
  const [commandIndex,setCommandIndex]=useState(0);
  const [dismissedCommand,setDismissedCommand]=useState("");
  const [committing, setCommitting] = useState(false);
  const commitTimerRef = useRef<number | null>(null);
  useEffect(() => () => { if (commitTimerRef.current != null) window.clearTimeout(commitTimerRef.current); }, []);
  const composing=useRef(false);
  const draftLength = useMemo(() => goalComposing ? goalLength(draft.trim()) : draft.length, [draft, goalComposing]);
  const draftLimit = goalComposing ? MAX_GOAL_OBJECTIVE : 8000;
  const readyToSend=connected && !waitingForMessage && !navigating && !!sessionId && !attachmentsPreparing && !stopPending && !pendingSetting && !queueAdmissionPending()
    && (!missingModel || resumeSetup) && !(goalComposing && goalPending) && draftLength <= draftLimit;
  const canActiveInput = readyToSend && turnActive && Boolean(draft.trim()) && !attachments.length && !references.length;
  const canSend = readyToSend && Boolean(draft.trim() || (!goalComposing && (attachments.length || references.length))) && !turnActive;
  const slashQuery = (
    !goalComposing && draft.startsWith("/") && COMPOSER_COMMANDS.some(command => command.name.startsWith(draft.toLowerCase()))
      ? draft.toLowerCase()
      : ""
  );
  const suggesting = !tool && !modelMenuOpen && !contextMenuOpen && dismissedCommand !== draft && !navigating;
  const commandMatches = slashQuery && suggesting
    ? COMPOSER_COMMANDS.filter(command => command.name.startsWith(slashQuery))
    : [];
  usePreviewState();
  const cursor = caret ?? draft.length;
  const mentionQuery = suggesting && !slashQuery && !turnActive && !goalComposing && sessionId
    ? /(?:^|\s)@([^\s@]*)$/.exec(draft.slice(0, cursor))?.[1] : undefined;
  const {peers} = useComposerPeers(sessionId, mentionQuery, attachments);
  const tabs = (mentionQuery !== undefined || tool) && sessionId
    ? workbenchBrowserTargets(sessionId).filter(tab => !references.some(item => item.tabId === tab.id)) : [];
  const mentionMatches = mentionQuery === undefined ? [] : tabs.filter(tab =>
    `${tab.title} ${tab.url}`.toLowerCase().includes(mentionQuery.toLowerCase())).slice(0, 8);
  const menuItems: ComposerMenuItem[] = commandMatches.length
    ? commandMatches.map(command => ({key: command.name, name: command.name, description: command.description}))
    : [...mentionMatches.map(tab => ({key: tab.id, name: tab.title || tab.url || "Browser tab", description: tab.url})),
      ...peers.slice(0, 8).map(peer => ({key: "peer:" + peer.peer_id, name: peer.display_name, description: "Peer · " + peer.peer_id}))];
  const highlighted = Math.min(commandIndex, Math.max(0, menuItems.length - 1));
  const hasSuggestions = menuItems.length > 0 || mentionQuery !== undefined;

  useEffect(()=>{setCommandIndex(0);},[slashQuery,mentionQuery]);
  useEffect(() => {
    if (menuItems.length) document.getElementById(`composer-command-${highlighted}`)?.scrollIntoView?.({block:"nearest"});
  }, [highlighted, menuItems.length]);
  useEffect(() => {setExpanded(false); setCaret(null);}, [sessionId]);
  useEffect(() => {setTool(null);}, [sessionId, navigating, turnActive, connected, goalComposing]);
  useEffect(() => {
    if (!hasSuggestions) return;
    const outside = (event: PointerEvent) => {
      if (!textareaRef.current?.parentElement?.contains(event.target as Node)) setDismissedCommand(draft);
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [draft, hasSuggestions]);
  useEffect(()=>{setModelMenuOpen(false);setContextMenuOpen(false);setDismissedCommand("");setDragOver(false);composing.current=false;},[sessionId,navigating,turnActive,connected]);

  useEffect(() => {
    if(!settingsOpen)requestSessionContext(sessionId);
  }, [sessionId, sessionContext.connected, settingsOpen]);

  useEffect(() => {
    const zone = zoneRef.current;
    if (!zone) return;
    const onDragOver = (event: DragEvent) => {
      if (!event.dataTransfer?.types.includes("Files")) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = "copy";
      setDragOver(true);
    };
    const onDragLeave = (event: DragEvent) => {
      if (event.target === zone || !zone.contains(event.relatedTarget as Node)) {
        setDragOver(false);
      }
    };
    const onDrop = (event: DragEvent) => {
      if (!event.dataTransfer?.types.includes("Files")) return;
      event.preventDefault();
      setDragOver(false);
      if (turnActive || navigating || !sessionId) {
        notifyChat(turnActive ? "Wait for VARIANT-1 to finish before attaching files" : "Wait for this chat to finish loading.");
        return;
      }
      const dt = event.dataTransfer;
      if (!dt) return;
      const files = dt.files;
      if (files && files.length) {
        void addChatFiles(files,sessionId);
        return;
      }
    };
    zone.addEventListener("dragover", onDragOver);
    zone.addEventListener("dragleave", onDragLeave);
    zone.addEventListener("drop", onDrop);
    return () => {
      zone.removeEventListener("dragover", onDragOver);
      zone.removeEventListener("dragleave", onDragLeave);
      zone.removeEventListener("drop", onDrop);
    };
  }, [turnActive,navigating,sessionId]);

  const send = (delivery: "steer" | "follow_up" = "steer") => {
    if(!(turnActive ? canActiveInput : canSend)) return;
    if (resumeSetup) {openModelSetup(); return;}
    if(submitUserInput({source:"composer",text:draft,sessionId,revision:composerRevision,attachments},delivery)) {
      setExpanded(false);
      setCaret(null);
      setCommitting(true);
      if (commitTimerRef.current != null) window.clearTimeout(commitTimerRef.current);
      commitTimerRef.current = window.setTimeout(() => { setCommitting(false); commitTimerRef.current = null; }, 240);
      textareaRef.current?.focus();
    }
  };

  const focusDraft = (position?: number) => {
    setTool(null);
    const input = textareaRef.current;
    if (!input || getChatState().sessionId !== sessionId) return;
    input.focus({preventScroll: true});
    if (position === undefined) return;
    const target = getChatState().draft;
    requestAnimationFrame(() => {
      if (getChatState().sessionId === sessionId && document.activeElement === input && input.value === target) input.setSelectionRange(position, position);
    });
  };
  const toggleTool = (next: ComposerTool) => {
    setContextMenuOpen(false);
    setModelMenuOpen(false);
    setDismissedCommand(draft);
    setTool(previous => previous === next ? null : next);
  };
  const chooseCommand = (name: ComposerCommand["name"]) => {
    if (!sessionId || getChatState().sessionId !== sessionId || getSessionState().pendingAction) return;
    if (name === "/goal") {
      setGoalComposing(!goalComposing, sessionId);
      if (!tool || slashQuery) setChatDraft("", sessionId);
      setDismissedCommand("");
    } else if (tool && !slashQuery) {
      // The explicit command runs separately so the open draft and its attachments survive.
      if (resumeSetup) openModelSetup();
      else submitUserInput({source:"command", sessionId, text:name});
    } else {
      setChatDraft(name, sessionId);
      setDismissedCommand(name);
    }
    focusDraft();
  };
  const finishMention = () => {
    if (mentionQuery === undefined) {focusDraft(); return;}
    const start = cursor - mentionQuery.length - 1;
    setChatDraft(draft.slice(0, start) + draft.slice(cursor), sessionId);
    setCaret(start);
    focusDraft(start);
  };
  const chooseTab = (tab: {id: string; title: string; url: string}) => {
    if (!addBrowserReference({tabId: tab.id, title: tab.title, url: tab.url}, sessionId)) return;
    keepBrowserTab(tab.id);
    finishMention();
  };
  const chooseItem = (index: number) => {
    const peer = peers[index - mentionMatches.length];
    if (commandMatches[index]) chooseCommand(commandMatches[index].name);
    else if (mentionMatches[index]) chooseTab(mentionMatches[index]);
    else if (sessionId && peer && addPeerMention(sessionId, peer)) finishMention();
  };

  const attachFiles = () => {
    filePickerOwner.current=sessionId;
    fileInputRef.current?.click();
  };

  const chooseModel = (selection: ComposerModelSelection) => {
    if(getChatState().sessionId!==sessionId || getSessionState().pendingAction || getChatState().turnActive) return;
    if (turnActive) {
      notifyChat("Wait for the active turn to finish before switching models");
      return;
    }
    if (!sessionId) {
      notifyChat("Open a chat session before switching models");
      return;
    }
    const payload = {
      type: "mode:set" as const,
      scope: "session" as const,
      id: sessionId,
      mode: selection.mode,
      provider: selection.mode === "cloud" ? selection.provider : "local",
      model: selection.model,
      ...(selection.reasoningEnabled !== undefined ? {reasoning_enabled: selection.reasoningEnabled} : {}),
      ...(selection.reasoningEffort
        ? {reasoning_effort: selection.reasoningEffort}
        : {}),
    };
    if (navigating || !connected || !changeSessionSettings(sessionId,payload,selection.label)) {
      notifyChat("Could not update model route — still connecting");
      return;
    }
    setModelMenuOpen(false);
  };

  const chooseReasoningEffort = (effort: string) => {
    if(getChatState().sessionId!==sessionId || getSessionState().pendingAction || getChatState().turnActive) return;
    if (turnActive || !sessionId || navigating || !connected) return;
    if (!changeSessionSettings(sessionId,{
      type: "reasoning:effort:set",
      id: sessionId,
      effort,
    },`${reasoningEffortLabel(effort)} reasoning`)) {
      notifyChat("Could not update reasoning effort — still connecting");
      return;
    }
  };

  return <section
    className={`composer-zone${dragOver ? " composer-zone--drag" : ""}${queuedFollowUps ? " composer-zone--queued" : ""}`}
    aria-label="Message composer"
    ref={zoneRef}
  >
    {dragOver ? <div className="composer-drop-hint" aria-hidden="true">Drop files or folders to attach</div> : null}
    <ClarificationCard />
    <ActivityDock queueTarget={turnActive && !goalComposing ? queueTarget : null}/>
    <ComposerGoalStatus/>
    <GoalReplaceDialog/>
    {engineNote ? <div className="composer-engine" role="status">
      <i className="composer-engine__dot" aria-hidden="true"/>
      <span>{engine.installing !== null
        ? `Installing the local engine… ${engine.installing}%`
        : "Local models need the llama.cpp engine."}</span>
      {engine.installing === null ? <button type="button" onClick={openLocalEngine}>Install the local engine</button> : null}
    </div> : null}
    <div className="composer" id="composer" data-expanded={expanded} data-running={turnActive} data-state={!connected ? "offline" : stopPending ? "stopping" : turnActive ? "working" : "ready"} data-mutation={runtime?.mutationEffectiveEnabled ? "on" : undefined}>
      {composerContext.settingsError && !modelMenuOpen ? <SettingNotice
        label={composerContext.settingsErrorLabel}
        error={composerContext.settingsError}
        onChoose={() => { dismissSettingsError(sessionId || ""); setContextMenuOpen(false); setModelMenuOpen(true); }}
        onDismiss={() => dismissSettingsError(sessionId || "")}
      /> : null}
      <div className="composer__supplements">
        {goalComposing ? <div className="composer-goal-chip" role="group" aria-label="Goal mode">
          <Icon name="goal"/><span>Goal</span>
          <button type="button" aria-label="Leave goal mode" title="Send as a normal message instead" onClick={() => {setGoalComposing(false,sessionId);textareaRef.current?.focus();}}><Icon name="close"/></button>
        </div> : null}
        {composerStatus ? <p className="composer-status" id="composer-status" role="status">{composerStatus}</p> : null}
        <DeliveryRecovery sessionId={sessionId} notices={deliveryNotices}/>
        <ComposerChips attachments={attachments} references={references} disabled={turnActive} />
        {attachmentsPreparing>0 ? <div className="composer-preparation" role="status"><i className="composer-spinner" aria-hidden="true"/><span>Preparing {attachmentsPreparing} {attachmentsPreparing===1 ? "attachment" : "attachments"}…</span><button type="button" onClick={invalidatePendingChatAttachments}>Cancel</button></div> : null}
        {!inputQueue.snapshot && (queued.length || queuedFollowUps) && turnActive ? <details className="composer-input-queue">
          <summary><Icon name="queue"/>Inputs for this task <span>{Math.max(queued.length, queuedFollowUps)}</span><Icon name="down"/></summary>
          {queued.map(message => <div className="composer-input-queue__item" key={message.localId || message.ticketId}>
            <span>{message.text}</span><small>{message.activeInputState !== "queued" ? "Sending…" : message.delivery === "follow_up" ? "Queued next" : "Steering queued"}</small>
          </div>)}
        </details> : null}
        {!["idle", "error"].includes(micPhase) ? <div className="composer-mic-status" role="status"><Icon name="mic"/><strong>{micPhase === "recording" ? "Recording" : micPhase === "requesting" ? "Opening microphone" : micPhase === "transcribing" ? "Transcribing" : "Preparing audio"}</strong><span>{micChat || "Current chat"}</span><div className="composer-mic-status__actions">{micPhase==="recording" ? <button type="button" onClick={toggleMic}>Finish recording</button> : null}<button type="button" onClick={cancelMic} disabled={micPhase==="encoding"}>{micPhase==="recording" ? "Discard" : "Cancel"}</button></div></div> : null}
        {micPhase === "error" && micError ? <p className="composer-mic-error" role="alert">{micError}</p> : null}
      </div>
      {turnActive && !goalComposing ? <div className="composer-delivery">
        <div className="composer-delivery-choice" role="group" aria-label="Active task delivery">
        <button type="button" data-short="Steer" aria-label="Steer current task" aria-pressed={deliveryMode === "steer"} title="Wait for the current model or tool step to finish; does not interrupt Python" onClick={() => setChatDelivery("steer",sessionId)}><Icon name="send"/><span>Steer current task</span></button>
        <button type="button" data-short="Queue" aria-label="Queue after the current task" aria-pressed={deliveryMode === "follow_up"} onClick={() => setChatDelivery("follow_up",sessionId)}><Icon name="queue"/><span>Queue next message</span></button>
        </div>
        <span>{deliveryMode === "steer" ? "After this step" : "After this task"}</span>
        <div ref={setQueueTarget} className="composer-queued"/>
      </div> : null}
      <div className="composer__body">
        <ComposerCommandMenu items={menuItems} label={commandMatches.length ? "Commands" : peers.length ? "Peers and browser tabs" : "Browser tabs"} activeIndex={highlighted} onHighlight={setCommandIndex} onChoose={chooseItem} />
        <textarea
          id="composer-input"
          ref={textareaRef}
          rows={1}
          maxLength={goalComposing ? undefined : draftLimit}
          aria-invalid={draftLength > draftLimit || undefined}
          placeholder={
            goalComposing ? "Describe your goal…"
            : turnActive
              ? deliveryMode === "steer" ? "Guide the current task…" : "What should happen next?"
            : (attachments.length || references.length
              ? "Ask about this context…"
              : "Ask VARIANT-1 anything…")
          }
          aria-label={goalComposing ? "Goal objective" : "Message VARIANT-1"}
          aria-describedby={composerStatus ? "composer-status" : undefined}
          aria-controls={menuItems.length ? "composer-command-menu" : undefined}
          aria-expanded={Boolean(menuItems.length)}
          aria-activedescendant={menuItems.length ? `composer-command-${highlighted}` : undefined}
          readOnly={navigating}
          value={draft}
          onSelect={event => setCaret(event.currentTarget.selectionStart)}
          onChange={event => {
            setCaret(event.currentTarget.selectionStart);
            setDismissedCommand("");
            const objective = !goalComposing && !composing.current ? goalCommandDraft(event.target.value) : null;
            if (objective !== null) setGoalComposing(true, sessionId);
            setChatDraft(objective ?? event.target.value, sessionId);
          }}
          onCompositionStart={()=>{composing.current=true;}}
          onCompositionEnd={()=>{composing.current=false;}}
          onPaste={event => {
            const clipboard = event.clipboardData;
            let files = Array.from(clipboard.files || []);
            if (!files.length) {
              files = Array.from(clipboard.items || []).flatMap(item => {
                if (item.kind !== "file") return [];
                const file = item.getAsFile();
                return file ? [file] : [];
              });
            }
            if (!files.length) {
              if (goalComposing || composing.current || navigating || !sessionId) return;
              const input = event.currentTarget;
              const pasted = clipboard.getData("text/plain").replace(/\r\n?/g, "\n");
              const suffix = input.value.slice(input.selectionEnd);
              const objective = goalCommandDraft(input.value.slice(0, input.selectionStart) + pasted + suffix);
              if (objective === null || !pasted) return;
              event.preventDefault();
              setDismissedCommand("");
              setGoalComposing(true, sessionId);
              setChatDraft(objective, sessionId);
              const caret = Math.max(0, objective.length - suffix.length);
              requestAnimationFrame(() => {
                if (input.isConnected && input.value === objective && input.ownerDocument.activeElement === input)
                  input.setSelectionRange(caret, caret);
              });
              return;
            }
            event.preventDefault();
            if(navigating || !sessionId){notifyChat("Wait for this chat to finish loading.");return;}
            void addChatFiles(files,sessionId);
          }}
          onKeyDown={event => {
            if(composing.current || event.nativeEvent.isComposing || event.keyCode===229) return;
            if (event.key === "Escape" && expanded && !hasSuggestions) {
              event.preventDefault();event.stopPropagation();setExpanded(false);return;
            }
            if (event.key === "Backspace" && !draft && !turnActive && !navigating) {
              const item = attachments.at(-1), tab = references.at(-1);
              if (item || tab) {
                event.preventDefault();
                if (item) removeChatAttachment(item.id);
                else if (tab) removeBrowserReference(tab.tabId, sessionId);
                return;
              }
            }
            if(goalComposing && event.key==="Backspace" && !draft && !event.currentTarget.selectionEnd){setGoalComposing(false,sessionId);return;}
            if(menuItems.length && ["ArrowDown","ArrowUp"].includes(event.key)){
              event.preventDefault();setCommandIndex(index=>(index+(event.key==="ArrowDown" ? 1 : -1)+menuItems.length)%menuItems.length);return;
            }
            if(hasSuggestions && event.key==="Escape"){
              event.preventDefault();event.stopPropagation();setDismissedCommand(draft);return;
            }
            if ((event.key === "Tab" && !event.shiftKey || event.key==="Enter" && !event.shiftKey) && menuItems.length) {
              event.preventDefault();
              chooseItem(highlighted);
              return;
            }
            if (event.key === "Enter" && !event.shiftKey) {
              event.preventDefault();
              if (turnActive && !draft.trim()) return;
              if (!turnActive && !canSend) return;
              if (turnActive && !canActiveInput) return;
              send(turnActive ? deliveryMode : "steer");
            }
          }}
        />
        <button type="button" className="composer-expand" aria-pressed={expanded}
          title={expanded ? "Collapse editor" : "Expand editor"} aria-label={expanded ? "Collapse editor" : "Expand editor"}
          onClick={() => {setExpanded(value => !value); focusDraft();}}>
          <svg viewBox="0 0 16 16" width="15" height="15" fill="none" stroke="currentColor" aria-hidden="true">
            <path d={expanded ? "M2 5h3V2m9 3h-3V2m3 9h-3v3m-9-3h3v3" : "M2.5 6V2.5H6m4 0h3.5V6m0 4v3.5H10m-4 0H2.5V10"}/>
          </svg>
        </button>
        {draftLength >= draftLimit * .9 ? <div className="composer-length" title={goalComposing ? "Goal character limit" : "Message character limit"}>
          {draftLength.toLocaleString()} / {draftLimit.toLocaleString()}</div> : null}
      </div>
      <div className="composer__toolbar">
          <div className="composer__primary-tools" role="group" aria-label="Add context">
            <button type="button" className="composer-icon-button" id="attach-button" ref={addButton}
              aria-label="Add context" title="Add context" aria-haspopup="dialog" aria-expanded={tool === "add"}
              disabled={turnActive || navigating || !sessionId} onClick={() => toggleTool("add")}>
              <Icon name="plus"/>
            </button>
            <input
              ref={fileInputRef}
              type="file"
              hidden
              multiple
              onChange={event => {
                if (event.currentTarget.files?.length) {
                  void addChatFiles(event.currentTarget.files,filePickerOwner.current);
                }
                event.currentTarget.value = "";
              }}
            />
          </div>
          <div className="composer__session-controls">
            <ModelPickerControl
              sessionId={sessionId}
              open={modelMenuOpen}
              disabled={turnActive || !connected || !sessionId || navigating || !!pendingSetting}
              pendingLabel={pendingSetting ? `${pendingSetting.checking ? "Checking" : "Applying"} ${pendingSetting.label}…` : undefined}
              buttonRef={modelButtonRef}
              onToggle={() => {
                setTool(null);
                setContextMenuOpen(false);
                dismissSettingsError(sessionId || "");
                setModelMenuOpen(open => !open);
              }}
              onClose={() => setModelMenuOpen(false)}
              onChoose={chooseModel}
              onChooseReasoning={chooseReasoningEffort}
            />
          </div>
        <div className="composer__send-group" role="group" aria-label="Message delivery">
          <ContextMeter
            context={composerContext}
            sessionId={sessionId}
            open={contextMenuOpen}
            buttonRef={contextButtonRef}
            onClose={()=>setContextMenuOpen(false)}
            onToggle={() => {
              setTool(null);
              setModelMenuOpen(false);
              setContextMenuOpen(open => !open);
            }}
          />
          <PeerControl key={sessionId} chatId={sessionId}>{(openPeers, peersOpen) => <>
            <button type="button" className="composer-icon-button composer-mention" ref={mentionButton}
              aria-label={turnActive || goalComposing ? "Peers" : "Mention a peer or tab"}
              title={turnActive || goalComposing ? "Open Peers" : "Mention a peer or tab"}
              aria-haspopup="dialog" aria-expanded={turnActive || goalComposing ? peersOpen : tool === "mentions"} disabled={navigating || !sessionId}
              onClick={() => turnActive || goalComposing ? openPeers() : toggleTool("mentions")}>
              <span aria-hidden="true">@</span>
            </button>
            {!turnActive && <button type="button" className="composer-icon-button composer-slash" ref={commandButton}
              aria-label="Commands" title="Commands" aria-haspopup="dialog" aria-expanded={tool === "commands"}
              disabled={navigating || !sessionId} onClick={() => toggleTool("commands")}>
              <span aria-hidden="true">/</span>
            </button>}
            {tool && sessionId && !turnActive && !navigating && <LazySurface fallback={null} label="Composer tools" onDismiss={() => setTool(null)}>
              <ComposerTools key={tool} tool={tool} chatId={sessionId} goal={goalComposing}
                anchor={tool === "add" ? addButton : tool === "commands" ? commandButton : mentionButton}
                attachments={attachments} tabs={tabs} onClose={() => setTool(null)} onFinish={focusDraft}
                onPeerDialog={openPeers} onFiles={attachFiles} onCommand={chooseCommand} onTab={chooseTab}/>
            </LazySurface>}
          </>}</PeerControl>
          <i className="composer-divider" aria-hidden="true"/>
            <Tip side="top" label={micPhase === "recording"
              ? "Listening — click to stop"
              : micPhase === "transcribing"
                ? "Transcribing — click to cancel"
                : micPhase === "encoding"
                  ? "Encoding audio…"
                : micPhase === "requesting"
                  ? "Requesting microphone — click to cancel"
                  : "Use voice"}>
              <button
                type="button"
                className={`voice-button${micPhase === "recording" ? " recording" : ""}${micPhase === "encoding" || micPhase === "transcribing" || micPhase === "requesting" ? " processing" : ""}`}
                id="composer-voice"
                aria-label={micPhase==="recording" ? "Finish recording" : micPhase==="transcribing" ? "Cancel transcription" : micPhase==="requesting" ? "Cancel microphone request" : "Use voice"}
                aria-pressed={micPhase === "recording"}
                disabled={
                  !connected || navigating || !sessionId
                  || !["idle", "error", "recording", "requesting", "transcribing"].includes(micPhase)
                }
                onClick={toggleMic}
              >
                <MicGlyph phase={micPhase}/>
              </button>
            </Tip>
          {turnActive ? (
            <>
              <button className={`composer-delivery-send${committing ? " is-committing" : ""}`} type="button" disabled={!canActiveInput}
                aria-label={setupLabel ?? (goalComposing ? "Set goal" : deliveryMode === "steer" ? "Send steering message" : "Queue next message")}
                title={setupLabel ?? (goalComposing ? "Save the goal; it starts after the current turn" : deliveryMode === "steer" ? "Wait for the current model or tool step to finish; does not interrupt Python" : "Queue after the current task")}
                onClick={() => send(deliveryMode)}><Icon name={goalComposing ? "goal" : deliveryMode === "steer" ? "send" : "queue"}/>{goalComposing ? "Set goal" : deliveryMode === "steer" ? "Steer" : "Queue"}</button>
              {paused ? <button
                className="composer-delivery-send composer-stop"
                type="button"
                aria-label="Stop response"
                aria-busy={stopPending}
                disabled={!connected || navigating || stopPending}
                onClick={() => cancelChatTurn(sessionId, activeOwner.admissionId)}
                title={stopPending ? "Waiting for the task to stop" : "Stop the current task"}
              >
                {stopPending ? <i className="composer-spinner" aria-hidden="true"/> : <Icon name="stop"/>}<span>Stop</span>
              </button> : null}
              <button
                className="send-button composer-pause"
                type="button"
                aria-label={paused ? "Resume task" : "Pause task"}
                aria-busy={pauseBusy}
                disabled={!connected || navigating || stopPending || pauseBusy || pauseUnknown || !pauseIdentity || pauseControl?.state==="idle"}
                onClick={() => requestChatPause(paused ? "resume" : "pause",sessionId,activeOwner.admissionId)}
                title={pauseUnknown ? "Waiting for the current task state" : pauseBusy ? pauseStatus : paused ? "Resume the same task and its queued messages" : "Pause after the current model or tool step; keeps this task and queued messages"}
              >
                {pauseBusy ? <i className="composer-spinner" aria-hidden="true"/> : <Icon name={paused ? "play" : "pause"}/>}<span>{paused ? "Resume" : "Pause"}</span>
              </button>
            </>
          ) : (
            <button
              className={`send-button${committing ? " is-committing" : ""}`}
              data-goal={goalComposing}
              id="send-button"
              type="button"
              aria-label={setupLabel ?? (goalComposing ? "Set goal" : "Send message")}
              title={setupLabel}
              disabled={!canSend}
              onClick={() => send()}
            >
              <Icon name={goalComposing ? "goal" : "send"}/><span>{goalComposing ? "Set goal" : "Send"}</span>
            </button>
          )}
        </div>
      </div>
    </div>
  </section>;
}
