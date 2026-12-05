import type {CSSProperties} from "react";
import type {MicPhase} from "../runtime/MicController";
import {useControlMotion} from "../motion/useControlMotion";

export function MicGlyph({phase}: {phase: MicPhase}) {
  const motion = useControlMotion();
  return <span className="composer-mic-glyph" data-phase={phase} data-motion={motion ? "on" : "off"} aria-hidden="true">
    <svg viewBox="0 0 28 28" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round">
      <g className="mic-glyph__symbol"><rect x="11" y="5" width="6" height="12" rx="3"/><path d="M7.5 13a6.5 6.5 0 0 0 13 0M14 19.5V23m-3 0h6"/></g>
      <g className="mic-glyph__wave">
        {[7,10.5,14,17.5,21].map((x,index) => <path key={x} d={`M${x} ${index===2 ? 5 : index%2 ? 8 : 10}V${index===2 ? 23 : index%2 ? 20 : 18}`} style={{"--wave-delay":`${index*-170}ms`} as CSSProperties}/>)}
      </g>
      <g className="mic-glyph__echo"><path d="M5 9a12 12 0 0 0 0 10M23 9a12 12 0 0 1 0 10"/></g>
      <circle className="mic-glyph__orbit" cx="14" cy="14" r="11" strokeDasharray="12 58"/>
    </svg>
  </span>;
}
