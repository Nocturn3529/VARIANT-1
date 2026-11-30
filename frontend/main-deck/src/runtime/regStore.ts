import type { DeckRuntimeModule } from "./DeckRuntime";
import type { RuntimeContext } from "../types";
import type { WsMessage } from "../protocol";
import type {BackendConnectionState} from "./BackendClient";

export type StoreRegHooks = {
  setContext: (ctx: RuntimeContext) => void;
  setConnection: (status: BackendConnectionState) => void;
  ingest: (message: Record<string, unknown>) => void;
  enterView?: string;
  settingsCategory?: string | readonly string[];
  onEnter?: () => void;
  onSettings?: () => void;
  onStart?: () => void;
  parse?: (message: WsMessage) => WsMessage;
  subtitle?: (
    ctx: RuntimeContext,
    text: string,
    state: "ready" | "working" | "idle" | "offline",
  ) => void;
  onConnection?: (ctx: RuntimeContext, status: BackendConnectionState) => void;
  onHandle?: (ctx: RuntimeContext, message: WsMessage) => void;
};

function online(ctx: RuntimeContext) {
  return !!ctx.isOpen?.();
}

export function storeModuleHooks(hooks: StoreRegHooks): Omit<DeckRuntimeModule, "id" | "messageTypes"> {
  const {
    setContext,
    setConnection,
    ingest,
    enterView,
    settingsCategory: settingsCat,
    onEnter,
    onSettings,
    onStart,
    parse,
    subtitle,
    onConnection,
    onHandle,
  } = hooks;
  const settingsCategories = typeof settingsCat === "string"
    ? [settingsCat]
    : settingsCat || [];

  return {
    start(ctx) {
      setContext(ctx);
      onStart?.();
    },
    enter(ctx, view) {
      setContext(ctx);
      if (enterView && view === enterView && online(ctx)) onEnter?.();
    },
    settingsCategory(ctx, category) {
      setContext(ctx);
      if (settingsCategories.includes(category) && online(ctx)) onSettings?.();
    },
    connection(ctx, status) {
      setContext(ctx);
      setConnection(status);
      onConnection?.(ctx, status);
    },
    handle(ctx, message) {
      setContext(ctx);
      if (onHandle) {
        onHandle(ctx, message);
        return;
      }
      ingest(message as Record<string, unknown>);
    },
    parse,
    subtitle,
  };
}
