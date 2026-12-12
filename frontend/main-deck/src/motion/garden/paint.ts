import type {ChatScene} from "../../state/appearanceStore";
import {cellColony} from "./cells";
import {meadow, fireflies, type Scene} from "./scenery";
import {sprout, welcomeField} from "./sprout";
import {moth, snail} from "./visitors";

const draw = {sprout, moth, snail};
const fps = 12;

function scenery(canvas: HTMLCanvasElement, scene: ChatScene | "welcome") {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  if (scene === "welcome") return welcomeField(ctx);
  if (scene === "mascot" || scene === "logo") return;

  // Two CSS pixels per dot, with a fixed memory ceiling on large displays.
  const scale = Math.max(2, canvas.clientWidth / 1024, canvas.clientHeight / 640);
  const w = Math.round(canvas.clientWidth / scale), h = Math.round(canvas.clientHeight / scale);
  if (!w || !h) return;
  canvas.width = w;
  canvas.height = h;
  const layer: Scene = {w, h, ctx};
  if (scene === "cells") return cellColony(layer);
  const paint = scene === "meadow" ? meadow : fireflies;
  return (seconds: number) => {
    ctx.clearRect(0, 0, w, h);
    paint(layer, seconds);
  };
}

export function paintGarden(actor: HTMLCanvasElement, background: HTMLCanvasElement,
  species: keyof typeof draw, scene: ChatScene | "welcome", reduced: boolean) {
  const owner = actor.ownerDocument;
  const view = owner.defaultView;
  const ctx = actor.getContext("2d");
  if (!view || !ctx) return;

  let timer: number | undefined;
  let disposed = false;
  let visible = true;
  let frame = 0;
  // ResizeObserver delivers the initial size as well as subsequent resizes.
  // Let it allocate the backdrop once, after layout and outside the clock.
  let paintScene: ReturnType<typeof scenery>;
  const dynamic = scene !== "welcome" && scene !== "mascot" && scene !== "logo";
  if (!dynamic) scenery(background, scene);
  const paint = () => {
    ctx.clearRect(0, 0, actor.width, actor.height);
    draw[species](ctx, frame / fps, scene === "welcome");
    paintScene?.(frame / fps);
  };
  // No animation loop in the background or with reduced motion. Keep a still
  // frame even when the app opens behind another window.
  const sync = () => {
    view.clearInterval(timer);
    if (!disposed && !reduced && visible && !owner.hidden && owner.hasFocus()) {
      timer = view.setInterval(() => { frame++; paint(); }, Math.ceil(1000 / fps));
    }
  };
  paint();
  const bounds = new view.ResizeObserver(() => {
    if (disposed) return;
    paintScene = scenery(background, scene);
    paintScene?.(frame / fps);
  });
  if (dynamic) bounds.observe(background);
  const observer = new view.IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    sync();
  });
  observer.observe(actor);
  view.addEventListener("focus", sync);
  view.addEventListener("blur", sync);
  owner.addEventListener("visibilitychange", sync);
  sync();
  return () => {
    disposed = true;
    view.clearInterval(timer);
    observer.disconnect();
    bounds.disconnect();
    view.removeEventListener("focus", sync);
    view.removeEventListener("blur", sync);
    owner.removeEventListener("visibilitychange", sync);
  };
}
