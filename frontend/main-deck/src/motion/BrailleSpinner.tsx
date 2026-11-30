import type {CSSProperties} from "react";
import {useControlMotion} from "./useControlMotion";

const FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"] as const;
const INTERVAL_MS = 80;

export function BrailleSpinner({className = "", label}: {className?: string; label?: string}) {
  const motion = useControlMotion();
  const vars = {"--braille-frames": FRAMES.length, "--braille-duration": `${FRAMES.length * INTERVAL_MS}ms`} as CSSProperties;
  return <span className={`braille-spinner ${className}`.trim()} role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : true}>
    <span className="braille-spinner__window" data-paused={motion ? undefined : "true"}>
      <span className="braille-spinner__strip" style={vars}>{FRAMES.map(frame => <span key={frame}>{frame}</span>)}</span>
    </span>
  </span>;
}
