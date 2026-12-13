import type {
  ChatRuntimeState,
  MutationTogglePending,
} from "./types";
import {isActionSurface} from "./runtimeProfile";

export type MutationToggleControlState = {
  visible: boolean;
  checked: boolean;
  disabled: boolean;
  title: string;
  valueText: string;
};

export function mutationToggleControlState(input: {
  runtime: ChatRuntimeState | null;
  pending: MutationTogglePending | null;
  connected: boolean;
  turnActive: boolean;
  sessionId: string | null;
}): MutationToggleControlState {
  const {runtime, pending, connected, turnActive, sessionId} = input;
  const checked = Boolean(runtime?.mutationEnabled);
  const visible = isActionSurface(runtime?.actionSurface);
  const statusReason = runtime?.mutationToggleReason || (
    checked
      ? "Mutation authoring is on for this chat"
      : "Mutation authoring is off; activated session tools remain available"
  );

  let title = statusReason;
  if (pending) {
    title = pending.readId ? "Checking the saved mutation setting…" : "Changing mutation authority…";
  } else if (!connected) {
    title = "Reconnect to VARIANT-1 before changing mutation authority";
  } else if (!sessionId) {
    title = "Open a chat session before changing mutation authority";
  } else if (turnActive) {
    title = "Finish or stop the active turn before changing mutation authority";
  } else if (runtime?.busy) {
    title = "Checking whether the turn has finished…";
  } else if (!runtime?.mutationToggleAvailable || runtime.mutationToggleLocked) {
    title = runtime?.mutationToggleReason || "Mutation authority is unavailable for this chat";
  } else if (checked && !runtime.mutationEffectiveEnabled) {
    title = "Mutation authoring is on but temporarily frozen by the operator";
  }

  return {
    visible,
    checked,
    disabled: Boolean(
      pending
      || !connected
      || !sessionId
      || turnActive
      || runtime?.busy
      || !runtime?.mutationToggleAvailable
      || runtime.mutationToggleLocked
    ),
    title,
    valueText: pending
      ? (pending.readId ? "Checking…" : pending.enabled ? "Turning on…" : "Turning off…")
      : (checked ? "On" : "Off"),
  };
}
