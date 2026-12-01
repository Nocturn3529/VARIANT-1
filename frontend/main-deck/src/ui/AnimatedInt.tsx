/**
 * DOM-direct spring-smoothed integer readout inspired by Hermes Agent's AnimatedInt.
 * Hermes Agent is MIT licensed, Copyright (c) 2025 Nous Research.
 *
 * Updates textContent directly inside requestAnimationFrame so diff counters
 * glide smoothly with zero React re-renders per frame and snap instantly under
 * reduced motion.
 */
import {useEffect, useRef} from "react";
import {useReducedMotion} from "../state/appearanceStore";

const DURATION_MS = 240;

export function AnimatedInt({value, prefix = ""}: {value: number; prefix?: string}) {
  const reduced = useReducedMotion();
  const ref = useRef<HTMLSpanElement>(null);
  const shownRef = useRef(value);
  const frameRef = useRef<number | null>(null);

  useEffect(() => {
    const node = ref.current;
    if (!node) return;
    const from = shownRef.current;
    const to = Math.round(Number(value) || 0);
    if (frameRef.current != null) {
      window.cancelAnimationFrame(frameRef.current);
      frameRef.current = null;
    }
    if (reduced || from === to) {
      shownRef.current = to;
      node.textContent = `${prefix}${to}`;
      return;
    }
    const started = performance.now();
    const step = (now: number) => {
      const t = Math.min(1, (now - started) / DURATION_MS);
      const eased = 1 - (1 - t) ** 3;
      const next = Math.round(from + (to - from) * eased);
      shownRef.current = next;
      if (ref.current) ref.current.textContent = `${prefix}${next}`;
      if (t < 1) frameRef.current = window.requestAnimationFrame(step);
      else frameRef.current = null;
    };
    frameRef.current = window.requestAnimationFrame(step);
    return () => {
      if (frameRef.current != null) {
        window.cancelAnimationFrame(frameRef.current);
        frameRef.current = null;
      }
    };
  }, [value, prefix, reduced]);

  return <span ref={ref}>{prefix}{Math.round(Number(value) || 0)}</span>;
}
