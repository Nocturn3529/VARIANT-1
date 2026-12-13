import {findGroup, isChatPane, type DropPosition, type LayoutNode} from "./layoutModel";
import {paneInGrid, splitTracks, type TrackContext} from "./trackModel";
import {getWorkbenchState, planWorkbenchMove} from "./workbenchStore";

type Bounds = Pick<DOMRect, "left" | "top" | "width" | "height">;
type Point = Pick<DragEvent, "clientX" | "clientY">;

export function dropEdge(rect: Bounds, point: Point, canStack = true): DropPosition {
  const x = (point.clientX - rect.left) / Math.max(1, rect.width);
  const y = (point.clientY - rect.top) / Math.max(1, rect.height);
  const dx = Math.min(x, 1 - x), dy = Math.min(y, 1 - y);
  if (canStack && Math.min(dx, dy) >= .25) return "center";
  // A chat is always a tile. Use the whole target for the four split
  // directions, with the exact midpoint retaining the usual right split.
  if (!canStack && Math.min(dx, dy) > .49) return "right";
  if (dx < dy) return x < .5 ? "left" : "right";
  return y < .5 ? "top" : "bottom";
}

// Moving the last tab out of a group can collapse a whole branch. Project
// from the root of the resulting tree, not a percentage of the hover target.
export function dropBounds(
  node: LayoutNode, destination: string, context: TrackContext, rect: Bounds,
  scroll: (id: string, horizontal: boolean) => number = () => 0,
): Bounds | null {
  if (node.type === "group") return node.id === destination ? rect : null;
  const row = node.orientation === "row";
  const length = row ? rect.width : rect.height;
  const {items, sizes, overflow} = splitTracks(node, context, length);
  const index = items.findIndex(item => item.track.max && findGroup(item.child, destination));
  if (index < 0) return null;
  let start = 0;
  for (let i = 0; i < index; i++) if (items[i].track.max) start += sizes[i] + 1;
  const size = sizes[index];
  if (overflow) {
    const offset = scroll(node.id, row);
    start = Math.min(Math.max(0, start - offset), Math.max(0, length - size));
  }
  const child = row ? {...rect, left: rect.left + start, width: size}
    : {...rect, top: rect.top + start, height: size};
  return dropBounds(items[index].child, destination, context, child, scroll);
}

function tabInsertion(group: HTMLElement, strip: Element, point: Point) {
  const tabs = [...strip.querySelectorAll<HTMLElement>("[data-pane-tab]")];
  if (!tabs.length) return null;
  const vertical = group.classList.contains("is-minimized--row");
  const index = tabs.findIndex(tab => {
    const r = tab.getBoundingClientRect();
    return vertical ? point.clientY < r.top + r.height / 2 : point.clientX < r.left + r.width / 2;
  });
  const anchor = (tabs[index] || tabs[tabs.length - 1]).getBoundingClientRect();
  // The visible part of a scrolled tab can end under the strip controls.
  const clip = strip.getBoundingClientRect();
  const caret = (value: number, start: number, end: number) => Math.max(start, Math.min(end - 2, value - 1));
  const line = vertical
    ? {left: anchor.left, top: caret(index < 0 ? anchor.bottom : anchor.top, clip.top, clip.bottom), width: anchor.width, height: 2}
    : {left: caret(index < 0 ? anchor.right : anchor.left, clip.left, clip.right), top: anchor.top, width: 2, height: anchor.height};
  return {before: tabs[index]?.dataset.paneTab || null, line};
}

export function dropAt(
  deck: HTMLElement, element: Element, point: Point, rawId: string, context: TrackContext,
) {
  if (!rawId || !deck.contains(element)) return null;
  const group = element.closest<HTMLElement>("[data-group-id]");
  const id = group?.dataset.groupId;
  if (!group || !id || group.closest(".workbench-side-overlay, .is-floating, [aria-hidden=true]")) return null;
  const target = findGroup(getWorkbenchState().layout, id);
  if (!target) return null;
  const strip = element.closest(".workbench-tabs__scroll");
  const insertion = strip && !isChatPane(rawId) ? tabInsertion(group, strip, point) : null;
  const canStack = !isChatPane(rawId) && !target.panes.some(isChatPane);
  const position = insertion ? "center" : dropEdge(group.getBoundingClientRect(), point, canStack);
  const plan = planWorkbenchMove(rawId, id, position, insertion?.before);
  if (!plan) return null;
  const same = plan.source?.id === id;
  if (same && (plan.position === "center" ? !insertion :
    !target.panes.some(pane => pane !== plan.paneId && paneInGrid(pane, context)))) return null;
  const projected = {...context, known: new Set(context.known).add(plan.paneId),
    hidden: {...context.hidden, [plan.paneId]: false}};
  const {left, top, width, height} = deck.getBoundingClientRect();
  const rect = dropBounds(plan.layout, plan.destination, projected, {left, top, width, height}, (key, row) => {
    const host = deck.querySelector<HTMLElement>(`[data-split-id="${CSS.escape(key)}"]`);
    return (row ? host?.scrollLeft : host?.scrollTop) || 0;
  });
  if (!rect) return null;
  return {groupId: id, position: plan.position, paneId: plan.paneId, before: insertion?.before,
    rect: same && insertion ? null : rect, line: insertion?.line};
}
