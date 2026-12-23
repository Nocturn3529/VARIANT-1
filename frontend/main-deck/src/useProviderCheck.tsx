import {useEffect, useState} from "react";
import {detachedChatId} from "./runtime/viewIdentity";
import {checkProviderConnection, getPlatformState, usePlatformState} from "./store";
import type {PlatformState, ProviderInfo} from "./types";
import {ConfirmDialog} from "./ui/ConfirmDialog";

const address = "http://127.0.0.1:1234/v1";
const reviewTime = 120_000;
type Review = {provider: ProviderInfo; revision: number; expires: number};

function lmStudioKey(state: PlatformState, provider: ProviderInfo) {
  const {config} = state;
  const rows = config.providers?.filter(row => row.name === "lmstudio");
  if (!state.connected || !state.configLoaded || detachedChatId() ||
      rows?.length !== 1 || rows[0] !== provider || provider.custom !== false ||
      typeof provider.origin !== "object" || provider.origin?.kind !== "builtin" ||
      provider.api_style !== "openai" || provider.auth_style !== "optional" ||
      !Array.isArray(provider.auth_methods) || provider.auth_methods.length !== 1 ||
      provider.auth_methods[0] !== "external" || provider.base_url !== address ||
      provider.base_url_editable !== false || provider.models_url) return;
  const keys = config.credentials_by_provider?.lmstudio;
  if (!Array.isArray(keys) || keys.length !== provider.credential_count) return;
  if (!keys.length && provider.api_key_configured === false) return "anonymous";
  const revision = config.credential_revision_by_provider?.lmstudio;
  if (keys.length === 1 && keys[0]?.enabled === true && provider.api_key_configured === true &&
      (!keys[0].base_url || keys[0].base_url === address) &&
      typeof revision === "number" && Number.isSafeInteger(revision) && revision >= 0) return revision;
}

export function useProviderCheck(onError: (message: string) => void, onSent?: () => void) {
  const state = usePlatformState();
  const [review, setReview] = useState<Review | null>(null);
  const current = review && lmStudioKey(state, review.provider) === review.revision;
  useEffect(() => {
    if (!review) return;
    if (!current) { setReview(null); return; }
    const timer = window.setTimeout(() => setReview(null), review.expires - Date.now());
    return () => window.clearTimeout(timer);
  }, [review, current]);

  function submit(provider: string, key?: number | "anonymous") {
    if (checkProviderConnection(provider, key)) onSent?.();
    else onError("A check is already running or the app is offline.");
  }

  function check(provider: ProviderInfo) {
    if (provider.name !== "lmstudio") return submit(provider.name);
    const key = lmStudioKey(getPlatformState(), provider);
    if (key === undefined) return onError("Verify the LM Studio address and saved key in Settings, then check again.");
    if (key === "anonymous") return submit(provider.name, key);
    setReview({provider, revision: key, expires: Date.now() + reviewTime});
  }

  const dialog = review && current && <ConfirmDialog danger
    title="Use the saved LM Studio key?"
    message={`Confirm that you control LM Studio at ${address}. VARIANT-1 cannot verify which app is listening there.`}
    detail="VARIANT-1 will send the saved key to this address to list models. Chats using those models send their requests and the key on this connection. If it closes, check again to reconnect."
    confirmLabel="Use saved key"
    onCancel={() => setReview(null)}
    onConfirm={() => {
      setReview(null);
      if (Date.now() >= review.expires || lmStudioKey(getPlatformState(), review.provider) !== review.revision) {
        onError("The LM Studio review expired or changed. Check again.");
        return;
      }
      submit("lmstudio", review.revision);
    }}/>;
  return {check, dialog};
}
