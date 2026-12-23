import {useEffect, useState} from "react";
import {OAuthDialog, providerMethods, providerOAuthStatus} from "../ProviderCenter";
import {ProviderKeyRow} from "../ProviderCredentialPool";
import {requestModelOptions, useSessionContextState, type ComposerModelOption} from "../sessionContextStore";
import {useModelSetup} from "../state/modelSetup";
import {beginOAuthFlow, usePlatformState} from "../store";
import {useProviderCheck} from "../useProviderCheck";
import type {ProviderInfo} from "../types";
import {Icon} from "../ui/Icon";
import {ConfirmModel} from "./ConfirmModel";
import {Back, Choice, SetupIcon, Step, type PathProps} from "./Step";

function authLabel(provider: ProviderInfo) {
  const methods = providerMethods(provider);
  if (methods.includes("oauth")) return methods.includes("api_key") ? "Sign in or API key" : "Sign in";
  if (methods.includes("api_key")) return "API key";
  return "Desktop app";
}

export function CloudSetup({back, later, finish}: PathProps) {
  const {open} = useModelSetup();
  const {connected, config, oauthFlow} = usePlatformState();
  const context = useSessionContextState();
  const [providerId, chooseProvider] = useState("");
  const [query, setQuery] = useState("");
  const [checking, setChecking] = useState<number | null>(null);
  const [error, setError] = useState("");
  const [showModels, setShowModels] = useState(false);
  const [modelId, setModelId] = useState("");
  const [confirm, setConfirm] = useState<ComposerModelOption | null>(null);
  const providers = (config.providers || []).filter(row =>
    !row.custom && row.name !== "gemini-oauth" && providerMethods(row).some(method => ["oauth", "api_key", "external"].includes(method)));
  const provider = providers.find(item => item.name === providerId);
  const status = provider?.connection;
  const {check, dialog} = useProviderCheck(setError, () => {
    setError("");
    setChecking(status?.checked_at || 0);
  });
  const verified = status && ["ready", "service_ready"].includes(status.state) && Date.now()/1000 - status.checked_at < 300;
  const group = context.modelProviders.find(row => row.mode === "cloud" && row.id === providerId);
  const models = group?.models || [];
  const model = models.find(row => row.id === modelId) || models.find(row => row.selectable);

  function loadModels() {
    setShowModels(true);
    setQuery("");
    setModelId("");
    setError("");
    requestModelOptions(context.sessionId, {refresh: true});
  }

  useEffect(() => {
    if (!connected && !confirm && showModels && context.modelOptionsStatus === "loading") {
      setShowModels(false);
      setError("Connection interrupted. Check again when the app reconnects.");
    }
  }, [connected, confirm, showModels, context.modelOptionsStatus]);

  useEffect(() => {
    if (checking === null) return;
    if (!connected) {
      setError("Connection interrupted. Check again when the app reconnects.");
      setChecking(null);
    } else if (status?.checked_at && status.checked_at !== checking) {
      setChecking(null);
      if (verified) loadModels();
      else setError(status.detail || "Could not confirm access to this provider.");
    }
  }, [checking, connected, status, verified]);

  useEffect(() => {
    if (checking === null) return;
    const timer = window.setTimeout(() => {
      setError("The connection check timed out. Try again.");
      setChecking(null);
    }, 45000);
    return () => window.clearTimeout(timer);
  }, [checking]);

  if (!provider) {
    const shown = providers.filter(item => (item.display_name + " " + item.name).toLowerCase().includes(query.trim().toLowerCase()))
      .sort((a, b) => Number(providerMethods(b).includes("oauth")) - Number(providerMethods(a).includes("oauth"))
        || a.display_name.localeCompare(b.display_name));
    return <Step page="providers" category={<><SetupIcon name="cloud"/>Cloud provider</>} title="Choose a provider"
      description="Your provider will process the messages you send.">
      <input type="search" aria-label="Find a provider" placeholder="Find a provider" value={query} onChange={event => setQuery(event.target.value)}/>
      <div className="setup-catalog setup-accounts">
        {shown.map(row => <button type="button" className="setup-row" key={row.name} onClick={() => {
          chooseProvider(row.name); setQuery(""); setError("");
        }}>
          <SetupIcon name={providerMethods(row).includes("oauth") ? "account" : "key"}/>
          <strong>{row.display_name}</strong><small>{authLabel(row)}</small><Icon name="chevron"/>
        </button>)}
        {!shown.length && <p role="status">{providers.length ? "No matching provider." : "No providers available."}</p>}
      </div>
      <footer><Back onClick={back}/><button className="setup-plain" type="button" onClick={later}>Set up later</button></footer>
    </Step>;
  }

  const methods = providerMethods(provider);
  const account = providerOAuthStatus(provider, config);
  const credentials = config.credentials_by_provider?.[providerId] || [];
  const saved = account?.connected || provider.api_key_configured || credentials.some(item => item.enabled);
  const external = methods.includes("external") && !methods.includes("oauth");
  const category = <><SetupIcon name="cloud"/>{provider.display_name}</>;

  if (confirm) return <ConfirmModel choice={{mode: "cloud", provider: providerId, providerName: provider.display_name,
    model: confirm.id, label: confirm.label}} back={() => setConfirm(null)} finish={finish}/>;

  if (showModels) {
    const loading = context.modelOptionsStatus === "loading";
    const ready = context.modelOptionsStatus === "ready" && connected;
    const shown = models.filter(row => (row.label + " " + row.id).toLowerCase().includes(query.trim().toLowerCase()));
    return <Step page="models" title="Choose a cloud model" category={category} description={status?.detail}>
      {loading ? <p role="status">Loading available models…</p> : ready && group ? <>
        {group.warning && <p role="status">{group.warning}</p>}
        {models.length > 6 && <input type="search" aria-label="Find a model" placeholder="Find a model" value={query} onChange={event => setQuery(event.target.value)}/>}
        <div className="setup-catalog">
          {shown.map(row => <Choice key={row.id} title={row.label} checked={model?.id === row.id}
            description={row.detail || (row.id === provider.default_model ? "Provider default" : row.id !== row.label ? row.id : "")}
            disabled={!row.selectable} onChange={() => setModelId(row.id)}/>)}
          {!shown.length && <p role="status">No matching models.</p>}
        </div>
      </> : <p role="alert">{context.modelOptionsError || "No models were returned for this provider."}</p>}
      <footer><Back onClick={() => { setShowModels(false); setQuery(""); }}/>
        {!loading && (!ready || !group) ? <button type="button" disabled={!connected} className="setup-primary" onClick={loadModels}>Retry</button>
          : <button type="button" className="setup-primary" disabled={!ready || !model?.selectable || !shown.includes(model)}
            onClick={() => model && setConfirm(model)}>Continue<Icon name="forward"/></button>}
      </footer>
    </Step>;
  }

  return <Step page="account" title={"Connect " + provider.display_name} category={category}
    description={external ? "Start the service in its desktop app, then check the connection."
      : saved ? "Credentials saved. Check the connection to see available models."
      : methods.includes("oauth") ? "Sign in through your browser." : "Add an API key from your provider."}>
    {methods.includes("oauth") && <button type="button" className="setup-row" disabled={!connected}
      onClick={() => beginOAuthFlow(providerId)}><SetupIcon name="account"/>
      <span><strong>{account?.connected ? "Sign in again" : "Sign in with " + provider.display_name}</strong></span><Icon name="popout"/>
    </button>}
    {dialog}
    {open && oauthFlow.provider === providerId && oauthFlow.phase !== "idle" && <OAuthDialog providers={[provider]}/>}
    {methods.includes("api_key") && <>
      {open && <ProviderKeyRow key={providerId} provider={provider} credentials={credentials} expanded={false} compact onToggle={() => {}}/>}
      {provider.signup_url && <a href={provider.signup_url} target="_blank" rel="noreferrer">Get an API key ↗</a>}
    </>}
    {error && <p role="alert">{error}</p>}
    {!connected && <p role="status">Reconnect to continue.</p>}
    <footer>
      <Back onClick={() => { chooseProvider(""); setChecking(null); setError(""); }}/>
      <button type="button" className="setup-primary" disabled={!connected || checking !== null || (!saved && !external)}
        onClick={() => {
          if (verified) { loadModels(); return; }
          check(provider);
        }}>{checking !== null ? "Checking…" : verified ? "Choose model" : "Check connection"}<Icon name="forward"/></button>
    </footer>
  </Step>;
}
