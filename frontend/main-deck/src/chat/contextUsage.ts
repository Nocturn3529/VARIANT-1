import type {SessionContextState} from "../sessionContextStore";

export function contextUsage(context: SessionContextState) {
  const ready = context.status === "ready";
  const measured = ready && !!context.contextLimitTokens;
  const projected = context.measurement === "estimated_projection";
  const source = !ready ? "Session context" : projected ? "Projected input"
    : context.lastKnown || !context.connected ? "Last known input"
    : context.measurement === "estimated" ? "Last input estimate" : "Last model input";
  const value = context.percentUsed;
  const percent = value > 0 && value < .1 ? "<0.1%" : `${Number(value.toFixed(1))}%`;
  const detail = measured ? `${percent} of the context window used` : ready ? "Window unknown" : "Awaiting measurement";
  return {ready, measured, projected, source, percent, description: `${source} · ${detail}`};
}
