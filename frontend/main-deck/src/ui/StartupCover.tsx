import {StartupCells} from "../motion/StartupCells";
import {DecodeText} from "../motion/DecodeText";
import {BrandMark} from "./BrandMark";
import {useEffect, useLayoutEffect, useRef, useState} from "react";
import {useChatState} from "../chatStore";
import {useSessionState} from "../state/sessionStore";
import {useReducedMotion} from "../state/appearanceStore";

type BootPhase = "live" | "text-out" | "overlay-out" | "gone";

const TEXT_OUT_MS = 220;
const OVERLAY_OUT_MS = 280;

export function StartupCover() {
  const chat = useChatState(), sessions = useSessionState();
  const reduced = useReducedMotion();
  const skipBoot = !window.variant1Deck?.getBackendInfo || new URLSearchParams(window.location.search).has("fixture");
  const [phase, setPhase] = useState<BootPhase>(skipBoot ? "gone" : "live");
  const [slow, setSlow] = useState(false);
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

  if (phase === "gone") return null;

  const dismiss = () => {
    coldBootDoneRef.current = true;
    setPhase(reduced ? "gone" : "overlay-out");
  };

  return <div className="startup-cover" data-phase={phase} role="status" aria-live="polite">
    <StartupCells/>
    <div className="startup-cover__content">
      <BrandMark variant="wordmark" height={34} phase={phase === "live" ? "running" : "idle"} label="VARIANT-1"/>
      <DecodeText
        className="startup-cover__line"
        text="LOADING"
        prefix={4}
        active={phase === "live"}
        loop
        cursor
      />
      {slow ? <>
        <p>{"Startup is taking longer than usual. You can inspect the connection while it continues."}</p>
        <button type="button" onClick={dismiss}>Show connection details</button>
      </> : null}
    </div>
  </div>;
}
