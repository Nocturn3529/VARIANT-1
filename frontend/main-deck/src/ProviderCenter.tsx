import {useEffect, useMemo, useRef, useState, type CSSProperties} from "react";
import {notifyToast} from "./state/toastStore";
import {selectSettingsCategory} from "./state/appStore";
import {
  beginOAuthFlow,
  checkProviderConnection,
  clearCustomEndpointFeedback,
  cancelOAuthFlow,
  send,
  usePlatformState,
} from "./store";
import type {
  CustomEndpoint,
  InferencePlatform,
  InstallJob,
  LocalRuntimeStatus,
  ProviderInfo,
} from "./types";
import {ProviderKeyRow} from "./ProviderCredentialPool";
import {Button} from "./ui/Button";
import {PopupMenu} from "./ui/PopupMenu";
import {CopyButton} from "./ui/CopyButton";
import {Icon} from "./ui/Icon";
import {Overlay} from "./ui/Overlay";
import {BrailleSpinner} from "./motion/BrailleSpinner";
import {activeEngineJob} from "./localEngine";
import {useSaveRecovery} from "./state/useSaveRecovery";


function Status({ok}: {ok: boolean}) {
  return <i className={ok ? "provider-status provider-status--ready" : "provider-status"} aria-hidden="true"/>;
}


const accountHelp:Record<string,string>={
  "openai-codex":"Sign in with a ChatGPT subscription.",
  xai:"Use Grok through your xAI account.",
  hermes:"Connect the Nous Portal account used by Hermes Agent.",
  ollama:"Use cloud models through Ollama Desktop.",
  lmstudio:"Use the LM Studio server on this device.",
  "google-antigravity":"Connect a Google AI subscription.",
};

export function providerMethods(provider: ProviderInfo): string[] {
  if (Array.isArray(provider.auth_methods)) {
    return provider.auth_methods;
  }
  if (provider.name === "openai-codex") return ["oauth"];
  if (provider.name === "xai") return ["oauth", "api_key"];
  if (provider.custom || provider.name.startsWith("custom-")) return ["custom"];
  if (provider.auth_style === "optional") return ["external"];
  return ["api_key"];
}

export function providerOAuthStatus(provider: ProviderInfo, config: ReturnType<typeof usePlatformState>["config"]) {
  if (config.oauth_by_provider?.[provider.name]) return config.oauth_by_provider[provider.name];
  if (provider.name === "xai") return config.oauth?.xai_detail;
  if (provider.name === "openai-codex") return config.oauth?.openai_codex_detail;
  return undefined;
}


const browserSignInNames = new Map([
  ["openai-codex", "ChatGPT or Codex Subscription"],
  ["opencode-go", "OpenCode Console"],
]);

const retiredGoogleAccounts = new Map([
  ["gemini-oauth", "Gemini project"],
]);

export function OAuthDialog({providers}: {providers: ProviderInfo[]}) {
  const {oauthFlow} = usePlatformState();
  const [copied, setCopied] = useState(false);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const provider = providers.find(item => item.name === oauthFlow.provider);
  const title = browserSignInNames.get(oauthFlow.provider) || provider?.display_name || oauthFlow.provider || "provider";

  function close() { cancelOAuthFlow(); }

  useEffect(() => setCopied(false), [oauthFlow.userCode]);
  useEffect(() => {
    if (oauthFlow.phase === "idle") return;
    closeButtonRef.current?.focus({preventScroll: true});
  }, [oauthFlow.phase]);
  if (oauthFlow.phase === "idle") return null;

  async function copyCode() {
    if (!oauthFlow.userCode) return;
    try {
      await navigator.clipboard.writeText(oauthFlow.userCode);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1400);
    } catch {
      setCopied(false);
    }
  }

  return <Overlay className="provider-oauth-overlay" labelledBy="provider-oauth-title" onClose={close} closeOnSurfaceClick>
    <section className="provider-oauth-dialog">
      <button ref={closeButtonRef} className="provider-oauth-dialog__close" type="button" aria-label="Close" onClick={close}>×</button>
      <h3 id="provider-oauth-title">Sign in with {title}</h3>
      {oauthFlow.phase === "starting" ? <div className="provider-oauth-dialog__status" role="status">
        <i className="provider-spinner"/> Starting sign-in…
      </div> : null}
      {oauthFlow.phase === "pending" ? <>
        <p>{oauthFlow.userCode ? `Enter this code on the ${title} verification page.` : `Finish signing in with ${title} in your browser.`}
          {oauthFlow.provider === "opencode-go" && " Choose the workspace with your Go subscription."}</p>
        {oauthFlow.userCode ? <button className={copied ? "provider-device-code provider-device-code--copied" : "provider-device-code"} type="button" aria-label="Copy device code" onClick={() => void copyCode()}>
          {[...oauthFlow.userCode].map((character, index) => character === "-" || character === " "
            ? <span className="provider-device-code__separator" key={index}>–</span>
            : <span className="provider-device-code__cell" key={index}>{character}</span>)}
        </button> : null}
        <footer className="provider-oauth-dialog__footer">
          {oauthFlow.verificationUrl ? <a href={oauthFlow.verificationUrl} target="_blank" rel="noreferrer">Open verification page ↗</a> : <span/>}
          <span className="provider-oauth-dialog__waiting"><i className="provider-spinner"/> Waiting for you to authorize…</span>
          <Button tone="quiet" onClick={close}>Cancel</Button>
        </footer>
      </> : null}
      {oauthFlow.phase === "complete" ? <div className="provider-oauth-dialog__result" role="status">
        <Status ok/> <span>{title} is connected.</span><Button tone="primary" onClick={close}>Done</Button>
      </div> : null}
      {oauthFlow.phase === "error" || oauthFlow.phase === "interrupted" ? <div className="provider-oauth-dialog__error" role="alert">
        <p>{oauthFlow.error || "Sign-in failed."}</p>
        <Button tone="quiet" onClick={close}>{oauthFlow.phase === "interrupted" ? "Cancel sign-in" : "Close"}</Button>
      </div> : null}
      {oauthFlow.userCode ? <small className="provider-oauth-dialog__hint">Click the code to copy it.</small> : null}
    </section>
  </Overlay>;
}


