import {LocalInferenceWidget} from "./overview/LocalInferenceWidget";
import {LivePerformanceWidget} from "./overview/LivePerformanceWidget";
import {ApiCostLimitsWidget} from "./overview/ApiCostLimitsWidget";
import {ModelUsageWidget} from "./overview/ModelUsageWidget";
import {requestTelemetry, streamLive, useOverviewTelemetry} from "./overviewStore";
import {selectOverviewTab, useOverviewTab, type OverviewTab} from "./overview/overviewTabStore";

const TABS: ReadonlyArray<OverviewTab> = ["inference", "system", "cloud", "models"];

export function OverviewDestination() {
  const telemetry = useOverviewTelemetry();
  const tab = useOverviewTab();
  const stream=({system:"hardware",inference:"inference",cloud:"cloudUsage",models:"modelUsage"} as const)[tab];
  const received=telemetry.received[stream];
  const live=streamLive(telemetry,stream);
  const timestamp=received===undefined ? "" : new Date(received).toLocaleTimeString();
  const status=live ? "Updated" : !telemetry.connected ? "Offline" : timestamp ? "Last update" : "Waiting for data";
  return <div className="overview-scroll overview-shell overview-widget-shell deck-destination-scroll deck-theme-void">
    <nav className="utility-tabs" aria-label="Overview details">
      {TABS.map(id => <button type="button" key={id} aria-pressed={tab === id} onClick={() => selectOverviewTab(id)}>{id[0].toUpperCase() + id.slice(1)}</button>)}
      <small className="overview-freshness" data-live={live}>{status}{timestamp ? " · "+timestamp : ""}</small>
    </nav>
    <div className="overview-page deck-destination-page" key={tab} data-tab={tab}>
      <div className="overview-widget-stack">
        {tab === "inference" ? <LocalInferenceWidget telemetry={telemetry.inference} live={live} onRefresh={() => requestTelemetry({notify: true})}/> : null}
        {tab === "system" ? <LivePerformanceWidget telemetry={telemetry.hardware} history={telemetry.history} live={live} now={telemetry.now}/> : null}
        {tab === "cloud" ? <ApiCostLimitsWidget telemetry={telemetry.cloudUsage} live={live}/> : null}
        {tab === "models" ? <ModelUsageWidget telemetry={telemetry.modelUsage} live={live}/> : null}
      </div>
    </div>
  </div>;
}
