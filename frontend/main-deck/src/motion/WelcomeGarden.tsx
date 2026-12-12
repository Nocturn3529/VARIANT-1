import {useEffect, useRef} from "react";
import {useAppearance, useReducedMotion, type ChatScene} from "../state/appearanceStore";
import {useSurfaceDocument} from "../ui/SurfaceDocument";
import {kernelSeed} from "./kernelField";

// New chats have random IDs. A stable draw keeps the same visitor across
// rerenders, window handoffs, and returning from Settings.
export function mascotForChat(id: string | null) {
  const roll = id ? kernelSeed(id) % 10 : 0;
  return roll === 9 ? "snail" : roll === 8 ? "moth" : "sprout";
}

function Garden({scene, sessionId = null}: {scene: ChatScene | "welcome"; sessionId?: string | null}) {
  const backdrop = useRef<HTMLCanvasElement>(null);
  const mascot = useRef<HTMLCanvasElement>(null);
  const reduced = useReducedMotion(useSurfaceDocument());
  const species = mascotForChat(sessionId);
  const welcome = scene === "welcome";
  useEffect(() => {
    const actor = mascot.current;
    const background = backdrop.current;
    if (!actor || !background || !actor.ownerDocument.defaultView?.CanvasRenderingContext2D) return;
    let disposed = false;
    let stop: (() => void) | undefined;
    void import("./garden/paint").then(({paintGarden}) => {
      if (!disposed) stop = paintGarden(actor, background, species, scene, reduced);
    }).catch(() => { /* A failed illustration must leave the wordmark and chat usable. */ });
    return () => { disposed = true; stop?.(); };
  }, [species, scene, reduced]);
  return <div className={welcome ? "welcome-garden" : "chat-garden"} aria-hidden="true">
    <canvas ref={backdrop} className="garden-scene" data-scene={scene} width={236} height={54}/>
    <canvas ref={mascot} className="garden-mascot" data-mascot={species} width={welcome ? 236 : 140} height={welcome ? 54 : 34}/>
  </div>;
}

export function WelcomeGarden() {
  return <Garden scene="welcome"/>;
}

export function ChatGarden({sessionId}: {sessionId: string | null}) {
  const {scene} = useAppearance();
  return scene === "logo" ? null : <Garden scene={scene} sessionId={sessionId}/>;
}
