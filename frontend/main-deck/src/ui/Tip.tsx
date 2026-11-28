/**
 * Warm-page custom tooltip primitive inspired by Hermes Agent's Tip.
 * Hermes Agent is MIT licensed, Copyright (c) 2025 Nous Research.
 *
 * - First hover waits 200ms so cursor sweeps across chrome stay quiet.
 * - Within 300ms of closing any tip, sibling triggers open immediately (0ms).
 * - Suppresses focus-reopen when the last input modality was pointer.
 * - Exits in 100ms drifting 2px toward its anchor; mounts zero DOM while closed.
 */
import {cloneElement, useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type FocusEvent, type PointerEvent, type ReactElement, type ReactNode} from "react";
import {createPortal} from "react-dom";
import {useReducedMotion} from "../state/appearanceStore";

const TIP_DELAY_MS = 200;
const TIP_WARM_WINDOW_MS = 300;
const TIP_EXIT_MS = 100;

let warmUntil = 0;

type Side = "top" | "bottom";

type ChildProps = {
  onPointerEnter?: (event: PointerEvent<HTMLElement>) => void;
  onPointerLeave?: (event: PointerEvent<HTMLElement>) => void;
  onPointerDown?: (event: PointerEvent<HTMLElement>) => void;
  onFocus?: (event: FocusEvent<HTMLElement>) => void;
  onBlur?: (event: FocusEvent<HTMLElement>) => void;
  "aria-describedby"?: string;
};

export function Tip({
  label,
  hint,
  side = "bottom",
  delayDuration = TIP_DELAY_MS,
  children,
}: {
  label: ReactNode;
  hint?: string;
  side?: Side;
  delayDuration?: number;
  children: ReactElement<ChildProps>;
}) {
  const reduced = useReducedMotion();
  const tipId = useId();
  const [phase, setPhase] = useState<"closed" | "open" | "leaving">("closed");
  const [coords, setCoords] = useState<{left: number; top: number; side: Side}>({left: 0, top: 0, side});
  const triggerElRef = useRef<HTMLElement | null>(null);
  const bubbleRef = useRef<HTMLDivElement | null>(null);
  const openTimerRef = useRef<number | null>(null);
  const exitTimerRef = useRef<number | null>(null);

  const clearTimers = useCallback(() => {
    if (openTimerRef.current != null) { window.clearTimeout(openTimerRef.current); openTimerRef.current = null; }
    if (exitTimerRef.current != null) { window.clearTimeout(exitTimerRef.current); exitTimerRef.current = null; }
  }, []);

  useEffect(() => clearTimers, [clearTimers]);

  const openNow = useCallback((el: HTMLElement) => {
    clearTimers();
    triggerElRef.current = el;
    setPhase("open");
  }, [clearTimers]);

  const scheduleOpen = useCallback((el: HTMLElement) => {
    clearTimers();
    triggerElRef.current = el;
    const wait = Date.now() < warmUntil ? 0 : delayDuration;
    if (wait <= 0) {
      setPhase("open");
    } else {
      openTimerRef.current = window.setTimeout(() => {
        openTimerRef.current = null;
        setPhase("open");
      }, wait);
    }
  }, [clearTimers, delayDuration]);

  const close = useCallback((instant = false) => {
    clearTimers();
    setPhase(current => {
      if (current === "closed") return "closed";
      warmUntil = Date.now() + TIP_WARM_WINDOW_MS;
      if (instant || reduced) return "closed";
      exitTimerRef.current = window.setTimeout(() => {
        exitTimerRef.current = null;
        setPhase("closed");
      }, TIP_EXIT_MS);
      return "leaving";
    });
  }, [clearTimers, reduced]);

  useLayoutEffect(() => {
    if (phase === "closed") return;
    const trigger = triggerElRef.current;
    const bubble = bubbleRef.current;
    if (!trigger || !bubble) return;
    const ownerWindow = trigger.ownerDocument.defaultView || window;
    const rect = trigger.getBoundingClientRect();
    const tipRect = bubble.getBoundingClientRect();
    const gap = 6;
    let resolvedSide: Side = side;
    if (side === "bottom" && rect.bottom + gap + tipRect.height > ownerWindow.innerHeight - 8 && rect.top - gap - tipRect.height >= 8) {
      resolvedSide = "top";
    } else if (side === "top" && rect.top - gap - tipRect.height < 8 && rect.bottom + gap + tipRect.height <= ownerWindow.innerHeight - 8) {
      resolvedSide = "bottom";
    }
    const rawLeft = rect.left + rect.width / 2 - tipRect.width / 2;
    const left = Math.max(8, Math.min(rawLeft, ownerWindow.innerWidth - tipRect.width - 8));
    const top = resolvedSide === "top" ? Math.max(8, rect.top - gap - tipRect.height) : Math.min(ownerWindow.innerHeight - tipRect.height - 8, rect.bottom + gap);
    setCoords({left, top, side: resolvedSide});
  }, [phase, side, label, hint]);

  if (!label) return children;

  const ownerDoc = triggerElRef.current?.ownerDocument || (typeof document !== "undefined" ? document : null);
  const childProps = children.props;

  const trigger = cloneElement(children, {
    "aria-describedby": phase !== "closed" ? [childProps["aria-describedby"], tipId].filter(Boolean).join(" ") : childProps["aria-describedby"],
    onPointerEnter: (event: PointerEvent<HTMLElement>) => {
      childProps.onPointerEnter?.(event);
      if (event.pointerType !== "touch") scheduleOpen(event.currentTarget);
    },
    onPointerLeave: (event: PointerEvent<HTMLElement>) => {
      childProps.onPointerLeave?.(event);
      close();
    },
    onPointerDown: (event: PointerEvent<HTMLElement>) => {
      childProps.onPointerDown?.(event);
      close(true);
    },
    onFocus: (event: FocusEvent<HTMLElement>) => {
      childProps.onFocus?.(event);
      const doc = event.currentTarget.ownerDocument;
      if (doc.documentElement.dataset.input === "pointer") return;
      let focusVisible = true;
      try { focusVisible = event.currentTarget.matches(":focus-visible"); } catch { /* jsdom */ }
      if (focusVisible) openNow(event.currentTarget);
    },
    onBlur: (event: FocusEvent<HTMLElement>) => {
      childProps.onBlur?.(event);
      close(true);
    },
  });

  return <>
    {trigger}
    {phase !== "closed" && ownerDoc ? createPortal(
      <div
        ref={bubbleRef}
        id={tipId}
        role="tooltip"
        className="deck-tip"
        data-side={coords.side}
        data-leaving={phase === "leaving" ? "true" : undefined}
        style={{left: coords.left, top: coords.top}}
      >
        <span>{label}</span>
        {hint ? <span className="deck-tip__hint">{hint}</span> : null}
      </div>,
      ownerDoc.body,
    ) : null}
  </>;
}
