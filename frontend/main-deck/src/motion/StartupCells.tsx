import {useEffect, useRef} from "react";
import {useReducedMotion} from "../state/appearanceStore";

const STEP = 32;
const CLEAR_INNER = 155;
const CLEAR_OUTER = 290;

/**
 * Quiet rectilinear precision matrix behind StartupCover.
 * Keeps a generous dark clear-zone around screen center so the VARIANT-1
 * wordmark and loading caption never collide with background geometry.
 */
export function StartupCells() {
  const canvas = useRef<HTMLCanvasElement>(null);
  const reduced = useReducedMotion(document);

  useEffect(() => {
    const element = canvas.current;
    const ctx = element?.getContext("2d");
    if (!element || !ctx) return;

    let frame = 0;
    let last = 0;
    let time = reduced ? 1.8 : 0;
    let width = window.innerWidth;
    let height = window.innerHeight;

    const draw = () => {
      ctx.clearRect(0, 0, width, height);
      const cx = width / 2;
      const cy = height / 2;
      const maxRadius = Math.hypot(cx, cy) + STEP;
      const waveRadius = CLEAR_INNER + ((time * 135) % Math.max(240, maxRadius - CLEAR_INNER + 120));
      const startX = (cx % STEP) - STEP;
      const startY = (cy % STEP) - STEP;

      for (let y = startY; y < height + STEP; y += STEP) {
        const dy = y - cy;
        for (let x = startX; x < width + STEP; x += STEP) {
          const dx = x - cx;
          const dist = Math.hypot(dx, dy);
          if (dist < CLEAR_INNER) continue;

          // Smooth fade-in past the center clear-zone, gentle fade toward far edges.
          const innerFade = Math.min(1, (dist - CLEAR_INNER) / (CLEAR_OUTER - CLEAR_INNER));
          const outerFade = Math.max(0.18, 1 - dist / (maxRadius * 1.15));
          const edge = innerFade * innerFade * outerFade;
          if (edge < 0.02) continue;

          const waveDist = Math.abs(dist - waveRadius);
          const pulse = reduced ? 0 : Math.max(0, 1 - waveDist / 96);
          const peak = pulse * pulse;

          if (peak > 0.22) {
            ctx.fillStyle = `rgba(163, 230, 53, ${(edge * peak * 0.42).toFixed(3)})`;
            ctx.fillRect(x - 1, y - 1, 2.2, 2.2);
          } else {
            ctx.fillStyle = `rgba(234, 234, 234, ${(edge * (0.11 + peak * 0.16)).toFixed(3)})`;
            ctx.fillRect(x - 0.75, y - 0.75, 1.5, 1.5);
          }
        }
      }
    };

    const tick = (now: number) => {
      if (now - last >= 1000 / 24) {
        time += last ? Math.min(100, now - last) / 1000 : 0.04;
        last = now;
        draw();
      }
      frame = requestAnimationFrame(tick);
    };

    const sync = () => {
      cancelAnimationFrame(frame);
      last = 0;
      if (!document.hidden) {
        draw();
        if (!reduced) frame = requestAnimationFrame(tick);
      }
    };

    const resize = () => {
      width = window.innerWidth;
      height = window.innerHeight;
      const ratio = Math.min(1.5, window.devicePixelRatio || 1, 1920 / Math.max(1, width), 1080 / Math.max(1, height));
      element.width = Math.round(width * ratio);
      element.height = Math.round(height * ratio);
      ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
      sync();
    };

    document.addEventListener("visibilitychange", sync);
    window.addEventListener("resize", resize);
    resize();
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("visibilitychange", sync);
      window.removeEventListener("resize", resize);
    };
  }, [reduced]);

  return <canvas ref={canvas} width={128} height={128} className="startup-cells" aria-hidden="true"/>;
}
