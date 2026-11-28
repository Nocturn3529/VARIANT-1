/**
 * Synchronized sleeping live-status dot inspired by Hermes Agent's StatusPulse.
 * Hermes Agent is MIT licensed, Copyright (c) 2025 Nous Research.
 *
 * One shared 4.5s timer fires a single finite Web Animation across all active
 * dots so the compositor sleeps completely between beats instead of holding
 * infinite CSS keyframe animations awake.
 */
import {useEffect, useRef} from "react";
import {useControlMotion} from "./useControlMotion";

const PULSE_INTERVAL_MS = 4500;
const PULSE_DURATION_MS = 480;

const pulseTargets = new Set<HTMLElement>();
let sharedTimer: number | null = null;

function firePulseBeat() {
  for (const el of pulseTargets) {
    if (!el.isConnected || typeof el.animate !== "function") continue;
    try {
      el.animate(
        [
          {opacity: 1, transform: "scale(1)"},
          {opacity: 0.38, transform: "scale(1.32)"},
          {opacity: 1, transform: "scale(1)"},
        ],
        {duration: PULSE_DURATION_MS, easing: "cubic-bezier(.2, .8, .2, 1)", iterations: 1},
      );
    } catch { /* ignore unsupported animation environments */ }
  }
}

function registerPulse(el: HTMLElement) {
  pulseTargets.add(el);
  if (sharedTimer == null && typeof window !== "undefined") {
    sharedTimer = window.setInterval(firePulseBeat, PULSE_INTERVAL_MS);
  }
  return () => {
    pulseTargets.delete(el);
    if (!pulseTargets.size && sharedTimer != null) {
      window.clearInterval(sharedTimer);
      sharedTimer = null;
    }
  };
}

export function StatusPulse({active = true, className = ""}: {active?: boolean; className?: string}) {
  const motion = useControlMotion();
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (!active || !motion || !ref.current) return;
    return registerPulse(ref.current);
  }, [active, motion]);
  return <i ref={ref} className={className} aria-hidden="true"/>;
}