function ProviderAccountRow({
  provider,
  connected,
  external,
  onSelect,
  onRemove,
  onCheck,
  stateLabel,
}: {
  provider: ProviderInfo;
  connected: boolean;
  external: boolean;
  onSelect: () => void;
  onRemove?: () => void;
  onCheck: () => void;
  stateLabel: string;
}) {
  const consoleLogin = provider.name === "opencode-go";
  const [menu,setMenu]=useState<{x:number;y:number}|null>(null);
  const removeLabel=consoleLogin ? "Sign out of OpenCode Console" : provider.name==="hermes"
    ? "Sign out of Hermes Agent" : `Sign out of ${provider.display_name}`;
  const selectLabel = consoleLogin ? "Sign in with OpenCode Console for OpenCode Go"
    : `${providerMethods(provider).includes("oauth") ? "Connect or reconnect" : "Manage"} ${provider.display_name}`;
  const problem=["refresh_needed","unavailable"].includes(provider.connection?.state || "") && provider.connection?.detail;
  const description = problem || accountHelp[provider.name] || provider.description || (consoleLogin ? "Sign in with OpenCode Console."
    : external ? "Managed by its desktop service." : "Connect your account in the browser.");
  return <article className="provider-account-row">
    <button className="provider-account-row__main" type="button" onClick={onSelect}
      aria-label={selectLabel} title={problem || provider.description || description}>
      <span className="provider-account-row__copy">
        <span className="provider-account-row__title"><strong>{provider.display_name}</strong><em className="deck-status" data-tone={connected ? "positive" : "neutral"}>{stateLabel}</em></span>
        <small>{description}</small>
      </span>
      <span className="provider-account-row__trail" aria-hidden="true">{external ? "↗" : "›"}</span>
    </button>
    <Button className="provider-account-row__check" onClick={onCheck}
      aria-label={`Check ${provider.display_name} connection`} title={provider.connection?.detail}>Check</Button>
    {onRemove && <>
      <Button className="provider-account-row__actions" aria-label={`Account actions for ${provider.display_name}`}
        aria-haspopup="menu" aria-expanded={!!menu} onClick={event=>{
          const rect=event.currentTarget.getBoundingClientRect();
          setMenu({x:rect.right-176,y:rect.bottom+4});
        }}>…</Button>
      {menu && <PopupMenu className="workbench-menu" {...menu} onClose={()=>setMenu(null)}>
        <button role="menuitem" type="button" onClick={()=>{setMenu(null);onRemove();}}>{removeLabel}</button>
      </PopupMenu>}
    </>}
  </article>;
}


