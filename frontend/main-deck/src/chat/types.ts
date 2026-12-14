import type {InputQueueSnapshot,InputQueueItem} from "../protocol/chatQueue";
import type {ProviderThoughtSource} from "../protocol/chatEvents";

export type ChatAttachment = {
  id: string;
  name: string;
  kind: "image" | "text" | "path" | "folder" | "peer";
  mime: string;
  data?: string;
  text?: string;
  path?: string;
  previewUrl?: string;
  size: number;
};

export type ChatBrowserReference = {tabId: string; title: string; url: string};

export type ChatEvidenceKind = "file" | "folder" | "url" | "screen" | "search" | "command";

export type ChatEvidence = {
  id: string;
  kind: ChatEvidenceKind;
  label: string;
  value: string;
  tool?: string;
};

export type ChatTurnStep = {
  omittedBefore?: number;
  summaryState?: "running" | "done" | "discarded" | "cancelled";
  summarySource?: ProviderThoughtSource;
  summaryRevision?: number;
  peerMessage?:import("../protocol/peerActivity").PeerActivity;
  peerInbound?: Readonly<{peer_id: string; message_id: string; display_name: string; content?: string}>;
  id: string;
  kind: "tool" | "note" | "step" | "thinking" | "text";
  segment?: number;
  label: string;
  detail?: string;
  status?: "running" | "ok" | "error" | "done" | "cancelled" | "interrupted" | "timed_out" | "skipped" | "degraded" | "unknown";
  tool?: string;
  callId?: string;
  rawStatus?: string;
  argsPreview?: string;
  resultPreview?: string;
  cellAction?: string;
  startedAt?: number;
  completedAt?: number;
  durationMs?: number;
  admissionMs?: number;
  key?: string;
  evidence?: ChatEvidence[];
  ts: number;
};

export type ChatTurnReceipt = {
  model: string;
  provider: string;
  route: "local" | "cloud" | "";
  durationMs: number;
  promptTokens: number | null;
  cachedInputTokens: number | null;
  toolCount: number;
  measurement: string;
};

export type ChatMessage = {
  nodeId?: string;
  historyExcerpt?: {start: number; end: number; total: number};
  historyPeer?: boolean;
  admissionId?: string;
  inputBoundary?: boolean;
  runId?: string;
  role: "user" | "assistant";
  text: string;
  origin?:{kind:"peer";peer_id:string;message_id:string};
  goalOrigin?:{event:"submission"|"continuation";goal_id?:string};
  goalEvent?:{event:"achieved";goal_id:string;time_used_s:number;tokens_used:number};
  peerDisplay?:{display_name:string;content:string};
  ts?: number;
  streaming?: boolean;
  localId?: string;
  optimisticTurnId?: string;
  optimisticDraft?: string;
  optimisticOwnsComposer?: boolean;
  optimisticAttachmentRetry?: ChatAttachment[];
  ticketId?: string;
  activeInputAccepted?: boolean;
  activeInputState?: "queued" | "delivered";
  attachments?: ChatAttachment[];
  references?: ChatBrowserReference[];
  steps?: ChatTurnStep[];
  delivery?: "steer" | "follow_up";
  receipt?: ChatTurnReceipt;
  outcome?: "error" | "stopped";
  durability?: "durable" | "failed";
  tracePersistence?: "pending" | "saved" | "failed";
};

type DeliveryCheck = {
  uncertain?: boolean;
  readId?: string;
  readAt?: number;
  checkFailed?: boolean;
};

export type PendingActiveInput = DeliveryCheck & {
  sentAt?: number;
  ownsComposer?: boolean;
  optimisticTurnId: string;
  localId: string;
  text: string;
  delivery: "steer" | "follow_up";
};

export type MutationTogglePending = {
  requestId: string;
  readId?: string;
  enabled: boolean;
  baseRevision: number;
};

export type ChatSessionMeta = {
  id: string;
  title: string;
  created_at?: number;
  updated_at?: number;
  message_count?: number;
  pinned?: boolean;
  archived?: boolean;
};

export type SubtitleState = "ready" | "working" | "idle" | "offline";

export type ChatRuntimeState = {
  nativeHandoff?: "review" | "kernel" | "busy" | "stale" | "unavailable";
  inputQueue?: InputQueueSnapshot;
  pauseState?: "pausing" | "paused" | "running" | "idle";
  pauseRevision?: number;
  busy?: boolean;
  activeAdmissionId?: string;
  activeRunId?: string;
  actionSurface: string;
  trustProfile: string;
  catalogReleaseId: string;
  selectedCategoryId: string;
  mountRevision: number;
  overlayRevision: number;
  kernelState: string;
  kernelGeneration: number;
  activeSlots: number;
  probationSlots: number;
  activeChildren: number;
  queuedInputs: number;
  continuationState: string;
  warning: string;
  mutationEnabled: boolean;
  mutationEffectiveEnabled: boolean;
  mutationAuthorityRevision: number;
  mutationToggleAvailable: boolean;
  mutationToggleLocked: boolean;
  mutationToggleReason: string;
};

export type SpeechPhase = "idle" | "loading" | "playing";

export type ChatState = {
  agentTeam: import("../protocol/children").AgentTeamState;
  goal: import("../protocol/goals").ChatGoalState;
  inputQueue: {
    snapshot:InputQueueSnapshot|null;
    synced:boolean;
    recent:readonly InputQueueItem[];
    refreshRequestId?:string;
    error?:string;
    action?:{operation:"continue"|"remove";requestId:string;ticket:InputQueueItem;revision:number;uncertain?:boolean};
    continuation?:{ticket:InputQueueItem;requestId:string;groupId:string;baseRevision:number;started:boolean;finished:boolean};
  };
  connected: boolean;
  clientId: string;
  sessionId: string | null;
  title: string;
  messages: ChatMessage[];
  turnActive: boolean;
  streaming: boolean;
  streamText: string;
  streamSegment?: number;
  subtitle: string;
  subtitleState: SubtitleState;
  lastError: string;
  draft: string;
  attachments: ChatAttachment[];
  references: ChatBrowserReference[];
  attachmentsPreparing: number;
  deliveryMode: "steer" | "follow_up";
  stopPending: boolean;
  pause: {
    admissionId: string;
    runId: string;
    state: "pausing" | "paused" | "running" | "idle";
    revision: number;
    synced: boolean;
    pending?: {requestId:string; action:"pause"|"resume"; baseRevision:number};
  } | null;
  speechKey: string | null;
  speechPhase: SpeechPhase;
  turnSteps: ChatTurnStep[];
  peerWaits?: readonly {runId: string; outerCallId: string; callId: string; messageId: string}[];
  queuedFollowUps: number;
  activeTurnId: string | null;
  initialSubmission?: DeliveryCheck & {id:string; requestId:string; user:ChatMessage};
  retrySubmission?: {id:string; contents:string};
  recoveredInput?: {text:string; attachments:ChatAttachment[]; references:ChatBrowserReference[]};
  pendingTurnCommit?: {owner: string; appended?: import("../protocol/chatEvents").ChatAppendedMessage; failed?: boolean};
  pendingActiveInputs: PendingActiveInput[];
  mutationTogglePending: MutationTogglePending | null;
  runtime: ChatRuntimeState | null;
  orphanedTask: Readonly<Record<string, unknown>> | null;
};
