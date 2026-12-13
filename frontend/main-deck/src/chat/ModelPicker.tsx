import {lazy, useEffect, type RefObject} from "react";
import {currentCatalogModel, requestModelOptions, useSessionContextState} from "../sessionContextStore";
import {AnchoredPopover} from "../ui/AnchoredPopover";
import {Icon} from "../ui/Icon";
import {LazySurface} from "../ui/LazySurface";
import {shortModelName} from "./receipt";
import {openModelSetup, useModelSetup} from "../state/modelSetup";
import {reasoningEffortLabel, type ModelRoute} from "./modelCatalog";
import {useNewChatModel} from "./useNewChatModel";

const ModelMenu = lazy(() => import("../deferred/destinations").then(module => ({default: module.ModelPickerMenu})));

export {reasoningEffortLabel};
export type Reasoning = {reasoningEffort?: string; reasoningEnabled?: boolean};
export type ComposerModelSelection = ModelRoute & {label: string} & Reasoning;

export type PickerProps = {
  sessionId: string | null;
  open: boolean;
  disabled: boolean;
  pendingLabel?: string;
  buttonRef: RefObject<HTMLButtonElement | null>;
  onToggle: () => void;
  onClose: () => void;
  onChoose: (selection: ComposerModelSelection) => void;
  onChooseReasoning: (effort: string) => void;
};

export function ModelPickerControl(props: PickerProps) {
  const {sessionId, open, disabled, pendingLabel, buttonRef, onToggle, onClose} = props;
  const context = useSessionContextState();
  const {canResume, open: setupOpen} = useModelSetup();
  const newChat = useNewChatModel(context.connected);
  const ownsContext = context.sessionId === sessionId;
  const selected = ownsContext ? currentCatalogModel(context) : undefined;
  const model = ownsContext && shortModelName(context.model) || "Choose model";
  const selectedEffort = selected ? (selected.reasoningEfforts.includes(context.reasoningEffort)
    ? context.reasoningEffort : selected.defaultReasoningEffort) : context.reasoningEffort;
  const effectiveToggle = context.reasoningEnabled ?? selected?.reasoningDefaultEnabled;
  const effort = !ownsContext ? "" : selected?.selectable === false ? "Unavailable"
    : selected?.reasoningToggle && effectiveToggle !== undefined ? (effectiveToggle ? "Reasoning on" : "Reasoning off")
    : reasoningEffortLabel(selectedEffort || "");
  const label = pendingLabel || (canResume ? "Continue setup" : effort ? `${model} · ${effort}` : model);

  useEffect(() => {
    if (open && sessionId) requestModelOptions(sessionId);
  }, [open, sessionId]);
  useEffect(() => {
    // Dismissing the default editor must not turn the next ordinary model
    // click into a global preference change.
    if (!open && newChat.editing && !newChat.pending) newChat.edit(false);
  }, [open, newChat.editing, newChat.pending]);

  return <div className="composer__model-control">
    <button type="button" className="model-button" id="model-button" ref={buttonRef}
      aria-haspopup="dialog" aria-expanded={canResume ? setupOpen : open} aria-controls={canResume ? undefined : "model-menu"}
      aria-label={canResume ? "Continue model setup" : "Choose model"} aria-busy={!!pendingLabel}
      title={pendingLabel || (canResume ? "Continue model setup" : ownsContext && context.model ? `${context.provider} · ${context.model}` : "Choose model")}
      disabled={disabled} onClick={canResume ? openModelSetup : onToggle}>
      {pendingLabel ? <i className="composer-spinner" aria-hidden="true"/> : <svg className="model-spark" aria-hidden="true" viewBox="0 0 16 16" fill="currentColor">
        <path d="M8 1 14.5 4.5 8 8 1.5 4.5Z"/><path opacity=".65" d="M1.5 7 8 10.5 14.5 7v2L8 12.5 1.5 9Z"/>
        <path opacity=".36" d="M1.5 11 8 14.5 14.5 11v1.5L8 16l-6.5-3.5Z"/>
      </svg>}
      <span className="model-button__label">{label}</span><Icon name="down"/>
    </button>
    {open && <AnchoredPopover anchor={buttonRef} className="model-picker" id="model-menu"
      label={newChat.editing ? "Choose a default for new chats" : "Choose model"}
      onClose={onClose} focusSelector="input" width={570}>
      <LazySurface label="Model picker" onDismiss={onClose} fallback={<p className="model-picker__empty" role="status">Loading models…</p>}>
        <ModelMenu key={sessionId} {...props} newChat={newChat} selected={selected}
          selectedEffort={selectedEffort} effectiveToggle={effectiveToggle}/>
      </LazySurface>
    </AnchoredPopover>}
  </div>;
}