export function ProviderAccounts() {
  const {config} = usePlatformState();
  const savedGoogleAccounts = [...retiredGoogleAccounts].filter(([id]) => config.oauth_by_provider?.[id]?.stored);
  const [showAll, setShowAll] = useState(false);
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now() / 1000), 30000);
    return () => window.clearInterval(timer);
  }, []);
  const providers = config.providers || [];
  const priority: Record<string, number> = {"openai-codex": 0, xai: 1, nous: 2, hermes: 3, ollama: 4, lmstudio: 5};
  const accountProviders = providers.filter(provider => !retiredGoogleAccounts.has(provider.name) && (
    providerMethods(provider).includes("oauth") || providerMethods(provider).includes("external")
  )).sort((left, right) => (priority[left.name] ?? 50) - (priority[right.name] ?? 50) || left.display_name.localeCompare(right.display_name));
  function hasSavedAccount(provider: ProviderInfo) {
    const account = providerOAuthStatus(provider, config);
    return !!(account?.stored || account?.connected);
  }

  function needsBrowserSignIn(provider: ProviderInfo) {
    const methods = providerMethods(provider);
    return methods.includes("oauth") && methods.includes("api_key") && !hasSavedAccount(provider);
  }

  const connected = accountProviders.filter(provider => !needsBrowserSignIn(provider)
    && provider.connection?.state === "ready" && now - provider.connection.checked_at < 300);
  const others = accountProviders.filter(provider => !connected.includes(provider));
  const showOthers = others.length > 0 && (showAll || !connected.length);
  const collapsible = connected.length > 0 && others.length > 0;

  function select(provider: ProviderInfo) {
    if (providerMethods(provider).includes("oauth")) {
      beginOAuthFlow(provider.name);
      return;
    }
    const external = providerMethods(provider).includes("external");
    if (external) {
      notifyToast(`${provider.display_name} is managed in its desktop app. Sign in there, then use Check to refresh its status here.`);
      return;
    }
    beginOAuthFlow(provider.name);
  }

  function remove(provider: ProviderInfo) {
    const confirmation = provider.name === "hermes"
      ? "Sign out of Nous Portal in the installed Hermes account? This also signs Hermes out. You can reconnect here afterward."
      : `Sign out of ${provider.name === "opencode-go" ? "OpenCode Console" : provider.display_name} in VARIANT-1?`;
    if (!window.confirm(confirmation)) return;
    if (!send({type: "cloud:oauth:disconnect", provider: provider.name})) {
      notifyToast("Could not remove the account — backend offline");
    }
  }

  function statusLabel(provider: ProviderInfo) {
    const state = provider.connection?.checked_at && now - provider.connection.checked_at >= 300
      ? "unchecked" : provider.connection?.state;
    if (state === "unavailable") return "Unavailable";
    if (state === "refresh_needed") return "Refresh needed";
    if (needsBrowserSignIn(provider)) return "Signed out";
    if (state === "ready" && now - (provider.connection?.checked_at || 0) < 300) return "Connection checked";
    if (state === "service_ready" && now - (provider.connection?.checked_at || 0) < 300) return "Service available";
    if (state === "saved" || providerOAuthStatus(provider, config)?.connected) return "Account saved";
    return "Not checked";
  }

  function check(provider: ProviderInfo) {
    if (!checkProviderConnection(provider.name)) notifyToast("Check already running or backend offline");
  }

  return <section className="provider-simple-page">
    <header className="provider-section-heading">
      <div><span className="deck-instrument__eyebrow">ACCOUNTS</span><h3>Connect an account</h3></div>
      <button className="provider-inline-link" type="button" onClick={() => selectSettingsCategory("provider-keys")}>I have an API key</button>
    </header>
    <p className="provider-section-intro">Choose an account or a desktop service for VARIANT-1 chat.</p>
    {(providers.some(p => p.name === "anthropic" || p.name === "gemini") || savedGoogleAccounts.length > 0) &&
      <details className="provider-account-guidance">
        <summary>Using a Claude or Google plan in VARIANT-1 chat</summary>
        <p>Claude chat uses an Anthropic API key from API keys. Max, Ultra and Team subscribers can claim monthly API credits for their Claude Console organization. Claude Code sign-in applies to Claude Code. <a href="https://platform.claude.com/docs/en/about-claude/api-credits-for-subscribers" target="_blank" rel="noreferrer">Claude API credit eligibility ↗</a></p>
        <p>For Gemini, add a Gemini API key in Settings → API keys. Google AI Pro and Ultra subscribers can claim developer credits for eligible API usage. Antigravity subscription quota belongs to Google’s agent. <a href="https://developers.google.com/profile/help/benefits" target="_blank" rel="noreferrer">Google developer credit eligibility ↗</a></p>
        {savedGoogleAccounts.map(([id, label]) => <button key={id} type="button" className="provider-inline-link" onClick={() => {
          if (window.confirm(`Remove the saved ${label} connection from VARIANT-1?`) && !send({type: "cloud:oauth:disconnect", provider: id})) notifyToast("Could not remove the saved connection. Reconnect VARIANT-1 and try again.");
        }}>Remove saved {label} connection</button>)}
      </details>}
    <div className="provider-account-list">
      <button className="provider-account-row provider-account-row--local" type="button" onClick={() => selectSettingsCategory("local-models")}>
        <span className="provider-account-row__copy"><span className="provider-account-row__title"><strong>Local models</strong></span><small>Run a GGUF model on this device.</small></span>
        <span className="provider-account-row__trail" aria-hidden="true">›</span>
      </button>
      {connected.length ? <p className="provider-group-label">Checked</p> : null}
      {connected.map(provider => <ProviderAccountRow
        key={provider.name}
        provider={provider}
        connected
        stateLabel={statusLabel(provider)}
        onCheck={() => check(provider)}
        external={providerMethods(provider).includes("external")}
        onSelect={() => select(provider)}
        onRemove={providerMethods(provider).includes("oauth")
          ? () => remove(provider)
          : undefined}
      />)}
      {showOthers ? <>
        {connected.length ? <p className="provider-group-label">Other providers</p> : null}
        {others.map(provider => <ProviderAccountRow
          key={provider.name}
          provider={provider}
          connected={false}
          stateLabel={statusLabel(provider)}
          onCheck={() => check(provider)}
          onRemove={providerMethods(provider).includes("oauth") && (provider.name === "hermes" || hasSavedAccount(provider))
            ? () => remove(provider) : undefined}
          external={providerMethods(provider).includes("external")}
          onSelect={() => select(provider)}
        />)}
      </> : null}
      {collapsible ? <button className="provider-disclosure" type="button" aria-expanded={showAll} onClick={() => setShowAll(value => !value)}>
        {showAll ? "Collapse" : "Connect another provider"} <span aria-hidden="true">⌄</span>
      </button> : null}
    </div>
    <OAuthDialog providers={accountProviders}/>
  </section>;
}


