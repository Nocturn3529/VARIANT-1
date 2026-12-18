import {useLayoutEffect} from "react";
import {useChatState} from "../chatStore";
import {detachedChatId} from "../runtime/viewIdentity";
import {useSessionContextState} from "../sessionContextStore";
import {useSessionState} from "../state/sessionStore";
import {ConfirmDialog} from "../ui/ConfirmDialog";
import {ChatNotice} from "./ChatNotice";
import {cancelHandoffReview, chatIsIdle, confirmHandoff, refreshHandoff, reviewHandoff, useHandoffPhase} from "./handoffReview";

const hints = {
  review: "Review changes before using Python tools in this chat.",
  busy: "Finish the current task or settings change, then check again.",
  kernel: "Close this chat’s Python session, then check again.",
  stale: "The saved tools changed. Recovery is unavailable for this version.",
  unavailable: "The app couldn’t verify the saved tools.",
};

export function ChatHandoffStatus() {
  const chat = useChatState();
  const id = chat.sessionId || "";
  const status = chat.runtime?.nativeHandoff;
  const navigating = !!useSessionState().pendingAction;
  useSessionContextState();
  const phase = useHandoffPhase(id);
  const setup = phase === "setup";
  const reviewLabel = chat.runtime?.catalogReleaseId === "" ? "Review setup" : "Review recovery";
  const parked = !!chat.inputQueue.snapshot?.items.length;
  const detached = !!detachedChatId();
  const ready = !detached && !navigating && chatIsIdle(chat) && status === "review";
  useLayoutEffect(() => () => cancelHandoffReview(id), [id]);
  useLayoutEffect(() => {
    if (!ready && (phase !== "saving" || navigating || !chat.connected)) cancelHandoffReview(id);
  }, [id, phase, ready, navigating, chat.connected]);
  if (!id || !status) return null;
  return <>
    <ChatNotice icon="layers" tone="warning" title="Python tools need review"
      detail={detached ? "Review this chat in the main window." : hints[status]} label="Python tool recovery">
      {!detached && (status === "review"
        ? <button type="button" disabled={!ready || !!phase} onClick={() => reviewHandoff(id)}>
          {phase === "checking" ? "Checking…" : phase === "saving" ? "Applying…" : reviewLabel}
        </button>
        : <button type="button" disabled={navigating || !chat.connected || !!phase} onClick={() => refreshHandoff(id)}>Check again</button>)}
    </ChatNotice>
    {ready && (phase === "review" || setup) && <ConfirmDialog danger
      title={setup ? "Set up Python tools for this chat?" : "Recover Python tools for this chat?"}
      message={setup
        ? "Python will start with no tool category selected. Rust tool permissions and drafts stay in Rust."
        : "This clears the selected tool category and retires previous custom tool versions, activations and drafts."}
      detail={"Mutation writes will turn off. Python will start a new generation the next time it runs."
        + (parked ? " Parked messages will wait until you choose Continue." : "")}
      confirmLabel={setup ? "Set up tools" : "Recover tools"}
      onCancel={() => cancelHandoffReview(id)} onConfirm={() => confirmHandoff(id)}/>}
  </>;
}
