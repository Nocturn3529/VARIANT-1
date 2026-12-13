import {useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent} from "react";
import {requestModelOptions, useSessionContextState, type ComposerModelOption} from "../sessionContextStore";
import {Icon, type IconName} from "../ui/Icon";
import {shortModelName} from "./receipt";
import {openLocalEngine, useLocalEngine} from "../localEngine";
import {buildCatalog, filterCatalog, providerKey, readModelPreferences, reasoningEffortLabel, routeKey, toggleFavorite,
  type ModelEntry, type ModelFilter} from "./modelCatalog";
import type {useNewChatModel} from "./useNewChatModel";
import type {PickerProps, Reasoning} from "./ModelPicker";

const PAGE = 40;
type Group = {id: ModelFilter; label: string; count: number; icon?: IconName; note?: string};

export default function ModelMenu({sessionId, disabled, onChoose, onChooseReasoning, buttonRef, onClose, newChat, selected,
  selectedEffort, effectiveToggle}: PickerProps & {
    newChat: ReturnType<typeof useNewChatModel>;
    selected?: ComposerModelOption;
    selectedEffort?: string;
    effectiveToggle?: boolean;
  }) {
  const context = useSessionContextState();
  const engine = useLocalEngine();
  const ownsContext = context.sessionId === sessionId;
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<ModelFilter>("all");
  const [options, setOptions] = useState("");
  const [limit, setLimit] = useState(PAGE);
  const [preferences, setPreferences] = useState(readModelPreferences);
  const search = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const catalog = useMemo(() => ownsContext ? buildCatalog(context.modelProviders) : [], [context.modelProviders, ownsContext]);
  const {editing, pending} = newChat;
  const loading = context.modelOptionsStatus === "loading";
  const defaultModel = ownsContext ? context.newChatModel : undefined;
  const defaultKey = defaultModel && routeKey(defaultModel);
  const defaultEntry = catalog.find(entry => entry.key === defaultKey);
  const active = editing ? defaultEntry?.model : selected;
  const entries = useMemo(() => filterCatalog(catalog, query, filter, preferences, active), [catalog, query, filter, preferences, active]);
  const favoriteKeys = new Set(preferences.favorites);
  const groups: Group[] = [
    {id: "all", label: "All models", icon: "layers", count: catalog.length},
    {id: "favorites", label: "Favorites", icon: "star", count: catalog.filter(entry => favoriteKeys.has(entry.key)).length},
    {id: "recent", label: "Recent", icon: "clock", count: catalog.filter(entry => preferences.recent.includes(entry.key)).length},
    ...context.modelProviders.map(provider => ({id: providerKey(provider), label: provider.name,
      count: provider.models.length, note: provider.warning || provider.description})),
  ];
  const currentProvider = context.modelProviders.find(provider => providerKey(provider) === filter);
  const blocked = disabled || !!pending || !ownsContext;
  const close = () => { onClose(); buttonRef.current?.focus(); };
  const choose = ({model, provider}: ModelEntry, settings: Reasoning = {}) => {
    if (blocked || !model.selectable) return;
    const route = {mode: provider.mode, provider: provider.id, model: model.id};
    if (editing) { newChat.choose(route); return; }
    if (model === selected && settings.reasoningEffort) onChooseReasoning(settings.reasoningEffort);
    else onChoose({...route, label: model.label, ...settings});
    close();
  };

  useLayoutEffect(() => {
    setQuery("");
    setFilter("all");
    search.current?.focus({preventScroll: true});
  }, [editing]);
  useLayoutEffect(() => {
    setLimit(PAGE);
    setOptions("");
    if (list.current) list.current.scrollTop = 0;
  }, [filter, query, editing]);
  useLayoutEffect(() => {
    if (options) list.current?.querySelector(".model-picker__effort-menu")?.scrollIntoView?.({block: "nearest"});
  }, [options]);
  useEffect(() => {
    if (filter.startsWith("provider:") && !currentProvider && !loading) setFilter("all");
  }, [currentProvider, filter, loading]);

  const selectFilter = (value: ModelFilter) => {
    setFilter(value);
    search.current?.focus();
  };
  const more = () => setLimit(value => Math.min(entries.length, value + PAGE));
  const move = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing || event.altKey || event.metaKey || event.ctrlKey) return;
    const fromSearch = event.target === search.current;
    const keys = fromSearch ? ["ArrowDown", "ArrowUp", "Enter"] : ["ArrowDown", "ArrowUp", "Home", "End"];
    if (!keys.includes(event.key)) return;
    event.preventDefault();
    const rows = [...(list.current?.querySelectorAll<HTMLButtonElement>("[data-model-option]:enabled") || [])];
    const last = rows.at(-1);
    if (fromSearch) {
      if (event.key === "Enter") { if (query.trim()) rows[0]?.click(); }
      else (event.key === "ArrowUp" ? last : rows[0])?.focus();
      return;
    }
    const index = rows.indexOf(event.target as HTMLButtonElement);
    if (index < 0) return;
    if (event.key === "ArrowUp" && index === 0) { search.current?.focus(); return; }
    if (event.key === "ArrowDown" && index === rows.length - 1 && limit < entries.length) {
      more();
      list.current?.ownerDocument.defaultView?.requestAnimationFrame(() => {
        list.current?.querySelectorAll<HTMLButtonElement>("[data-model-option]:enabled")[index + 1]?.focus();
      });
      return;
    }
    (event.key === "Home" ? rows[0] : event.key === "End" ? last : rows[index + (event.key === "ArrowUp" ? -1 : 1)])?.focus();
  };
  return <>
    <header className="model-picker__search">
      <Icon name="search"/><input ref={search} type="search" aria-label="Search models" placeholder="Search models or providers"
        autoComplete="off" spellCheck={false} value={query} onChange={event => setQuery(event.target.value)} onKeyDown={move}/>
      {query && <button type="button" aria-label="Clear search" onClick={() => { setQuery(""); search.current?.focus(); }}><Icon name="close"/></button>}
      <button type="button" aria-label="Refresh models" title="Refresh models" disabled={loading || !!pending}
        onClick={() => requestModelOptions(sessionId, {refresh: true})}>
        {loading ? <i className="composer-spinner" aria-hidden="true"/> : <Icon name="refresh"/>}
      </button>
    </header>
    {context.modelOptionsStatus === "error" && <div className="model-picker__error" role="alert">
      <span>{context.modelOptionsError || "Could not load models."}</span>
      <button type="button" onClick={() => requestModelOptions(sessionId, {refresh: true})}>Retry</button>
    </div>}
    {newChat.error && <div className="model-picker__error" role="alert">{newChat.error}</div>}
    <div className="model-picker__body">
      <nav className="model-picker__filters scroll-fade-y" aria-label="Filter models">
        {groups.map(group => <button key={group.id} type="button" className="model-picker__provider"
          data-filter={group.id} aria-pressed={group.id === filter} title={group.note || group.label}
          onClick={() => selectFilter(group.id)}>
          {group.icon && <Icon name={group.icon}/>}<span>{group.label}</span><small>{group.count}</small>
        </button>)}
      </nav>
      <select className="model-picker__compact" aria-label="Filter models" value={filter}
        onChange={event => selectFilter(event.target.value as ModelFilter)}>
        {groups.map(group => <option key={group.id} value={group.id}>{group.label} ({group.count})</option>)}
      </select>
      <div ref={list} className="model-picker__results scroll-fade-y" onKeyDown={move} aria-label="Models"
        onScroll={event => {
          const node = event.currentTarget;
          if (limit < entries.length && node.scrollHeight - node.scrollTop - node.clientHeight < 160) more();
        }}>
        {currentProvider?.warning && <p className="model-picker__note">{currentProvider.warning}</p>}
        {currentProvider?.mode === "local" && engine.missing && <button type="button" className="model-picker__engine"
          onClick={() => { close(); openLocalEngine(); }}>
          {engine.installing !== null ? `Installing the local engine… ${engine.installing}%` : "Set up local models"}
        </button>}
        {entries.slice(0, limit).map(entry => {
          const {key, model, provider} = entry;
          const current = active === model;
          const starred = favoriteKeys.has(key);
          const local = provider.mode === "local";
          const reason = !model.selectable ? model.detail || "Unavailable" : local && engine.missing ? "Local engine required"
            : editing && local && model.id !== context.localModel ? "Load this model first in Settings" : "";
          const inactive = blocked || !!reason || (editing && context.modelOptionsStatus !== "ready");
          const hasEffort = model.reasoningEfforts.length > 0;
          const detail = reason || provider.name + (model.detail ? " · " + model.detail : "");
          const managed = model.reasoningMandatory ? "Always on" : model.reasoningSupported ? "Managed" : "";
          const status = model.reasoningToggle ? current && effectiveToggle !== undefined ? effectiveToggle ? "On" : "Off" : "Reasoning"
            : current && selectedEffort ? reasoningEffortLabel(selectedEffort) : "Effort";
          return <div key={key} className="model-picker__item">
            <div className="model-picker__row" data-current={current}>
              <button type="button" className="model-picker__model" data-model-option={model.id} data-provider={provider.id}
                aria-pressed={current} disabled={inactive} title={reason || model.id}
                onClick={() => choose(entry)}>
                <span><strong>{model.label}</strong><small>{detail}</small></span>
                {current && <Icon name="check" className="model-picker__check"/>}
              </button>
              {!editing && (hasEffort || model.reasoningToggle ? <button type="button" className="model-picker__options-trigger"
                aria-expanded={options === key} aria-label={`${model.label} options`} disabled={inactive}
                title={hasEffort ? "Choose reasoning effort" : "Turn reasoning on or off"}
                onClick={() => setOptions(value => value === key ? "" : key)}>
                <Icon name="thought"/>{status}<Icon name="down"/>
              </button> : managed && <span className="model-picker__managed"
                title={model.reasoningMandatory ? "Reasoning is required for this model" : "Reasoning is managed by the provider"}>
                <Icon name="thought"/>{managed}</span>)}
              <button className="model-picker__favorite" type="button" aria-pressed={starred}
                aria-label={`Favorite ${model.label} on ${provider.name}`}
                title={starred ? "Remove from favorites" : "Add to favorites"}
                onClick={() => setPreferences(toggleFavorite(key))}><Icon name="star"/></button>
            </div>
            {options === key && !editing && !inactive && <ReasoningOptions model={model}
              effort={current ? selectedEffort : undefined} enabled={current ? effectiveToggle : undefined}
              choose={settings => choose(entry, settings)}/>}
          </div>;
        })}
        {limit < entries.length && <button type="button" className="model-picker__more" onClick={more}>Show more · {entries.length - limit} remaining</button>}
        {!entries.length && <p className="model-picker__empty" role="status">
          {loading ? "Loading models…" : query ? "No models match this search."
            : filter === "favorites" ? "Star a model to keep it here." : filter === "recent" ? "Models you switch to will appear here."
            : "No connected models."}
        </p>}
      </div>
    </div>
    <footer className="model-picker__default" data-editing={editing}>
      <Icon name={editing ? "check" : "plus"}/>
      {editing ? <strong role="status">{pending ? "Saving default…" : "Choose a model for new chats"}</strong> : <>
        <strong>New chats</strong>
        <span title={defaultModel && `${defaultModel.provider} · ${defaultModel.model}`}>
          {defaultEntry && defaultEntry.provider.name + " · "}
          {defaultEntry?.model.label || shortModelName(defaultModel?.model || "") || (loading ? "Loading…" : "Choose a default")}
          {defaultModel?.automatic && " · Auto"}
        </span>
      </>}
      <button type="button" disabled={blocked || (!editing && loading)} onClick={() => newChat.edit(!editing)}
        aria-label={editing ? "Cancel default selection" : "Change default model for new chats"}>{editing ? "Cancel" : "Change"}</button>
    </footer>
  </>;
}

function ReasoningOptions({model, effort, enabled, choose}: {
  model: ComposerModelOption;
  effort?: string;
  enabled?: boolean;
  choose: (settings: Reasoning) => void;
}) {
  const toggle = model.reasoningToggle;
  return <div className="model-picker__effort-menu" role="group" aria-label={`${model.label} ${toggle ? "reasoning" : "reasoning effort"}`}>
    <span>{toggle ? "Reasoning" : "Reasoning effort"}
      {model.defaultReasoningEffort ? " · Default " + reasoningEffortLabel(model.defaultReasoningEffort)
        : toggle && model.reasoningDefaultEnabled !== undefined ? " · Default " + (model.reasoningDefaultEnabled ? "on" : "off") : ""}
    </span>
    <div>{toggle ? [true, false].map(value => <button type="button" key={String(value)} aria-pressed={enabled === value}
      onClick={() => choose({reasoningEnabled: value})}>{value ? "On" : "Off"}</button>)
      : model.reasoningEfforts.map(value => <button type="button" key={value} aria-pressed={effort === value}
        onClick={() => choose({reasoningEffort: value})}>{reasoningEffortLabel(value)}</button>)}</div>
  </div>;
}