export function ProviderKeys() {
  const {config} = usePlatformState();
  const [query, setQuery] = useState("");
  const [expanded, setExpanded] = useState("");
  const providers = useMemo(() => (config.providers || []).filter(provider => (
    providerMethods(provider).includes("api_key") && !provider.custom
  )), [config.providers]);
  const filtered = providers.filter(provider => {
    const needle = query.trim().toLowerCase();
    if (!needle) return true;
    return [provider.name, provider.display_name, ...(provider.credential_env_vars || [])]
      .some(value => String(value || "").toLowerCase().includes(needle));
  });

  return <section className="provider-simple-page">
    <button className="provider-local-endpoint-row" type="button" onClick={() => selectSettingsCategory("custom-endpoints")}>
      <span><strong>Local / custom endpoint</strong><small>Connect any OpenAI-compatible server.</small></span><b aria-hidden="true">›</b>
    </button>
    <label className="provider-search">
      <span aria-hidden="true">⌕</span>
      <input value={query} onChange={event => setQuery(event.target.value)} placeholder="Search API keys" aria-label="Search API-key providers"/>
    </label>
    <div className="provider-key-list">
      {filtered.map(provider => <ProviderKeyRow
        key={provider.name}
        provider={provider}
        credentials={config.credentials_by_provider?.[provider.name] || []}
        expanded={expanded === provider.name}
        onToggle={() => setExpanded(current => current === provider.name ? "" : provider.name)}
      />)}
      {!filtered.length ? <p className="provider-empty">No providers match “{query}”.</p> : null}
    </div>
  </section>;
}


type EndpointForm = {
  id: string;
  name: string;
  baseUrl: string;
  model: string;
  apiKey: string;
  contextLength: string;
  discoverModels: boolean;
  makeDefault: boolean;
  models: string[];
};

const EMPTY_ENDPOINT: EndpointForm = {
  id: "", name: "", baseUrl: "", model: "", apiKey: "",
  contextLength: "", discoverModels: true, makeDefault: true, models: [],
};

type EndpointOperation = "validate" | "save" | "activate" | "remove";
type PendingEndpointOperation = Readonly<{
  requestId: string;
  operation: EndpointOperation;
  fingerprint: string;
  targetId: string;
}>;

function endpointPayload(form: EndpointForm) {
  return {
    id: form.id || undefined,
    name: form.name.trim(),
    base_url: form.baseUrl.trim(),
    model: form.model.trim(),
    api_key: form.apiKey.trim() || undefined,
    context_length: Number(form.contextLength) || undefined,
    discover_models: form.discoverModels,
    make_default: form.makeDefault,
    models: form.models,
  };
}

function endpointFingerprint(form: EndpointForm): string {
  return JSON.stringify(endpointPayload(form));
}

function expectedEndpointId(form: EndpointForm): string {
  const source = [...(form.id || form.name).trim()].slice(0,120).join("");
  const slug = source.toLowerCase().replace(/[^a-z0-9]+/g,"-").replace(/^-+|-+$/g,"").replace(/^custom-/,"");
  return "custom-" + (slug || "endpoint").slice(0,72).replace(/-+$/,"");
}

function endpointForm(endpoint: CustomEndpoint): EndpointForm {
  return {
    id: endpoint.id,
    name: endpoint.name,
    baseUrl: endpoint.base_url,
    model: endpoint.model,
    apiKey: "",
    contextLength: endpoint.context_length ? String(endpoint.context_length) : "",
    discoverModels: endpoint.discover_models,
    makeDefault: endpoint.is_current,
    models: endpoint.models || [],
  };
}

