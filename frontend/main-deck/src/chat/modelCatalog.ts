import type {ComposerModelOption, ComposerModelProvider} from "../sessionContextStore";

export type ModelRoute = Readonly<{mode: "local" | "cloud"; provider: string; model: string}>;
export type NewChatModel = ModelRoute & {automatic: boolean};
export type ModelEntry = {
  key: string;
  provider: ComposerModelProvider;
  model: ComposerModelOption;
  words: string;
  name: string;
  id: string;
};
export type ModelFilter = "all" | "favorites" | "recent" | `provider:${string}`;
export type ModelPreferences = {favorites: string[]; recent: string[]};

const EFFORT_LABELS: Readonly<Record<string, string>> = {
  none: "None", off: "Off", minimal: "Minimal", low: "Low", medium: "Medium",
  high: "High", xhigh: "XHigh", max: "Max", ultra: "Ultra",
};
export function reasoningEffortLabel(value: string): string { return EFFORT_LABELS[value] || value; }

const storageKey = "variant1.modelPicker.v1";
const recentLimit = 10;
let memory: ModelPreferences = {favorites: [], recent: []};

export function routeKey(route: ModelRoute): string {
  return JSON.stringify([route.mode, route.provider, route.model]);
}

export function readModelPreferences(): ModelPreferences {
  try {
    const data = JSON.parse(window.localStorage.getItem(storageKey) || "{}");
    const keys = (list: unknown): string[] => Array.isArray(list)
      ? [...new Set(list.filter((item): item is string => typeof item === "string"))] : [];
    memory = {favorites: keys(data.favorites), recent: keys(data.recent).slice(0, recentLimit)};
  } catch { /* Storage may be unavailable in a private window. */ }
  return memory;
}

function save(data: ModelPreferences): ModelPreferences {
  memory = data;
  try { window.localStorage.setItem(storageKey, JSON.stringify(data)); } catch { /* Session only. */ }
  return data;
}

export function toggleFavorite(key: string): ModelPreferences {
  const {favorites, recent} = readModelPreferences();
  return save({recent, favorites: favorites.includes(key) ? favorites.filter(item => item !== key) : [key, ...favorites]});
}

// Add a recent choice only when the server has confirmed the switch.
export function rememberModel(route: ModelRoute): void {
  const key = routeKey(route);
  const {favorites, recent} = readModelPreferences();
  save({favorites, recent: [key, ...recent.filter(item => item !== key)].slice(0, recentLimit)});
}

export function readModelRoute(value: unknown): ModelRoute | undefined {
  if (!value || typeof value !== "object") return;
  const {mode, provider, model} = value as Record<string, unknown>;
  if (mode !== "local" && mode !== "cloud") return;
  if (mode === "cloud" && (typeof provider !== "string" || !provider || typeof model !== "string" || !model)) return;
  return {mode, provider: mode === "local" ? "local" : String(provider), model: typeof model === "string" ? model : ""};
}

export function providerKey(provider: ComposerModelProvider): ModelFilter {
  return `provider:${provider.mode}:${provider.id}`;
}

const normalize = (text: string) => text.normalize("NFKC").toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");

export function buildCatalog(providers: readonly ComposerModelProvider[]): ModelEntry[] {
  return providers.flatMap(provider => {
    const source = normalize(provider.name) + " " + normalize(provider.id);
    return provider.models.map(model => {
      const name = normalize(model.label), id = normalize(model.id);
      return {provider, model, name, id, words: `${name} ${id} ${source}`,
        key: routeKey({mode: provider.mode, provider: provider.id, model: model.id})};
    });
  });
}

export function filterCatalog(catalog: ModelEntry[], query: string, filter: ModelFilter,
  preferences: ModelPreferences, selected?: ComposerModelOption): ModelEntry[] {
  const terms = query.trim().split(/\s+/).map(normalize).filter(Boolean);
  const match = terms.join("");
  const favorites = new Set(preferences.favorites);
  const recent = new Map(preferences.recent.map((id, index) => [id, index]));
  const result = catalog.filter(entry => {
    if (filter === "favorites" && !favorites.has(entry.key)) return false;
    if (filter === "recent" && !recent.has(entry.key)) return false;
    if (filter.startsWith("provider:") && providerKey(entry.provider) !== filter) return false;
    return terms.every(term => entry.words.includes(term));
  });
  // Exact model IDs win over partial matches. Keep the catalog's order for
  // ties and for provider browsing, where rows shouldn't move on starring.
  const rank = (entry: ModelEntry) => {
    if (match) return entry.id === match || entry.name === match ? 0
      : entry.name.startsWith(match) || entry.id.startsWith(match) ? 1 : 2;
    if (filter === "recent") return recent.get(entry.key) ?? recentLimit;
    if (filter !== "all") return 0;
    if (entry.model === selected) return -2;
    if (favorites.has(entry.key)) return -1;
    return recent.get(entry.key) ?? recentLimit;
  };
  return result.sort((a, b) => rank(a) - rank(b));
}
