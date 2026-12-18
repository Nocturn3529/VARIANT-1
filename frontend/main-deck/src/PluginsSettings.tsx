import {DesktopSettingsAction} from "./ui/DesktopSettingsAction";
import {useEffect, useMemo, useState} from "react";
import {getDeckRuntime} from "./runtime/runtimeBridge";
import {
  openPluginsFolder,
  refreshPlugins,
  registerPluginsPanel,
  rescanPlugins,
  setPluginEnabled,
  usePluginsState,
  type PluginRow,
} from "./pluginsStore";
import {Button} from "./ui/Button";
import {SettingsSection} from "./ui/Settings";
import {Switch} from "./ui/Switch";
import {ConfirmDialog} from "./ui/ConfirmDialog";

const KIND_LABELS: Readonly<Record<string, string>> = {
  capabilities: "Tools",
  skills: "Skills",
  mcp_server: "MCP",
  commands: "Commands",
  model_providers: "Models",
  messaging_adapters: "Messaging",
};

function kindsFor(plugin: PluginRow): string[] {
  const labels = plugin.contribution_kinds.map(kind => KIND_LABELS[kind] || kind);
  return labels.length ? labels : ["Resource"];
}

type Choice = {plugin: PluginRow; enabled: boolean};

function reviewText({plugin, enabled}: Choice): string {
  const {pins, dev_mounts, active_version} = plugin.review!;
  const pinned = pins === 1 ? "1 chat pin" : pins + " chat pins";
  const mounted = dev_mounts ? " Developer mounts stay in place." : "";
  if (enabled) {
    const prior = active_version ? " This replaces v" + active_version + " as the default." : "";
    return "Enable v" + plugin.version + " for chats using the default. Plugin code can run when used." +
      prior + (pins ? " Keep " + pinned + "." : "") + mounted;
  }
  return (active_version ? "Disable v" + active_version + " for all chats." : "Remove pinned access.") +
    (pins ? " Clear " + pinned + " for this plugin." : "") + " Installed files stay on disk." + mounted;
}

export function PluginsSettings() {
  useEffect(() => {
    const runtime = getDeckRuntime();
    if (runtime) registerPluginsPanel(runtime);
  }, []);
  const {connected, plugins, pending, loading, error, scanSummary} = usePluginsState();
  const [query, setQuery] = useState("");
  const [decision, setDecision] = useState<Choice | null>(null);
  const [scanReview, setScanReview] = useState<PluginRow[] | null>(null);
  const scanning = Object.values(pending).some(item => item.operation === "rescan");
  const shown = useMemo(() => {
    const needle = query.trim().toLocaleLowerCase();
    if (!needle) return plugins;
    return plugins.filter(plugin => [
      plugin.name,
      plugin.package_id,
      plugin.description,
      plugin.error,
      ...kindsFor(plugin),
    ].some(value => value.toLocaleLowerCase().includes(needle)));
  }, [plugins, query]);

  return <div className="plugins-settings">
    <SettingsSection
      eyebrow="LIBRARY"
      title="Installed plugins"
      description="Add a trusted plugin to the folder, then choose Rescan to install it."
      action={<div className="plugins-settings__actions">
        <DesktopSettingsAction category="plugins">
          <Button tone="quiet" onClick={() => { void openPluginsFolder(); }}>Open folder</Button>
        </DesktopSettingsAction>
        <Button tone="quiet" disabled={!connected || loading} onClick={refreshPlugins}>Refresh</Button>
        <Button tone="quiet" disabled={!connected || loading} onClick={() => setScanReview(plugins)}>
          {scanning ? "Scanning…" : "Rescan"}
        </Button>
      </div>}
    >
      <div className="plugins-settings__summary">
        <span className={connected ? "is-online" : ""} aria-hidden="true" />
        <strong>{connected ? `${plugins.length} plugin${plugins.length === 1 ? "" : "s"}` : "Backend offline"}</strong>
        {scanSummary ? <small>{scanSummary}</small> : null}
      </div>
      <input
        className="plugins-settings__search"
        type="search"
        value={query}
        onChange={event => setQuery(event.target.value)}
        placeholder="Search plugins"
        spellCheck={false}
        aria-label="Search plugins"
      />
      {error ? <p className="plugins-settings__error" role="status">{error}</p> : null}
      <div className="plugins-settings__list" role="list">
        {shown.map(plugin => {
          const failed = plugin.status === "error" || !!plugin.error;
          const prior = !plugin.active && plugin.review?.active_version;
          const pinned = !plugin.active && !!plugin.review?.pins;
          return <div className={`plugins-settings__row${failed ? " is-error" : ""}`} role="listitem" key={plugin.package_id}>
            <div className="plugins-settings__copy">
              <div className="plugins-settings__name">
                <strong>{plugin.name}</strong>
                {plugin.version ? <span>v{plugin.version}</span> : null}
                {prior ? <span>v{prior} enabled</span> : null}
                {kindsFor(plugin).map(kind => <span key={kind}>{kind}</span>)}
              </div>
              <p>{failed ? plugin.error : (plugin.description || plugin.package_id)}</p>
            </div>
            {failed ? <span className="plugins-settings__failed">Failed</span> :
              !plugin.review ? <small>Read only</small> :
              <div className="plugins-settings__actions">
                {prior || pinned ? <Button tone="quiet" disabled={loading}
                  onClick={() => setDecision({plugin, enabled: false})}>
                  {prior ? "Disable v" + prior : "Clear pins"}
                </Button> : null}
                <Switch
                  checked={plugin.active}
                  disabled={loading || !connected}
                  onChange={enabled => setDecision({plugin, enabled})}
                  aria-label={(plugin.active ? "Disable " : "Enable ") + plugin.name + " v" + plugin.version}
                />
              </div>}
          </div>;
        })}
        {!shown.length ? <div className="plugins-settings__empty">
          {query ? "No matching plugins." : "No plugins installed. Add one to the plugins folder and rescan."}
        </div> : null}
      </div>
    </SettingsSection>
    {connected && !loading && decision && plugins.includes(decision.plugin) && <ConfirmDialog
      title={decision.enabled ? "Enable plugin?" : "Remove plugin access?"}
      message={decision.plugin.package_id}
      detail={reviewText(decision)}
      danger
      confirmLabel={decision.enabled ? "Enable" : decision.plugin.review?.active_version ? "Disable" : "Clear pins"}
      onCancel={() => setDecision(null)}
      onConfirm={() => {
        setDecision(null);
        setPluginEnabled(decision.plugin, decision.enabled);
      }}
    />}
    {connected && !loading && scanReview === plugins && <ConfirmDialog
      title="Rescan the plugins folder?"
      message="Install new plugins and updates from this folder. New plugins are enabled automatically."
      detail="Installation can build dependencies and run setup code. Continue only if you trust every folder."
      danger
      confirmLabel="Rescan and install"
      onCancel={() => setScanReview(null)}
      onConfirm={() => {
        setScanReview(null);
        rescanPlugins();
      }}
    />}
  </div>;
}
