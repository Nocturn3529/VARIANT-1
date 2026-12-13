import {PeerTranscriptMessage} from "../peers/PeerTranscriptMessage";
import {CopyButton} from "../ui/CopyButton";
import {Icon} from "../ui/Icon";
import {formatGoalDuration} from "../protocol/goals";
import {ChatGarden} from "../motion/WelcomeGarden";
import {BrandMark} from "../ui/BrandMark";
import {
  lazy,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {useHistoryMatch} from "../state/sessionStore";
import {
  notifyChat,
  speechKeyFor,
  toggleSpeakReply,
  useChatState,
  type ChatAttachment,
  type ChatMessage,
  type ChatTurnStep,
  type SpeechPhase,
} from "../chatStore";
import runtimeLib from "./runtimeLib";
import {RichText} from "./RichText";
import {TurnActivity} from "./TurnActivity";
import {RunResults} from "./RunResults";
import {currentTraceStep} from "./traceModel";
import {liveActivitySegments} from "./transcriptTimeline";
import {getTurnSnapshot} from "../state/turnStore";
import {
  ConversationTimeline,
  conversationTimelineEntry,
  type ConversationTimelineEntry,
} from "./ConversationTimeline";

const DEFAULT_TURN_HEIGHT = 180;
const OVERSCAN = 8;
const FRESH_MESSAGE_MS = 260;
const EMPTY_FRESH_IDS: ReadonlySet<string> = new Set();
import {LazySurface} from "../ui/LazySurface";
const HistoryMatchNavigation = lazy(() => import("../deferred/destinations").then(module=>({default:module.HistoryMatchNavigation})));

type IndexedMessage = {
  message: ChatMessage;
  index: number;
};

type TranscriptTurn = {
  key: string;
  runId?: string;
  users: IndexedMessage[];
  assistants: IndexedMessage[];
  live: boolean;
  liveSteps: ChatTurnStep[];
  streamingMessage: ChatMessage | null;
};

function buildTranscriptTurns(messages: ChatMessage[]): TranscriptTurn[] {
  const turns: TranscriptTurn[] = [];
  let current: TranscriptTurn | null = null;

  messages.forEach((message, index) => {
    const indexed = {message, index};
    if (message.role === "user") {
      if (!current || current.assistants.length) {
        const seed = message.optimisticTurnId || message.localId || `${message.ts || 0}`;
        current = {
          key: `turn-${index}-${seed}`,
          users: [],
          assistants: [],
          live: false,
          liveSteps: [],
          streamingMessage: null,
        };
        turns.push(current);
      }
      current.users.push(indexed);
      return;
    }

    if (!current) {
      current = {
        key: `turn-${index}-assistant-${message.ts || 0}`,
        users: [],
        assistants: [],
        live: false,
        liveSteps: [],
        streamingMessage: null,
      };
      turns.push(current);
    }
    current.assistants.push(indexed);
  });

  return turns;
}

function addLiveTurn(
  turns: TranscriptTurn[],
  messages: ChatMessage[],
  activeTurnId: string | null,
  steps: ChatTurnStep[],
  streaming: boolean,
  streamText: string,
  liveIdentity: string,
  runId: string,
): TranscriptTurn[] {
  const next = [...turns];
  let targetIndex = activeTurnId
    ? next.findIndex(turn => turn.users.some(({message}) => message.optimisticTurnId === activeTurnId))
    : -1;
  if (targetIndex < 0 && next.length && !next[next.length - 1].assistants.length) {
    targetIndex = next.length - 1;
  }
  let target: TranscriptTurn;
  if (targetIndex < 0) {
    target = {
      key: `turn-live-${activeTurnId || messages.length}`,
      users: [],
      assistants: [],
      live: true,
      liveSteps: [],
      streamingMessage: null,
    };
    next.push(target);
  } else {
    target = {...next[targetIndex]};
    next[targetIndex] = target;
  }
  target.live = true;
  if(liveIdentity)target.key=`turn-live-${liveIdentity}`;
  target.runId = runId;
  target.liveSteps = steps;
  target.streamingMessage = streaming && streamText
    ? {
        role: "assistant",
        text: streamText,
        ts: Date.now() / 1000,
        streaming: true,
      }
    : null;
  return next;
}

function stepsForTurn(turn: TranscriptTurn): ChatTurnStep[] {
  if (turn.live || (!turn.assistants.length && turn.liveSteps.length)) return turn.liveSteps;
  const seen = new Set<string>();
  const steps: ChatTurnStep[] = [];
  turn.assistants.forEach(({message}) => {
    (message.steps || []).forEach(step => {
      if (seen.has(step.id)) return;
      seen.add(step.id);
      steps.push(step);
    });
  });
  return steps;
}

function addFailedActivityTurn(turns: TranscriptTurn[], steps: ChatTurnStep[]): TranscriptTurn[] {
  if (!steps.length) return turns;
  return [...turns, {
    key: `turn-failed-${steps[0]?.callId || steps[0]?.id || "activity"}`,
    users: [],
    assistants: [],
    live: false,
    liveSteps: steps,
    streamingMessage: null,
  }];
}

const STOPPED_ONLY = /^(?:task stopped|stopped)\.?$/i;

function lib(): typeof runtimeLib {
  return runtimeLib;
}

function formatTime(ts?: number): string {
  if (lib().formatTime) return lib().formatTime!(ts);
  const date = new Date((Number(ts) || Date.now() / 1000) * 1000);
  return date.toLocaleTimeString([], {hour: "2-digit", minute: "2-digit"});
}


function copyText(value: string, ok: string) {
  navigator.clipboard.writeText(value || "")
    .then(() => notifyChat(ok))
    .catch(() => notifyChat("Couldn't copy"));
}

function AttachmentStrip({items, references}: {items?: ChatAttachment[]; references?: ChatMessage["references"]}) {
  if (!items?.length && !references?.length) return null;
  return <div className="message__attachments" aria-label="Attachments">
    {references?.map(item => <span key={`tab:${item.tabId}`} className="message__attachment-file message__reference" title={item.url}>
      <Icon name="browser"/>{item.title || item.url}
    </span>)}
    {(items || []).map(item => (
      item.kind === "image" && item.previewUrl
        ? <img
            key={item.id}
            className="message__attachment-thumb"
            src={item.previewUrl}
            alt={item.name}
            title={item.name}
          />
        : <span key={item.id} className="message__attachment-file" title={item.name}>
            <Icon name="file"/><span>{item.name}</span>
          </span>
    ))}
  </div>;
}

function playLabel(phase: SpeechPhase, active: boolean): string {
  if (!active) return "Play";
  if (phase === "loading") return "…";
  if (phase === "playing") return "Stop";
  return "Play";
}

function MessageArticle({
  message,
  index,
  streaming,
  speechKey,
  speechPhase,
  latest,
  fresh,
}: {
  message: ChatMessage;
  index: number;
  streaming?: boolean;
  speechKey: string | null;
  speechPhase: SpeechPhase;
  latest?: boolean;
  fresh?: boolean;
}) {
  if(message.origin)return <PeerTranscriptMessage message={{...message,origin:message.origin}} index={index}/>;
  const excerpt = message.historyExcerpt;
  const excerptLabel = excerpt ? <small className="history-excerpt">Excerpt · characters {excerpt.start+1}–{excerpt.end} of {excerpt.total}</small> : null;
  if (message.historyPeer) return <article className="message message--peer" data-message-index={index} aria-label="Peer message">
    <div className="peer-chat"><header><Icon name="peers"/><span>Peer message</span></header>
      <div className="peer-chat__bubble">{excerptLabel}<p>{message.text}</p></div></div>
  </article>;
  if(message.role==="user" && message.goalOrigin?.event==="continuation") return <article className="message message--goal-turn" data-message-index={index} aria-label="Goal continuation">
    <p className="message__goal-turn"><Icon name="goal"/>Continuing goal<time>{formatTime(message.ts)}</time></p>
  </article>;
  const role = message.role === "user" ? "user" : "assistant";
  const isUser = role === "user";
  const text = streaming ? (message.text || "…") : (message.text || "");
  const key = speechKeyFor(message, index);
  const speechActive = !isUser && !streaming && speechKey === key;
  const phase = speechActive ? speechPhase : "idle";
  const outcome = isUser || streaming ? undefined
    : message.outcome || (/^Model error:/.test(text) ? "error" : STOPPED_ONLY.test(text.trim()) ? "stopped" : undefined);
  if (outcome === "stopped" && STOPPED_ONLY.test(text.trim())) {
    return <article className="message message--assistant message--status" data-message-index={index} aria-label="VARIANT-1">
      <p className="message__status" role="status"><Icon name="stop"/>Task stopped</p>
    </article>;
  }

  return <article
    data-message-index={index}
    className={`message message--${isUser ? "user" : "assistant"}${streaming ? " runtime-streaming" : ""}${outcome === "error" ? " is-error" : ""}${fresh && isUser ? " is-fresh" : ""}`}
    aria-label={isUser ? "You" : "VARIANT-1"}
  >
    <div className="message__body">
      {excerptLabel}
      {isUser ? <>
        <div className="message__prompt">
          <AttachmentStrip items={message.attachments} references={message.references} />
          {text ? <div className="message__content">
            <RichText value={text} />
          </div> : null}
        </div>
        <div className="message__meta">
          <time>{formatTime(message.ts)}</time>
          {message.goalOrigin?.event === "submission" ? <em className="message__goal-label"><Icon name="goal"/>Sent as goal</em> : null}
          {message.delivery ? (
            <em className={`message__delivery message__delivery--${message.delivery}`}>
              {message.activeInputState === "delivered"
                ? (message.delivery === "steer" ? "Steered" : "Delivered")
                : (message.delivery === "steer" ? "Steer pending" : "Queued")}
            </em>
          ) : null}
        </div>
      </> : <>
        <div className="message__content" aria-busy={streaming || undefined} role={outcome === "error" ? "alert" : undefined}>
          {outcome === "error" ? <Icon name="error" className="message__outcome-icon"/> : null}
          <RichText value={text} streaming={streaming} />
        </div>
        {message.goalEvent ? <p className="message__goal-achieved" role="status"><Icon name="check"/>Goal achieved in {formatGoalDuration(message.goalEvent.time_used_s)}</p> : null}
        {!streaming && message.runId && message.steps?.length ? <RunResults steps={message.steps}/> : null}
        {!streaming ? <div className={`message-actions runtime-message-actions${latest ? " is-latest" : ""}`}>
          {message.durability === "failed" ? (
            <span role="status" title="This reply was not committed to chat history">Not saved</span>
          ) : null}
          <button
            type="button"
            className={speechActive ? `message-action--speech-${phase}` : undefined}
            title={phase === "playing" ? "Stop speaking" : phase === "loading" ? "Synthesizing speech…" : "Play reply"}
            aria-label={phase === "playing" ? "Stop speaking" : "Play reply"}
            aria-pressed={phase === "playing" || phase === "loading"}
            onClick={() => toggleSpeakReply(message.text || "", key)}
          >
            {playLabel(phase, speechActive)}
          </button>
          <CopyButton text={message.text || ""} title={message.historyExcerpt ? "Copy shown excerpt" : "Copy response"}/>
        </div> : null}
      </>}
    </div>
  </article>;
}

const ChatTurnGroup = memo(function ChatTurnGroup({
  turn,
  speechKey,
  speechPhase,
  latestAssistantIndex,
  freshIds,
}: {
  turn: TranscriptTurn;
  speechKey: string | null;
  speechPhase: SpeechPhase;
  latestAssistantIndex: number;
  freshIds?: ReadonlySet<string>;
}) {
  const steps = stepsForTurn(turn);
  const chronology=liveActivitySegments(turn.users,steps);
  const currentStep = turn.live ? currentTraceStep(steps) : null;
  const prompts=turn.live ? chronology.prompts : turn.users;
  const hasResponse = turn.assistants.length > 0 || Boolean(turn.streamingMessage);
  const shownPeerMessages = useMemo(() => new Set(turn.users.flatMap(({message}) => message.origin ? [message.origin.message_id] : [])), [turn.users]);

  const mountedAt = useRef(Date.now());
  const firstTimestamp = turn.users[0]?.message.ts || turn.assistants[0]?.message.ts;
  const turnStartedAt = firstTimestamp ? firstTimestamp * 1000 : mountedAt.current;
  return <div
    className={`chat-turn${turn.live ? " chat-turn--live" : ""}`}
    role="group"
    aria-label={turn.live ? "Current conversation turn" : "Conversation turn"}
  >
    {prompts.length ? <div className="chat-turn__prompts">
      {prompts.map(({message, index}) => (
        <MessageArticle
          key={`${index}-${message.ts || 0}-user`}
          message={message}
          index={index}
          speechKey={speechKey}
          speechPhase={speechPhase}
          fresh={Boolean(message.localId && freshIds?.has(message.localId))}
        />
      ))}
    </div> : null}

    {turn.live ? chronology.segments.map((part,index)=><div key={part.key} data-input-boundary={part.input?.message.ticketId}>
      {part.input ? <MessageArticle message={part.input.message} index={part.input.index} speechKey={speechKey} speechPhase={speechPhase} fresh={Boolean(part.input.message.localId && freshIds?.has(part.input.message.localId))}/> : null}
      <TurnActivity steps={part.steps} live streamText={index===chronology.segments.length-1 ? turn.streamingMessage?.text || "" : ""}
        turnStartedAt={turnStartedAt} scope={turn.runId || ""} currentStep={currentStep} shownPeerMessages={shownPeerMessages} suppressStatus={index<chronology.segments.length-1}/>
    </div>) : !hasResponse ? <TurnActivity
      steps={steps}
      live={turn.live}
      streamText={turn.streamingMessage?.text || ""}
      turnStartedAt={turnStartedAt}
      scope={turn.runId || turn.key}
      shownPeerMessages={shownPeerMessages}
    /> : null}

    {hasResponse ? <div className="chat-turn__responses">
      {turn.assistants.map(({message, index}) => (
        <div className="chat-response-segment" key={`${index}-${message.ts || 0}-response`}>
        {!turn.live ? <TurnActivity steps={message.steps || []} live={false} streamText="" turnStartedAt={turnStartedAt} tracePersistence={message.tracePersistence} scope={message.runId || turn.key} shownPeerMessages={shownPeerMessages}/> : null}
        <MessageArticle
          key={`${index}-${message.ts || 0}-assistant`}
          message={message}
          index={index}
          speechKey={speechKey}
          speechPhase={speechPhase}
          latest={!turn.live && index === latestAssistantIndex}
        />
        </div>
      ))}
      {turn.streamingMessage ? <MessageArticle
        message={turn.streamingMessage}
        index={latestAssistantIndex + 1}
        streaming
        speechKey={speechKey}
        speechPhase={speechPhase}
      /> : null}
    </div> : null}
  </div>;
});


function CompletionAnnouncement({active, runId, admissionId, optimisticId, messages, error}: {
  active: boolean; runId: string; admissionId: string; optimisticId: string | null; messages: ChatMessage[]; error: string;
}) {
  const owner = useRef<{runId: string; admissionId: string; optimisticId: string | null; messages: ChatMessage[]} | null>(null);
  const [announcement, setAnnouncement] = useState("");
  useEffect(() => {
    const previous = owner.current;
    owner.current = active ? {runId, admissionId, optimisticId, messages} : null;
    if (active || error) {
      setAnnouncement("");
      return;
    }
    if (!previous) return;
    let reply: ChatMessage | undefined;
    for (let index = messages.length - 1; index >= 0; index--) {
      if (messages[index].role === "assistant") { reply = messages[index]; break; }
    }
    if (!reply || previous.messages.includes(reply) || reply.outcome || reply.streaming || !reply.text.trim()) return;
    if (previous.admissionId && reply.admissionId && reply.admissionId !== previous.admissionId) return;
    const matches = previous.runId ? reply.runId === previous.runId
      : previous.optimisticId && reply.optimisticTurnId === previous.optimisticId;
    if (matches) setAnnouncement(`VARIANT-1 replied: ${reply.text.trim()}`);
  }, [active, runId, admissionId, optimisticId, messages, error]);
  return <div className="chat-completion-announcement" role="status" aria-live="polite" aria-atomic="true">
    {active ? "" : announcement}
  </div>;
}

export function ChatMessageList() {
  const {
    messages:liveMessages, streaming:liveStreaming, streamText, turnActive:liveTurnActive, speechKey, speechPhase, turnSteps,
    lastError:liveError, activeTurnId, runtime, sessionId, connected, inputQueue, draft,
  } = useChatState();
  const match = useHistoryMatch();
  const historyWindow = match?.hit.id === sessionId ? match.window : undefined;
  const messages = historyWindow?.messages ?? liveMessages;
  const streaming = !historyWindow && liveStreaming, turnActive = !historyWindow && liveTurnActive, lastError = historyWindow ? "" : liveError;
  const waitingPeers = useMemo(() => (inputQueue.snapshot?.items || []).filter(item => item.origin), [inputQueue.snapshot]);
  const snapshot = getTurnSnapshot();
  const bound = snapshot.active && snapshot.sessionId === sessionId;
  const liveRunId = bound ? snapshot.runId : "";
  const liveIdentity = (bound && snapshot.admissionId) || liveRunId || activeTurnId || "";
  const transcriptTurns = useMemo(() => buildTranscriptTurns(messages), [messages]);
  const turns = useMemo(() => (
    streaming || turnActive
      ? addLiveTurn(
          transcriptTurns,
          messages,
          activeTurnId,
          turnSteps,
          streaming,
          streamText,
          liveIdentity,
          liveRunId,
        )
      : lastError && turnSteps.length
        ? addFailedActivityTurn(transcriptTurns, turnSteps)
        : transcriptTurns
  ), [
    liveIdentity,
    liveRunId,
    activeTurnId,
    lastError,
    messages,
    streaming,
    streamText,
    transcriptTurns,
    turnActive,
    turnSteps,
  ]);
  const latestAssistantIndex = useMemo(() => {
    for (let index = messages.length - 1; index >= 0; index -= 1) {
      if (messages[index].role === "assistant") return index;
    }
    return -1;
  }, [messages]);
  const userTurnIndexes = useMemo(() => transcriptTurns
    .map((turn, index) => turn.users.length ? index : -1)
    .filter(index => index >= 0), [transcriptTurns]);
  const timelineEntries = useMemo(() => transcriptTurns.flatMap((turn, turnIndex) => (
    turn.users.flatMap(({message, index}) => {
      if (message.goalOrigin?.event === "continuation") return [];
      const id = message.localId || message.optimisticTurnId || `${turn.key}:${index}:${message.ts || 0}`;
      const entry = conversationTimelineEntry(id, message.text || "", turnIndex);
      return entry ? [entry] : [];
    })
  )) as ConversationTimelineEntry[], [transcriptTurns]);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const columnRef = useRef<HTMLDivElement | null>(null);
  const heightsRef = useRef<number[]>([]);
  const stickToBottomRef = useRef(true);
  const lastFollowTop = useRef(0);
  const turnWasActiveRef = useRef(liveStreaming || liveTurnActive);
  const previousHistoryWindow = useRef(historyWindow);
  const previousSession = useRef(sessionId);
  const [windowRange, setWindowRange] = useState({start: 0, end: 0, topPad: 0, bottomPad: 0});

  const total = turns.length;

  useEffect(() => {
    const heights = heightsRef.current;
    while (heights.length < total) heights.push(DEFAULT_TURN_HEIGHT);
    if (heights.length > total) heights.length = total;
  }, [total]);

  const computeWindow = useCallback((forceBottom = false) => {
    const scroll = scrollRef.current;
    const viewportHeight = scroll ? scroll.clientHeight : 600;
    let scrollTop = scroll ? scroll.scrollTop : 0;
    const heights = heightsRef.current;

    if (forceBottom || stickToBottomRef.current) {
      const sumFn = lib().sumMessageHeights;
      const totalH = sumFn
        ? sumFn(heights, 0, total, DEFAULT_TURN_HEIGHT)
        : total * DEFAULT_TURN_HEIGHT;
      scrollTop = Math.max(0, totalH - viewportHeight);
    }

    const vw = lib().virtualWindow;
    if (vw) {
      return vw({
        total,
        scrollTop,
        viewportHeight,
        heights,
        defaultHeight: DEFAULT_TURN_HEIGHT,
        overscan: OVERSCAN,
      });
    }
    return {start: 0, end: total, topPad: 0, bottomPad: 0, totalHeight: total * DEFAULT_TURN_HEIGHT};
  }, [total]);

  const recompute = useCallback((forceBottom = false) => {
    const next = computeWindow(forceBottom);
    setWindowRange(previous =>
      previous.start === next.start && previous.end === next.end &&
      previous.topPad === next.topPad && previous.bottomPad === next.bottomPad
        ? previous
        : {start: next.start, end: next.end, topPad: next.topPad, bottomPad: next.bottomPad});
  }, [computeWindow]);

  const turnTop = useCallback((index: number) => {
    const sumFn = lib().sumMessageHeights;
    return sumFn
      ? sumFn(heightsRef.current, 0, index, DEFAULT_TURN_HEIGHT)
      : heightsRef.current.slice(0, index).reduce(
        (sum, height) => sum + (height || DEFAULT_TURN_HEIGHT), 0,
      );
  }, []);

  const revealMatch = useCallback((messageIndex: number) => {
    const turnIndex = transcriptTurns.findIndex(turn =>
      turn.users.some(row=>row.index===messageIndex) || turn.assistants.some(row=>row.index===messageIndex));
    if (turnIndex < 0 || !scrollRef.current) return;
    stickToBottomRef.current = false;
    scrollRef.current.scrollTo({top:turnTop(turnIndex),behavior:"instant"});
    recompute(false);
  }, [transcriptTurns,turnTop,recompute]);

  useLayoutEffect(()=>{
    if (previousHistoryWindow.current === historyWindow && previousSession.current === sessionId) return;
    previousSession.current = sessionId;
    previousHistoryWindow.current = historyWindow;
    heightsRef.current = [];
    lastFollowTop.current = 0;
    stickToBottomRef.current = !historyWindow && !match;
    recompute(stickToBottomRef.current);
  }, [sessionId,historyWindow,match,recompute]);

  useLayoutEffect(() => {
    const active = liveStreaming || liveTurnActive;
    if (active && !turnWasActiveRef.current && !match) {
      lastFollowTop.current = 0;
      stickToBottomRef.current = true;
    }
    turnWasActiveRef.current = active;
    recompute();
  }, [turns, recompute, liveStreaming, liveTurnActive, match]);

  const followEnd = useCallback(() => {
    const scroll = scrollRef.current;
    if (!scroll || !stickToBottomRef.current) return;
    const end = scroll.scrollHeight - scroll.clientHeight;
    const top = scroll.scrollTop;
    if (end - top >= 1) {
      // A token may render after a trackpad movement but before its scroll
      // event. Do not undo that movement while waiting for the event.
      if (top < lastFollowTop.current) {
        stickToBottomRef.current = false;
        return;
      }
      scroll.scrollTop = end;
    }
    lastFollowTop.current = scroll.scrollTop;
  }, []);

  useLayoutEffect(followEnd, [turns, windowRange, followEnd]);

  useLayoutEffect(() => {
    const scroll = scrollRef.current;
    if (!scroll) return;
    const onScroll = () => {
      // Even a small trackpad movement releases follow. Allow only fractional
      // rounding between scrollTop and the integer viewport measurements.
      stickToBottomRef.current = scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop < 1;
      if (stickToBottomRef.current) lastFollowTop.current = scroll.scrollTop;
      recompute();
    };
    scroll.addEventListener("scroll", onScroll, {passive: true});
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      ro = new ResizeObserver(() => {
        followEnd();
        recompute();
      });
      ro.observe(scroll);
      if (columnRef.current && (streaming || turnActive)) ro.observe(columnRef.current);
    }
    return () => {
      scroll.removeEventListener("scroll", onScroll);
      ro?.disconnect();
    };
  }, [followEnd, recompute, streaming, turnActive]);

  useLayoutEffect(() => {
    const column = columnRef.current;
    if (!column) return;
    let changed = false;
    column.querySelectorAll<HTMLElement>("[data-virt-index]").forEach(el => {
      const index = Number(el.dataset.virtIndex);
      if (!Number.isFinite(index) || index < 0) return;
      const style = window.getComputedStyle(el);
      const margin = (parseFloat(style.marginTop) || 0) + (parseFloat(style.marginBottom) || 0);
      const full = Math.ceil(el.getBoundingClientRect().height + margin);
      if (full > 0 && heightsRef.current[index] !== full) {
        heightsRef.current[index] = full;
        changed = true;
      }
    });
    if (changed) recompute(false);
  }, [windowRange, turns, recompute]);

  const freshStateRef = useRef<{
    session: string | null;
    knownIds: Set<string>;
    activeIds: Set<string>;
  }>({session: null, knownIds: new Set(), activeIds: new Set()});
  const freshTimersRef = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
  const [, setFreshTick] = useState(0);

  if (freshStateRef.current.session !== sessionId) {
    for (const timer of freshTimersRef.current.values()) clearTimeout(timer);
    freshTimersRef.current.clear();
    const initialIds = new Set<string>();
    for (const message of liveMessages) {
      if (message.role === "user" && message.localId) initialIds.add(message.localId);
    }
    freshStateRef.current = {session: sessionId, knownIds: initialIds, activeIds: new Set()};
  } else if (!historyWindow) {
    for (const message of liveMessages) {
      if (message.role === "user" && message.localId && !freshStateRef.current.knownIds.has(message.localId)) {
        freshStateRef.current.knownIds.add(message.localId);
        freshStateRef.current.activeIds.add(message.localId);
      }
    }
  }

  useEffect(() => {
    const active = freshStateRef.current.activeIds;
    for (const id of active) {
      if (freshTimersRef.current.has(id)) continue;
      const timer = setTimeout(() => {
        freshTimersRef.current.delete(id);
        if (freshStateRef.current.activeIds.delete(id)) {
          setFreshTick(tick => tick + 1);
        }
      }, FRESH_MESSAGE_MS);
      freshTimersRef.current.set(id, timer);
    }
  }, [sessionId, historyWindow, liveMessages]);

  useEffect(() => () => {
    for (const timer of freshTimersRef.current.values()) clearTimeout(timer);
    freshTimersRef.current.clear();
  }, []);

  const activeFreshIds = !historyWindow && freshStateRef.current.activeIds.size > 0
    ? new Set(freshStateRef.current.activeIds)
    : EMPTY_FRESH_IDS;

  const slice = useMemo(
    () => turns.slice(windowRange.start, windowRange.end),
    [turns, windowRange.start, windowRange.end],
  );

  const empty = !turns.length;

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (document.querySelector("dialog[open]")) return;
      const target = event.target as HTMLElement | null;
      const inField = Boolean(target && (target.tagName === "TEXTAREA" || target.tagName === "INPUT"));
      if ((event.ctrlKey || event.metaKey) && event.shiftKey && event.key.toLowerCase() === "c") {
        if (inField || window.getSelection()?.toString()) return;
        const last = [...messages].reverse().find(item => item.role === "assistant" && item.text);
        if (!last) return;
        event.preventDefault();
        copyText(last.text, "Response copied");
        return;
      }
      if (!event.shiftKey || (event.key !== "ArrowUp" && event.key !== "ArrowDown")) return;
      if (inField) return;
      if (!userTurnIndexes.length) return;
      event.preventDefault();
      const scroll = scrollRef.current;
      if (!scroll) return;
      const heights = heightsRef.current;
      const sumFn = lib().sumMessageHeights;
      const topFor = (index: number) => sumFn
        ? sumFn(heights, 0, index, DEFAULT_TURN_HEIGHT)
        : heights.slice(0, index).reduce((sum, height) => sum + (height || DEFAULT_TURN_HEIGHT), 0);
      const positions = userTurnIndexes.map(index => ({index, top: topFor(index)}));
      const targetPosition = event.key === "ArrowUp"
        ? ([...positions].reverse().find(item => item.top < scroll.scrollTop - 1) || positions[0])
        : (positions.find(item => item.top > scroll.scrollTop + 1) || positions[positions.length - 1]);
      if (!targetPosition) return;
      stickToBottomRef.current = false;
      scroll.scrollTop = targetPosition.top;
      recompute(false);
      requestAnimationFrame(() => requestAnimationFrame(() => {
        scroll.querySelector<HTMLElement>(`[data-virt-index="${targetPosition.index}"]`)?.focus({preventScroll: true});
      }));
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [messages, recompute, userTurnIndexes]);

  return <div className="messages-frame">
  {match && match.hit.id === sessionId ? <LazySurface key={`match-${sessionId}`} label="Search result" fallback={null}><HistoryMatchNavigation match={match} messages={messages}
    viewport={scrollRef} reveal={revealMatch}/></LazySurface> : null}
  <CompletionAnnouncement key={`completion-${sessionId || ""}`} active={liveStreaming || liveTurnActive} runId={liveRunId}
    admissionId={bound ? snapshot.admissionId : ""} optimisticId={activeTurnId} messages={liveMessages} error={liveError}/>
  {lastError ? <div className="chat-turn-error" role="alert">{lastError}</div> : null}
  <div className="messages-scroll scroll-fade-y" id="messages-scroll" ref={scrollRef}>
    <div className="message-column" id="message-column" ref={columnRef}>
      {empty ? <div className="runtime-chat-empty" data-writing={!!draft || undefined}>
        <ChatGarden sessionId={sessionId}/>
        <div className="chat-brand" role="img" aria-label="VARIANT-1">
          <BrandMark variant="wordmark" height={34} mutation={runtime?.mutationEffectiveEnabled}
            phase={!connected ? "offline" : runtime?.kernelState === "busy" ? "running" : "idle"}/>

        </div>
      </div> : <>
        <div
          className="virt-pad virt-pad--top"
          aria-hidden="true"
          style={{height: Math.max(0, Math.round(windowRange.topPad))}}
        />
        {slice.map((turn, offset) => {
          const index = windowRange.start + offset;
          return <div
            className="virt-item"
            data-virt-index={index}
            data-turn-has-user={turn.users.length ? "true" : undefined}
            tabIndex={-1}
            key={turn.key}
          >
            <ChatTurnGroup
              turn={turn}
              speechKey={speechKey}
              speechPhase={speechPhase}
              latestAssistantIndex={latestAssistantIndex}
              freshIds={activeFreshIds.size > 0 && turn.users.some(({message}) => Boolean(message.localId && activeFreshIds.has(message.localId))) ? activeFreshIds : EMPTY_FRESH_IDS}
            />
          </div>;
        })}
        <div
          className="virt-pad virt-pad--bottom"
          aria-hidden="true"
          style={{height: Math.max(0, Math.round(windowRange.bottomPad))}}
        />
      </>}
      {!historyWindow && waitingPeers.length ? <div className="chat-waiting-peers">{waitingPeers.map(item => <PeerTranscriptMessage key={item.ticket_id}
        message={{role: "user", text: "", origin: {kind: "peer", peer_id: item.origin!.peer_id, message_id: item.origin!.message_id},
          ...(item.origin!.content !== undefined ? {peerDisplay: {display_name: item.origin!.display_name, content: item.origin!.content}} : {})}}
        displayName={item.origin!.display_name}
        waiting={item.state === "parked" || item.state === "resume_queued" ? "Parked" : "Waiting for the current task"}/>)}</div> : null}
    </div>
  </div>
  <ConversationTimeline
    entries={timelineEntries}
    viewportRef={scrollRef}
    turnTop={turnTop}
    onManualNavigation={() => { stickToBottomRef.current = false; }}
  />
  </div>;
}
