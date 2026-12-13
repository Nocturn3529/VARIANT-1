import type {RefObject} from "react";
import {requestSessionContext, type SessionContextState} from "../sessionContextStore";
import {AnchoredPopover} from "../ui/AnchoredPopover";
import {Icon} from "../ui/Icon";
import {contextUsage} from "./contextUsage";
import {formatTokenCount} from "./receipt";

const CONTEXT_METER_SEGMENTS = 30;

function formatContextTokens(value: number | null): string {
  if (value === null) return "-";
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(1)}m`;
  if (value >= 1000) return `${(value / 1000).toFixed(value >= 10_000 ? 0 : 1)}k`;
  return String(Math.round(value));
}

export function ComposerContextPanel({context, sessionId, buttonRef, onClose, dominantCategory}: {
  context: SessionContextState;
  sessionId: string | null;
  buttonRef: RefObject<HTMLButtonElement | null>;
  onClose: () => void;
  dominantCategory: string;
}) {
  const {ready, measured, projected, source, percent} = contextUsage(context);
  const filledSegments = measured && context.percentUsed > 0
    ? Math.max(1, Math.ceil(context.percentUsed * CONTEXT_METER_SEGMENTS / 100))
    : 0;
  const categorizedTokens = context.categories.reduce(
    (total, category) => total + category.tokens,
    0,
  );
  const segments = Array.from({length: CONTEXT_METER_SEGMENTS}, (_, index) => {
    if (index >= filledSegments) return "";
    if (categorizedTokens <= 0) return dominantCategory;
    const sampledToken = (index + .5) / filledSegments * categorizedTokens;
    let accumulatedTokens = 0;
    for (const category of context.categories) {
      accumulatedTokens += category.tokens;
      if (sampledToken <= accumulatedTokens) return category.id;
    }
    return dominantCategory;
  });

  return <AnchoredPopover anchor={buttonRef} className="context-meter-menu" id="context-meter-menu" label="Session context details" onClose={onClose} width={380}>
      <header className="context-meter-menu__header deck-section__header">
        <span>
          <small>{source}</small>
          <strong>{measured ? `${percent} used` : ready ? "Window unknown" : "Awaiting measurement"}</strong>
        </span>
        <b title={ready ? `${context.usedTokens.toLocaleString()} input tokens` : undefined}>
          {ready ? formatContextTokens(context.usedTokens) : "—"} / {formatContextTokens(context.contextLimitTokens)}
        </b>
      </header>
      <div className="context-meter-total" aria-hidden="true">
        {segments.map((category, index) => <i
          className={category ? "is-active" : undefined}
          data-context-category={category || undefined}
          key={index}
        />)}
      </div>
      <div className="context-meter-summary">
        <span>{measured ? `${formatContextTokens(context.availableTokens)} free before reply reserve`
          : ready ? "Capacity unknown" : "Waiting for the first model request"}</span>
        {context.cachedInputTokensReported && context.cachedInputTokens > 0
          ? <span>{formatTokenCount(context.cachedInputTokens)} cached</span> : null}
      </div>
      <div className="context-meter-budget" aria-label="Context budget">
        <div><span>Context window</span><b>{context.contextLimitTokens ? formatContextTokens(context.contextLimitTokens) : "Unknown"}</b></div>
        <div><span>Reply reserve</span><b>{ready ? formatContextTokens(context.outputReserveTokens) : "—"}</b></div>
        <div><span>Input headroom after reply reserve</span><b>{measured && context.availableTokens !== null ? formatContextTokens(Math.max(0, context.availableTokens - context.outputReserveTokens)) : "Unknown"}</b></div>
        {ready && <small>{projected ? "Estimated from this chat until the selected model reports usage."
          : "This measures one model request. New turns can omit earlier tool output while keeping your messages."}</small>}
        {!context.contextLimitTokens ? <small>Projection uses a conservative budget until this route has context metadata or an explicit override.</small> : null}
      </div>
      <div className="context-meter-breakdown" aria-label="Context breakdown">
        {context.categories.map(category => <div
          className="context-meter-row"
          data-context-category={category.id}
          key={category.id}
        >
          <span>{category.label}</span>
          <i aria-hidden="true"><b style={{
            width: `${context.percentUsed > 0
              ? Math.min(100, category.percent * 100 / context.percentUsed)
              : 0}%`,
          }} /></i>
          <em>{formatContextTokens(category.tokens)}</em>
          <strong>{category.percent.toFixed(1)}%</strong>
        </div>)}
      </div>
      <footer className="context-meter-menu__footer">
        <span>{!context.connected ? "Offline" : !ready ? "Session context" : projected ? "Projected usage"
          : context.capturedAt ? `Measured at ${new Date(context.capturedAt * 1000).toLocaleTimeString()}` : "Latest model request"}</span>
        <button type="button" disabled={!context.connected} onClick={()=>requestSessionContext(sessionId)}><Icon name="refresh"/>Refresh</button>
      </footer>
    </AnchoredPopover>;
}
