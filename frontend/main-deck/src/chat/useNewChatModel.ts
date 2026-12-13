import {useEffect, useRef, useState} from "react";
import {acceptNewChatModel, getSessionContextState, requestModelOptions} from "../sessionContextStore";
import {createRequestIdFactory} from "../state/storePrimitives";
import {onDefaultModelResult, send} from "../store";
import {readModelRoute, type ModelRoute} from "./modelCatalog";

const requestId = createRequestIdFactory("picker-default");

export function useNewChatModel(connected: boolean) {
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState("");
  const [pending, setPending] = useState<"save" | "verify" | null>(null);
  const request = useRef<{id: string; choice: ModelRoute} | null>(null);

  function finish(message: string) {
    request.current = null;
    setError(message);
    setPending(null);
    if (!message) setEditing(false);
  }

  function choose(choice: ModelRoute) {
    if (!connected || request.current) return;
    const id = requestId("model");
    request.current = {id, choice};
    setPending("save");
    setError("");
    if (!send({type: "mode:set", scope: "default", mode: choice.mode, provider: choice.provider,
      ...(choice.mode === "cloud" && {model: choice.model}), request_id: id})) {
      finish("Could not save the default. Reconnect and try again.");
    }
  }

  useEffect(() => onDefaultModelResult(message => {
    if (!request.current) return;
    const {id, choice} = request.current;
    const verify = message.type === "config" && pending === "verify";
    if (!verify && (message.type !== "mode:ack" || message.request_id !== id)) return;
    const route = readModelRoute(verify ? {...message, model: message.mode === "cloud" ? message.cloud_model : ""} : message.route);
    if ((!verify && message.status !== "applied") || route?.mode !== choice.mode ||
        (choice.mode === "cloud" && (route.provider !== choice.provider || route.model !== choice.model))) {
      finish(String(message.error || "Could not confirm the default. Try again."));
      return;
    }
    acceptNewChatModel({...route, automatic: false});
    if (route.mode === "local" && route.model !== choice.model) {
      requestModelOptions(getSessionContextState().sessionId);
    }
    finish("");
  }), [pending]);

  useEffect(() => {
    if (!pending) return;
    if (!connected) { setPending("verify"); return; }
    if (pending === "verify") send({type: "config:get"});
    const timer = window.setTimeout(() => {
      if (pending === "save") setPending("verify");
      else finish("Could not confirm the default. Reopen the picker to check.");
    }, pending === "save" ? 15000 : 7000);
    return () => window.clearTimeout(timer);
  }, [connected, pending]);

  return {editing, pending, error, choose, edit(value: boolean) {
    if (!request.current) { setEditing(value); setError(""); }
  }};
}
