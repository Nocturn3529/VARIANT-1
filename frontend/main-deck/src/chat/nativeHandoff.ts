import type {ChatRuntimeActionDoneMessage, ChatRuntimeActionRejectedMessage, ChatRuntimeMessage} from "../protocol/chatEvents";
import type {ChatRuntimeState} from "./types";

type Review = {
  id: string;
  receive(message: ChatRuntimeMessage | ChatRuntimeActionDoneMessage | ChatRuntimeActionRejectedMessage): void;
  cancel(): void;
};
export let handoffReview: Review | undefined;
export function setHandoffReview(review?: Review): void {
  handoffReview = review;
}

export function handoffStatus(row: Record<string, unknown>): ChatRuntimeState["nativeHandoff"] {
  const handoff = row.native_handoff as Record<string, unknown> | undefined;
  if (handoff?.required !== true) {
    if (row.native_handoff_required !== true) return;
    if (row.busy || row.configuration_pending) return "busy";
    if ((row.kernel as Record<string, unknown> | undefined)?.state !== "absent") return "kernel";
    return "review";
  }
  if (handoff.recoverable === true) return "review";
  if (handoff.reason === "kernel_open") return "kernel";
  if (handoff.reason === "runtime_busy") return "busy";
  if (handoff.reason === "witness_mismatch") return "stale";
  return "unavailable";
}
