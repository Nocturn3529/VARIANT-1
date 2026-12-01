/**
 * Monospace ASCII scramble-decode status label inspired by Hermes Agent's DecodeText.
 * Hermes Agent is MIT licensed, Copyright (c) 2025 Nous Research.
 */
import {useEffect, useState, type ComponentProps} from "react";
import {useControlMotion} from "./useControlMotion";
import {useReducedMotion} from "../state/appearanceStore";

export const DECODE_SCRAMBLE_CHARS = "/\\|-_=+<>~:*";
const TICK_MS = 45;
const HOLD_TICKS = 16;

function scramble(tail: string, resolved: number): string {
  return Array.from(tail, (ch, index) => (
    ch === " " || index < resolved
      ? ch
      : DECODE_SCRAMBLE_CHARS[(Math.random() * DECODE_SCRAMBLE_CHARS.length) | 0]
  )).join("");
}

export interface DecodeTextProps extends Omit<ComponentProps<"span">, "prefix"> {
  text: string;
  /** Leading character count that always remains legible. */
  prefix?: number;
  /** Freeze on resolved text when false (for exit choreography). */
  active?: boolean;
  /** Replay after hold on live boot/connecting surfaces; default settles once. */
  loop?: boolean;
  /** Show a dithered monospace cursor square after the label. */
  cursor?: boolean;
}

export function DecodeText({
  text,
  prefix = 0,
  active = true,
  loop = false,
  cursor = false,
  className = "",
  ...props
}: DecodeTextProps) {
  const reduced = useReducedMotion();
  const attentive = useControlMotion();
  const staticPrefix = text.slice(0, prefix);
  const tailText = text.slice(prefix);
  const [tail, setTail] = useState(tailText);

  useEffect(() => {
    if (!active || reduced || !attentive || !tailText) {
      setTail(tailText);
      return;
    }
    let resolved = 0;
    let hold = 0;
    const id = window.setInterval(() => {
      if (resolved >= tailText.length) {
        hold += 1;
        if (hold > HOLD_TICKS) {
          if (loop) { resolved = 0; hold = 0; }
          else window.clearInterval(id);
        }
        setTail(tailText);
        return;
      }
      resolved += 0.5;
      setTail(scramble(tailText, Math.floor(resolved)));
    }, TICK_MS);
    return () => window.clearInterval(id);
  }, [active, attentive, loop, reduced, tailText]);

  return <span className={`decode-text ${className}`.trim()} {...props}>
    {staticPrefix}{tail}
    {cursor ? <span className="decode-text__cursor" aria-hidden="true"/> : null}
  </span>;
}
