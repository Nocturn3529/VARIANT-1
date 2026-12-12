import {StartupCells} from "../motion/StartupCells";
import {DecodeText} from "../motion/DecodeText";
import {BrandMark} from "./BrandMark";
import {useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore} from "react";
import {getDeckRuntime} from "../runtime/runtimeBridge";
import {detachedChatId} from "../runtime/viewIdentity";
import {useChatState} from "../chatStore";
import {useSessionState} from "../state/sessionStore";
import {useReducedMotion} from "../state/appearanceStore";

type BootPhase = "live" | "text-out" | "overlay-out" | "gone";

const TEXT_OUT_MS = 220;
const OVERLAY_OUT_MS = 280;
const noSubscribe = () => () => {};
const noStatus = () => null;

export function StartupCover({onReady}: {onReady?: (ready: true) => void} = {}) {
  const chat = useChatState(), sessions = useSessionState();
  const reduced = useReducedMotion();
  const skipBoot = !window.variant1Deck?.getBackendInfo || new URLSearchParams(window.location.search).has("fixture");
  const [phase, setPhase] = useState<BootPhase>(skipBoot ? "gone" : "live");
  const [slow, setSlow] = useState(false);
  const [actionError, setActionError] = useState("");
  const [retrying, setRetrying] = useState(false);
  const runtime = getDeckRuntime();
  const launch = useSyncExternalStore(runtime?.subscribeLaunchStatus ?? noSubscribe, runtime?.getLaunchStatus ?? noStatus);
  const failed = launch?.status === "failed";
  // Cold-boot-only: once ready, subsequent reconnects never re-block the Deck.
  const coldBootDoneRef = useRef(skipBoot);

  useLayoutEffect(() => { document.getElementById("variant1-boot")?.remove(); }, []);
  useLayoutEffect(() => {
    const ready = phase === "gone" || phase === "overlay-out";
    document.body.dataset.startup = ready ? "ready" : "loading";
    return () => { delete document.body.dataset.startup; };
  }, [phase]);

  useEffect(() => {
    if (coldBootDoneRef.current || phase !== "live") return;
    if (chat.connected && !sessions.loading && (sessions.displayedSessionId || !sessions.items.length)) {
      coldBootDoneRef.current = true;
      setPhase(reduced ? "gone" : "text-out");
    }
  }, [chat.connected, sessions.loading, sessions.displayedSessionId, sessions.items.length, phase, reduced]);

  useEffect(() => {
    if (phase === "text-out") {
      const id = window.setTimeout(() => setPhase("overlay-out"), TEXT_OUT_MS);
      return () => window.clearTimeout(id);
    }
    if (phase === "overlay-out") {
      const id = window.setTimeout(() => setPhase("gone"), OVERLAY_OUT_MS);
      return () => window.clearTimeout(id);
    }
  }, [phase]);

  useEffect(() => {
    if (phase !== "live") return;
    const timer = window.setTimeout(() => setSlow(true), 30000);
    return () => window.clearTimeout(timer);
  }, [phase]);

  useEffect(() => { if (phase === "gone") onReady?.(true); }, [phase, onReady]);

  if (phase === "gone") return null;

  const dismiss = () => {
    coldBootDoneRef.current = true;
    setPhase(reduced ? "gone" : "overlay-out");
  };

  async function run(action: (() => Promise<{ok?: boolean}>) | undefined, message: string) {
    setActionError("");
    try {
      if ((await action?.())?.ok) return;
    } catch { /* Keep errors visible above the startup cover. */ }
    setActionError(message);
  }

  const api = window.variant1Deck;
  return <div className="startup-cover" data-phase={phase} role="status" aria-live="polite">
    <StartupCells/>
    <div className="startup-cover__content">
      <BrandMark variant="wordmark" height={34} phase={phase === "live" ? "running" : "idle"} label="VARIANT-1"/>
      <DecodeText
        className="startup-cover__line"
        text={failed ? (launch.terminal ? "STARTUP FAILED" : "RETRYING") : "LOADING"}
        prefix={4}
        active={phase === "live" && !failed}
        loop
        cursor={!failed}
      />
      {failed || slow ? <>
        <p>{failed ? launch.detail || "The backend could not start." : "Startup is taking longer than usual."}
          {failed && !launch.terminal ? " VARIANT-1 will retry automatically." : ""}</p>
        <div className="startup-cover__actions">
          {detachedChatId() ? <button type="button" onClick={() => void run(api?.openMainWindow, "Could not open the main window.")}>Open main window</button> : <>
            {api?.openMonitor && <button type="button" onClick={() => void run(api.openMonitor, "Could not open the log monitor.")}>Open logs</button>}
            {failed && api?.retryBackend && <button type="button" disabled={retrying} onClick={async () => {
              setRetrying(true);
              await run(api.retryBackend, "Could not retry startup.");
              setRetrying(false);
            }}>Retry</button>}
          </>}
          <button type="button" onClick={dismiss}>Continue offline</button>
        </div>
        {actionError && <p role="alert">{actionError}</p>}
      </> : null}
    </div>
  </div>;
}