export function CustomEndpointsPanel() {
  const {
    config, connected,
    customEndpointReceipt,
  } = usePlatformState();
  const endpoints = config.custom_endpoints || [];
  const [form, setForm] = useState<EndpointForm>(EMPTY_ENDPOINT);
  const [persistedId, setPersistedId] = useState("");
  const [pending, setPending] = useState<PendingEndpointOperation | null>(null);
  const [validation, setValidation] = useState<NonNullable<typeof customEndpointReceipt>["validation"]>(null);
  const [operationError, setOperationError] = useState("");
  const refresh = () => send({type:"cloud:custom-endpoints:list"});
  const received = !!pending && pending.requestId===customEndpointReceipt?.requestId && pending.operation===customEndpointReceipt.operation;
  const recovery = useSaveRecovery(received ? null : pending, connected, config.custom_endpoints, {
    release: () => setPending(null), refresh,
    describe: request => {
      const target = endpoints.find(row => row.id === request.targetId);
      if (request.operation === "remove") return target ? "The endpoint is still listed." : "The endpoint is absent from the refreshed list.";
      if (request.operation === "activate") return target?.is_current ? "This endpoint is now selected." : "This endpoint is currently inactive.";
      if (request.operation === "validate") return "Validation was interrupted. Test the endpoint again.";
      const submitted = JSON.parse(request.fingerprint) as ReturnType<typeof endpointPayload>;
      const match = target && target.name === submitted.name && target.model === submitted.model
        && target.base_url === submitted.base_url.replace(/\/+$/, "") && target.discover_models === submitted.discover_models
        && (target.context_length || 0) === (submitted.context_length || 0) && (!submitted.make_default || target.is_current);
      return match ? "The refreshed list contains matching endpoint settings." + (submitted.api_key ? " The submitted key remains unverified." : "")
        : "The refreshed list does not contain the submitted settings. Your edits are kept.";
    },
  });

  useEffect(() => {
    if (!pending || customEndpointReceipt?.requestId !== pending.requestId || customEndpointReceipt.operation !== pending.operation) return;
    const unchanged = pending.fingerprint === endpointFingerprint(form);
    if (!customEndpointReceipt.accepted) {
      setOperationError(customEndpointReceipt.error || "Custom endpoint operation failed");
    } else if (pending.operation === "validate" && unchanged && customEndpointReceipt.validation) {
      const result = customEndpointReceipt.validation;
      setValidation(result);
      if (result.ok) setForm(current => ({
        ...current,
        models: result.models || [],
        model: current.model || result.models?.[0] || "",
      }));
    } else if (pending.operation === "save" && customEndpointReceipt.endpoint) {
      const saved = customEndpointReceipt.endpoint;
      setPersistedId(saved.id);
      setForm(current => unchanged ? endpointForm(saved) : {...current, id: saved.id});
      notifyToast("Custom endpoint saved");
    } else if (pending.operation === "activate") {
      notifyToast("Custom endpoint selected for new cloud chats");
    } else if (pending.operation === "remove" && customEndpointReceipt.removed) {
      if (unchanged && form.id === pending.targetId) { setForm(EMPTY_ENDPOINT); setPersistedId(""); }
      notifyToast(customEndpointReceipt.fallbackMode === "local"
        ? "Endpoint deleted; new chats now default to Local"
        : "Custom endpoint deleted");
    }
    setPending(null);
  }, [customEndpointReceipt, form, pending]);

  function edit(next: EndpointForm) {
    setValidation(null);
    setOperationError("");
    setForm(next);
  }

  function begin(operation: EndpointOperation, message: {type: string; [key: string]: unknown}, targetId = "") {
    if (pending || recovery.waiting) return false;
    recovery.reset();
    const requestId = `custom-endpoint-${operation}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    clearCustomEndpointFeedback();
    setValidation(null);
    setOperationError("");
    if (!send({...message, request_id: requestId})) {
      notifyToast(`Could not ${operation} custom endpoint — backend offline`);
      return false;
    }
    setPending({requestId, operation, fingerprint: endpointFingerprint(form), targetId:targetId || persistedId || expectedEndpointId(form)});
    return true;
  }

  return <div className="custom-endpoints-page">
    <section className="custom-endpoints-section">
      <header className="provider-section-heading">
        <div><span className="deck-instrument__eyebrow">ENDPOINTS</span><h3>Custom Endpoints</h3></div>
        <span className="platform-badge">{endpoints.length}</span>
      </header>
      <div className="custom-endpoint-list">
        {endpoints.map(endpoint => <article className="custom-endpoint-row" key={endpoint.id}>
          <button type="button" onClick={() => {
            clearCustomEndpointFeedback();
            recovery.reset();
            setPersistedId(endpoint.id);
            edit(endpointForm(endpoint));
          }} disabled={!!pending}>
            <span className="custom-endpoint-row__title"><strong>{endpoint.name}</strong>{endpoint.is_current ? <em className="deck-status" data-tone="positive">Active</em> : null}</span>
            <code>{endpoint.base_url}</code>
            <small>{endpoint.model}{endpoint.has_api_key ? " · API key set" : ""}</small>
          </button>
          <div className="custom-endpoint-row__actions">
            <Button tone="quiet" disabled={endpoint.is_current || !!pending || recovery.waiting} onClick={() => begin("activate", {type: "cloud:custom-endpoint:activate", id: endpoint.id}, endpoint.id)}>Use</Button>
            <button type="button" disabled={!!pending || recovery.waiting} title="Delete endpoint" aria-label={`Delete ${endpoint.name}`} onClick={() => {
              if (window.confirm(`Delete ${endpoint.name}?`)) {
                begin("remove", {type: "cloud:custom-endpoint:remove", id: endpoint.id}, endpoint.id);
              }
            }}>×</button>
          </div>
        </article>)}
        {!endpoints.length ? <div className="custom-endpoint-empty"><strong>No custom endpoints</strong><span>Add an OpenAI-compatible endpoint below.</span></div> : null}
      </div>
    </section>

    <section className="custom-endpoints-section">
      <header className="provider-section-heading">
        <div><span className="deck-instrument__eyebrow">{persistedId ? "EDIT" : "ADD"}</span><h3>{persistedId ? "Edit Endpoint" : "Add Endpoint"}</h3></div>
      </header>
      <div className="custom-endpoint-editor">
        <div className="provider-editor-grid">
          <label className="platform-field"><span>Name</span><input value={form.name} onChange={event => edit({...form, name: event.target.value})} placeholder="Axet Proxy"/></label>
          <label className="platform-field"><span>Provider ID</span><input value={form.id} disabled={!!persistedId || !!pending} onChange={event => edit({...form, id: event.target.value})} placeholder="axet-proxy"/></label>
        </div>
        <label className="platform-field"><span>Endpoint URL</span><input value={form.baseUrl} onChange={event => edit({...form, baseUrl: event.target.value})} placeholder="http://127.0.0.1:8081/v1"/></label>
        <div className="custom-endpoint-model-grid">
          <label className="platform-field"><span>Default Model</span><input list="custom-endpoint-models" value={form.model} onChange={event => edit({...form, model: event.target.value})} placeholder="gpt-5.4"/>
            <datalist id="custom-endpoint-models">{form.models.map(model => <option key={model} value={model}/>)}</datalist>
          </label>
          <label className="platform-field"><span>Context</span><input inputMode="numeric" value={form.contextLength} onChange={event => edit({...form, contextLength: event.target.value})} placeholder="Auto"/></label>
        </div>
        <label className="platform-field"><span>API Key</span><input type="password" value={form.apiKey} onChange={event => edit({...form, apiKey: event.target.value})} placeholder={persistedId ? "Leave blank to keep current key" : "Optional"}/></label>
        <div className="custom-endpoint-options">
          <label><input type="checkbox" checked={form.makeDefault} onChange={event => edit({...form, makeDefault: event.target.checked})}/> Use for new chats</label>
          <label><input type="checkbox" checked={form.discoverModels} onChange={event => edit({...form, discoverModels: event.target.checked})}/> Discover models</label>
        </div>
        {validation ? <p className={validation.ok ? "provider-validation provider-validation--ok" : "provider-validation"}>{validation.message}</p> : null}
        {operationError ? <p className="runtime-error">{operationError}</p> : null}
        {recovery.message && <p role="status">{recovery.message} {recovery.waiting && connected && <Button onClick={refresh}>Refresh</Button>}</p>}
        <div className="provider-form-actions">
          <Button tone="quiet" disabled={!!pending || recovery.waiting || !form.name.trim() || !form.baseUrl.trim()} onClick={() => begin("validate", {type: "cloud:custom-endpoint:validate", endpoint: endpointPayload(form)})}>{pending?.operation === "validate" ? "Testing…" : "Test"}</Button>
          <Button tone="primary" disabled={!!pending || recovery.waiting || !form.name.trim() || !form.baseUrl.trim() || !form.model.trim()} onClick={() => begin("save", {type: "cloud:custom-endpoint:save", endpoint: endpointPayload(form)})}>{pending?.operation === "save" ? "Saving…" : "Save"}</Button>
          {form.id ? <Button tone="quiet" disabled={!!pending} onClick={() => {
            clearCustomEndpointFeedback();
            recovery.reset();
            setPersistedId("");
            edit(EMPTY_ENDPOINT);
          }}>New endpoint</Button> : null}
        </div>
      </div>
    </section>
  </div>;
}


function humanBytes(value: number): string {
  if (!value) return "";
  if (value >= 1024 ** 3) return `${(value / 1024 ** 3).toFixed(1)} GB`;
  return `${Math.max(1, Math.round(value / 1024 ** 2))} MB`;
}


const BACKEND_LABEL: Record<string, string> = {cuda: "NVIDIA CUDA", vulkan: "Vulkan", metal: "Apple Metal", cpu: "CPU"};

function backendLabel(value: string): string {
  return BACKEND_LABEL[value] || value;
}

type RuntimeStageId = "prepare" | "download" | "extract" | "verify";
type RuntimeStageState = "pending" | "running" | "succeeded" | "failed";

const RUNTIME_STAGES: ReadonlyArray<{id: RuntimeStageId; label: string}> = [
  {id: "prepare", label: "Prepare"},
  {id: "download", label: "Download"},
  {id: "extract", label: "Extract"},
  {id: "verify", label: "Verify"},
];

export function inferRuntimeStageIndex(job: InstallJob | undefined): number | null {
  if (!job) return 0;
  const step = String(job.step || "").toLowerCase();
  // Explicit backend stage labels take strict precedence over percentage thresholds
  // (runtime_installer.py reports up to 80% during download, 80-94% during extract).
  if (/\b(?:verif|validat|activat|health|finish|complet|ready)/.test(step)) return 3;
  if (/\b(?:extract|unpack|unzip|archive|copy|staging)/.test(step)) return 2;
  if (/\b(?:download|fetch|stream|transfer|bytes)/.test(step)) return 1;
  if (/\b(?:prepar|resolv|check|detect|select|start|init)/.test(step)) return 0;
  if (job.status === "error") return null;
  const progress = Math.max(0, Math.min(100, Number(job.progress || 0)));
  if (progress >= 95) return 3;
  if (progress >= 81) return 2;
  if ((job.done_bytes || 0) > 0 || progress >= 5) return 1;
  return 0;
}

function formatRuntimeElapsed(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  return `${m}:${String(s - m * 60).padStart(2, "0")}`;
}

function splitRuntimeError(job: InstallJob): {headline: string; detail: string} {
  const raw = String(job.error || job.step || "The last engine installation failed.").trim();
  const marker = raw.search(/\n?\s*Details:\s*/);
  if (marker >= 0) {
    const headline = raw.slice(0, marker).trim() || "The last engine installation failed.";
    const detail = raw.slice(marker).replace(/^\s*Details:\s*/, "").trim();
    return {headline, detail};
  }
  const lines = raw.split(/\r?\n/).map(line => line.trim()).filter(Boolean);
  if (lines.length > 1) return {headline: lines[0], detail: lines.slice(1).join("\n")};
  const technical = /net::|ECONN|ENOTFOUND|ETIMEDOUT|EACCES|EPERM|ERR_|HTTP\s+\d{3}|\bexit code\b|[A-Za-z]+Error:|[/\\]/i.test(raw);
  if (technical) {
    return {
      headline: job.step && job.step !== raw ? job.step : "The local engine installation didn't finish.",
      detail: raw,
    };
  }
  return {headline: raw, detail: ""};
}

export function LocalRuntimePanel() {
  const {config} = usePlatformState();
  const platform = (config.inference_platform || {}) as unknown as InferencePlatform;
  const status = (platform.local_runtime || {}) as Partial<LocalRuntimeStatus>;
  const jobs = (platform.install_jobs || []) as InstallJob[];
  const activeJob = activeEngineJob(jobs);
  const latestJob = jobs.find(item => item.runtime_id === "llamacpp");
  const failedJob = latestJob?.status === "error" ? latestJob : undefined;
  const [backend, setBackend] = useState("auto");
  const [detailsOpen, setDetailsOpen] = useState(false);
  const jobTimingRef = useRef<{id: string; startedAt: number} | null>(null);
  const [now, setNow] = useState(() => Date.now());

  if (activeJob) {
    if (jobTimingRef.current?.id !== activeJob.id) {
      jobTimingRef.current = {id: activeJob.id, startedAt: Date.now()};
    }
  } else {
    jobTimingRef.current = null;
  }

  useEffect(() => {
    if (!activeJob) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [activeJob?.id]);

  useEffect(() => {
    if (failedJob) setDetailsOpen(true);
  }, [failedJob?.id, failedJob?.error]);

  const known = !!platform.local_runtime;
  const supported = status.supported !== false;
  const backends = Array.isArray(status.available_backends) ? status.available_backends : [];
  const choice = backend === "auto" || backends.includes(backend) ? backend : "auto";
  const installed = !!status.installed;
  const managedInstalled = !!status.managed_installed;
  const checkoutActive = status.install_source === "bundled" || !!status.bundled_active;
  const customActive = status.install_source === "custom" || !!status.custom_active;
  const pendingRestart = !!status.pending_restart;
  const runningBinary = status.running_binary || "";
  const selectedBinary = status.configured_binary || status.active_binary || "";
  const binary = runningBinary || selectedBinary || status.binary || "";
  const operation = managedInstalled ? "update" : "install";
  const release = status.version || status.tag || "";
  const statusLabel = !known ? "Checking" : !supported ? "Unavailable" : pendingRestart ? "Restart pending"
    : status.managed_active || managedInstalled ? (status.update_available ? "Update available" : "Installed")
    : checkoutActive ? "Checkout build" : customActive ? "Custom" : status.update_available ? "Update available" : "Not installed";
  const note = !known ? "Checking the local engine…"
    : !supported ? "Local models aren't available on this platform yet. Cloud models work as usual."
    : installed ? "Runs local models on this computer. Manage model files and downloads below."
    : "VARIANT-1 doesn't include a local engine. Install llama.cpp once to run models on this computer; cloud models work without it.";

  const stageJob = activeJob || failedJob;
  const stageIndex = inferRuntimeStageIndex(stageJob);
  const activeStageIndex = stageIndex ?? 0;
  const rawProgress = Math.max(0, Math.min(100, Math.round(Number(activeJob?.progress || 0))));
  // Half-step fill (+0.5) so the visual bar never sits frozen at 0% while a stage runs.
  const stageFillPct = Math.round(((activeStageIndex + (activeJob ? 0.5 : 0)) / RUNTIME_STAGES.length) * 100);
  const visualFillPct = activeJob ? Math.max(rawProgress, stageFillPct) : rawProgress;
  const elapsed = activeJob && jobTimingRef.current ? formatRuntimeElapsed(Math.max(0, now - jobTimingRef.current.startedAt)) : "";
  const jobLogs = useMemo(() => {
    const src = stageJob;
    if (!src) return [] as string[];
    if (Array.isArray(src.logs) && src.logs.length) return src.logs;
    return [
      src.target_label ? `Target: ${src.target_label}` : "",
      src.backend ? `Backend: ${backendLabel(src.backend)}` : "",
      src.tag ? `Release: ${src.tag}` : "",
      src.step ? `Step: ${src.step}` : "",
      src.error ? `Error: ${src.error}` : "",
    ].filter(Boolean);
  }, [stageJob]);
  const splitErr = failedJob ? splitRuntimeError(failedJob) : null;

  return <section className="provider-runtime deck-instrument">
    <header className="deck-instrument__header">
      <div><span className="deck-instrument__eyebrow">LOCAL ENGINE</span><h3 className="deck-instrument__title">llama.cpp</h3></div>
      <span className={installed ? "platform-badge platform-badge--ready" : "platform-badge"}>{statusLabel}</span>
    </header>
    <p className="platform-note">{note}</p>
    {known && supported ? <div className="provider-runtime__facts deck-data-list">
      <div className="deck-data-row"><span><strong>Release</strong><small>{customActive ? "Custom llama.cpp executable" : checkoutActive ? "llama-server from this checkout's bin folder" : release ? `llama.cpp ${release}` : "Pinned by this VARIANT-1 build"}</small></span><em>{status.backend ? backendLabel(status.backend) : installed ? "" : "Not installed"}</em></div>
      {installed && binary ? <div className="deck-data-row"><span><strong>Engine binary</strong><small><code>{binary}</code></small></span><em>{runningBinary ? "Running" : "Selected"}</em></div> : null}
      {pendingRestart && selectedBinary && selectedBinary !== runningBinary ? <div className="deck-data-row"><span><strong>Next binary</strong><small><code>{selectedBinary}</code></small></span><em>Restart pending</em></div> : null}
    </div> : null}
    {activeJob ? <div className="provider-runtime__progress" role="status">
      <div className="provider-runtime__progress-header">
        <strong>{activeJob.step || "Installing the local engine"}</strong>
        <span className="provider-runtime__progress-readout">
          {elapsed ? <em className="provider-runtime__elapsed">{elapsed}</em> : null}
          <span className="provider-runtime__pct">{rawProgress}%</span>
        </span>
      </div>
      <div className="provider-runtime__track" aria-hidden="true">
        <span className="provider-runtime__fill" style={{"--runtime-progress": `${visualFillPct}%`} as CSSProperties}/>
      </div>
      <progress max="100" value={activeJob.progress || 0}/>
      <small className="provider-runtime__bytes">{activeJob.done_bytes ? `${humanBytes(activeJob.done_bytes)}${activeJob.total_bytes ? ` of ${humanBytes(activeJob.total_bytes)}` : ""}` : activeJob.target_label}</small>
      <ol className="provider-runtime__stages" aria-label="Engine installation stages">
        {RUNTIME_STAGES.map((stage, index) => {
          const state: RuntimeStageState = index < activeStageIndex ? "succeeded" : index === activeStageIndex ? "running" : "pending";
          return <li key={stage.id} className={`provider-runtime__stage is-${state}`} data-stage-state={state}>
            <span className="provider-runtime__stage-gutter" aria-hidden="true">
              {state === "running" ? <BrailleSpinner className="provider-runtime__stage-spinner"/> : state === "succeeded" ? <Icon name="check"/> : <i className="provider-runtime__stage-dot"/>}
            </span>
            <span className="provider-runtime__stage-name">{stage.label}</span>
            <span className="provider-runtime__stage-meta">
              {state === "running" ? (elapsed ? `Running · ${elapsed}` : "Running") : state === "succeeded" ? "Done" : "Pending"}
            </span>
          </li>;
        })}
      </ol>
      <div className="provider-runtime__progress-footer">
        <button type="button" className="provider-runtime__details-toggle" aria-expanded={detailsOpen} onClick={() => setDetailsOpen(open => !open)}>
          <Icon name={detailsOpen ? "down" : "chevron"}/>
          <span>{detailsOpen ? "Hide technical details" : "Technical details"}</span>
          {jobLogs.length ? <span className="provider-runtime__log-count">({jobLogs.length})</span> : null}
        </button>
        <Button tone="quiet" onClick={() => send({type: "inference:install:cancel", request_id: crypto.randomUUID(), id: activeJob.id})}>Cancel</Button>
      </div>
      {detailsOpen && jobLogs.length ? <pre className="provider-runtime__log" aria-label="Engine install output"><code>{jobLogs.join("\n")}</code></pre> : null}
    </div> : known && supported ? <div className="provider-runtime__actions">
      {failedJob && splitErr ? <div className="provider-runtime__failure" role="alert">
        <div className="provider-runtime__failure-head">
          <p className="runtime-error">{splitErr.headline}</p>
          {splitErr.detail ? <pre className="provider-runtime__error-detail"><code>{splitErr.detail}</code></pre> : null}
        </div>
        <ol className="provider-runtime__stages provider-runtime__stages--failed" aria-label="Failed engine installation stages" data-stage-known={stageIndex === null ? "false" : "true"}>
          {RUNTIME_STAGES.map((stage, index) => {
            const state: RuntimeStageState = stageIndex === null ? "pending" : index < stageIndex ? "succeeded" : index === stageIndex ? "failed" : "pending";
            return <li key={stage.id} className={`provider-runtime__stage is-${state}`} data-stage-state={state}>
              <span className="provider-runtime__stage-gutter" aria-hidden="true">
                {state === "failed" ? <Icon name="error"/> : state === "succeeded" ? <Icon name="check"/> : <i className="provider-runtime__stage-dot"/>}
              </span>
              <span className="provider-runtime__stage-name">{stage.label}</span>
              <span className="provider-runtime__stage-meta">{state === "failed" ? "Failed" : state === "succeeded" ? "Done" : stageIndex === null ? "Unknown" : "Pending"}</span>
            </li>;
          })}
        </ol>
        {jobLogs.length ? <div className="provider-runtime__log-drawer">
          <div className="provider-runtime__log-bar">
            <button type="button" className="provider-runtime__details-toggle" aria-expanded={detailsOpen} onClick={() => setDetailsOpen(open => !open)}>
              <Icon name={detailsOpen ? "down" : "chevron"}/>
              <span>{detailsOpen ? "Hide technical details" : "Technical details"}</span>
              <span className="provider-runtime__log-count">({jobLogs.length})</span>
            </button>
            {detailsOpen ? <CopyButton text={jobLogs.join("\n")} label="Copy log"/> : null}
          </div>
          {detailsOpen ? <pre className="provider-runtime__log" aria-label="Engine install output"><code>{jobLogs.join("\n")}</code></pre> : null}
        </div> : null}
      </div> : null}
      {backends.length > 1 ? <label className="platform-field"><span>Compute backend</span><select value={choice} onChange={event => setBackend(event.target.value)}>
        <option value="auto">Auto ({status.recommended_backend ? backendLabel(status.recommended_backend) : "best available"})</option>
        {backends.map(value => <option key={value} value={value}>{backendLabel(value)}</option>)}
      </select></label> : null}
      <Button tone="primary" onClick={() => send({
        type: "inference:install", request_id: crypto.randomUUID(),
        runtime_id: "llamacpp",
        target_id: "managed-binary:llamacpp",
        operation,
        backend: choice,
      })}>{managedInstalled ? (status.update_available ? "Update the local engine" : "Repair the local engine") : "Install the local engine"}</Button>
      <Button tone="quiet" onClick={() => send({type: "inference:platform:get"})}>Refresh status</Button>
    </div> : null}
  </section>;
}
