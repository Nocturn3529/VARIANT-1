import {useEffect, useRef, useState} from "react";
import {changeSessionSettings, useSessionContextState} from "../sessionContextStore";
import {getSessionState, useSessionState} from "../state/sessionStore";
import {asRecord, createRequestIdFactory} from "../state/storePrimitives";
import {onDefaultModelResult, send, usePlatformState} from "../store";
import {Icon} from "../ui/Icon";
import {Back, deviceName, Step, type PathProps} from "./Step";

type Route = {mode: "local" | "cloud"; provider: string; model: string; label: string; providerName?: string};
const requestId = createRequestIdFactory("setup-model");

export function ConfirmModel({choice, back, finish}: Pick<PathProps, "back" | "finish"> & {choice: Route}) {
  const {connected, config} = usePlatformState();
  const session = useSessionState();
  const context = useSessionContextState();
  const [target] = useState(session.displayedSessionId);
  const [pending, setPending] = useState<"default" | "verify" | "session" | null>(null);
  const [error, setError] = useState("");
  const [defaultSaved, setDefaultSaved] = useState(false);
  const request = useRef("");
  const local = choice.mode === "local";
  const available = connected && !!target && target === session.displayedSessionId
    && context.sessionId === target && !session.pendingAction && !session.workingSessionIds.includes(target);

  function fail(reason: string) {
    request.current = "";
    setPending(null);
    setError(reason);
  }

  function applyToChat() {
    const current = getSessionState();
    if (!target || current.displayedSessionId !== target || current.pendingAction || current.workingSessionIds.includes(target)
      || !changeSessionSettings(target, {type: "mode:set", scope: "session", id: target, mode: choice.mode,
        provider: choice.provider, model: choice.model}, choice.label)) {
      fail("Could not update this chat. Return to your draft and try again.");
      return;
    }
    setPending("session");
  }

  function save() {
    if (!available || pending || request.current) return;
    setError("");
    // Loading a local GGUF through the picker also persists its path.
    if (defaultSaved || (local && config.mode === "local")) { applyToChat(); return; }
    request.current = requestId("default");
    setPending("default");
    if (!send({type: "mode:set", scope: "default", mode: choice.mode, provider: choice.provider,
      ...(!local && {model: choice.model}), request_id: request.current})) fail("Could not send the model choice.");
  }

  useEffect(() => onDefaultModelResult(message => {
    if (message.type === "config" && pending === "verify") {
      const saved = message.mode === choice.mode && (local ||
        (message.provider === choice.provider && message.cloud_model === choice.model));
      setDefaultSaved(saved);
      fail(saved ? "Default saved. Confirm again to apply this model to your draft."
        : "Could not confirm the saved default. Try again.");
      return;
    }
    if (!request.current || message.request_id !== request.current) return;
    request.current = "";
    const route = asRecord(message.route);
    if (message.status !== "applied" || route.mode !== choice.mode ||
      (!local && (route.provider !== choice.provider || route.model !== choice.model))) {
      fail(String(message.error || "The default model was not confirmed."));
      return;
    }
    setDefaultSaved(true);
    applyToChat();
  }), [choice, target, pending, local]);

  useEffect(() => {
    if (!pending) return;
    if (!connected) {
      if (pending === "default") setPending("verify");
      return;
    }
    if (pending === "verify") return;
    if (pending === "session" && !context.settingsPending) {
      if (context.settingsError) { fail(context.settingsError); return; }
      if (context.sessionId !== target) { fail("The active chat changed. Check the original chat for the result."); return; }
      if (context.modelConfigured !== null && context.route === choice.mode && context.model === choice.model
        && (local || context.provider === choice.provider)) {
        if (context.modelConfigured) finish();
        else fail("The selected model is unavailable. Check its connection or choose another model.");
      }
    }
  }, [connected, pending, context, choice, local, finish, target]);

  useEffect(() => {
    if (!pending || !connected) return;
    if (pending === "verify") send({type: "config:get"});
    const timeout = window.setTimeout(() => {
      if (pending === "default") setPending("verify");
      else fail("No confirmation received. Check the saved model before retrying.");
    }, pending === "session" ? 180000 : 20000);
    return () => window.clearTimeout(timeout);
  }, [pending, connected]);

  return <Step page="confirm" category={<span className="setup-success"><Icon name="check"/></span>}
    title={local ? "Model installed" : "Confirm model"}
    description={<>Use <strong>{choice.label}</strong> {local ? "on " + deviceName() : "through " + choice.providerName} for this chat and new chats?</>}>
    {defaultSaved && !local && error && <p>New chats will use this model.</p>}
    {pending && !connected && <p role="status">Waiting to reconnect…</p>}
    {error && <p role="alert">{error}</p>}
    {!available && !pending && <p role="status">Return to the original chat and wait for it to be online and idle.</p>}
    <footer>
      <Back onClick={back} disabled={!!pending}/>
      <button className="setup-primary" type="button" onClick={save} disabled={!available || !!pending || !!context.settingsPending}>
        {pending === "verify" ? "Checking…" : pending === "default" ? "Saving…" : pending ? "Applying…" : "Use this model"}
      </button>
    </footer>
  </Step>;
}
