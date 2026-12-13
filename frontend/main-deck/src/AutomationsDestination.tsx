import {useMemo, type FormEvent} from "react";
import {draftTrigger,nextCalendarTime,triggerError} from "./automationSchedule";
import {
  automationKind,
  changeAutomationDraft as change,
  checkAutomationRun,
  dismissUnknownRun,
  closeAutomationBuilder,
  openAutomationBuilder,
  relativeAutomationTime,
  refreshAutomationDefinitions,
  removeAutomation,
  runAutomation,
  saveAutomation,
  setAutomationFilter,
  toggleAutomation,
  useAutomationState,
  type AutomationItem,
} from "./automationStore";
import {isActionSurface} from "./chat/runtimeProfile";
import {Button} from "./ui/Button";
import {EmptyState} from "./ui/EmptyState";
import {Switch} from "./ui/Switch";

function AutomationBuilder({item}: {item: AutomationItem | null}) {
  const {draft,pendingSave,unconfirmedSave,saveError}=useAutomationState();
  const saving=!!pendingSave;
  const awaitingCheck=!!unconfirmedSave && !unconfirmedSave.checked;
  const {name,prompt,triggerType,originalTrigger,time,day,seconds,expr,misfire}=draft;
  const retainedTrigger=!!originalTrigger && !["daily","weekdays","weekly","interval","cron"].includes(triggerType);
  const trigger=draftTrigger(draft);
  const invalid=triggerError(trigger);
  const due=nextCalendarTime(trigger);

  function submit(event: FormEvent) {
    event.preventDefault();
    saveAutomation({name, prompt, trigger, misfire_policy: misfire});
  }

  return <form className="automation-builder deck-instrument" onSubmit={submit}>
    <div className="automation-builder__heading deck-instrument__header">
      <div className="deck-instrument__heading">
        <span className="deck-instrument__eyebrow">Automation definition</span>
        <h2 className="deck-instrument__title">{item ? "Edit automation" : "New automation"}</h2>
        <p className="deck-instrument__description">{retainedTrigger ? "Edit the instruction for this event." : "Choose when to run this instruction."}</p>
      </div>

    </div>
    <fieldset disabled={saving} className="automation-builder__grid">
      <label><span>Name</span><input autoFocus maxLength={80} value={name} onChange={e => change({name:e.target.value})} placeholder="Morning briefing"/></label>
      <label className="automation-builder__instruction"><span>Instruction</span><textarea rows={3} maxLength={2000} value={prompt} onChange={e => change({prompt:e.target.value})} placeholder="Summarize my priorities and send me the result."/></label>
      <label><span>Trigger</span><select value={triggerType} onChange={e => change({triggerType:e.target.value})}>
        {retainedTrigger ? <option value={triggerType}>Existing {triggerType} trigger</option> : null}
        <option value="daily">Daily</option><option value="weekdays">Weekdays</option>
        <option value="weekly">Weekly</option><option value="interval">Interval</option>
        <option value="cron">Cron expression</option>
      </select></label>
      {retainedTrigger ? <p>Event configuration is preserved when you save this automation.</p> : null}
      {(triggerType === "daily" || triggerType === "weekdays") && <label><span>At</span><input type="time" required value={time} onChange={e => change({time:e.target.value})}/></label>}
      {triggerType === "weekly" && <><label><span>Day</span><select value={day} onChange={e => change({day:e.target.value})}>{["mon","tue","wed","thu","fri","sat","sun"].map(value => <option value={value} key={value}>{value.toUpperCase()}</option>)}</select></label><label><span>At</span><input type="time" required value={time} onChange={e => change({time:e.target.value})}/></label></>}
      {triggerType === "interval" && <label><span>Every (seconds)</span><input type="number" required step={1} min={60} value={seconds} onChange={e => change({seconds:e.target.value})}/></label>}
      {triggerType === "cron" && <label><span>Cron</span><input value={expr} onChange={e => change({expr:e.target.value})} placeholder="0 9 * * *" required/></label>}
      <label><span>Missed schedule</span><select value={misfire} onChange={e => change({misfire:e.target.value as "latest" | "skip"})}><option value="latest">Run latest once</option><option value="skip">Skip</option></select></label>
      {due ? <small>Next local time · {due.toLocaleString(undefined,{weekday:"short",month:"short",day:"numeric",hour:"numeric",minute:"2-digit"})}</small> : null}
      {triggerType==="interval" && !invalid && <small>Every {seconds} seconds from the schedule start.</small>}
    </fieldset>
    {invalid && <p className="workbench-tool-error" role="alert">{invalid}</p>}
    {saveError ? <p className="workbench-tool-error" role="alert">{saveError} {unconfirmedSave && <Button onClick={refreshAutomationDefinitions}>Refresh definitions</Button>}</p> : null}
    <div className="automation-builder__actions"><Button disabled={saving} onClick={closeAutomationBuilder}>Cancel</Button><Button tone="primary" type="submit" disabled={saving || awaitingCheck || !!invalid}>{saving ? "Saving…" : item ? "Save changes" : "Create automation"}</Button></div>
  </form>;
}

function runtimeLabel(item: AutomationItem): string {
  const runtime = item.runtime;
  if (!runtime) return "Runtime status unavailable";
  if (runtime.error) return `Runtime blocked · ${runtime.error}`;
  if (runtime.assignment_state !== "pinned") return "Runtime not assigned";
  const surface = isActionSurface(runtime.action_surface)
    ? "VARIANT-1 environment"
    : "Retired runtime";
  const kernelState = runtime.busy ? "busy" : runtime.kernel.state || "absent";
  const mutation = isActionSurface(runtime.action_surface)
    ? " · mutation off"
    : "";
  return `${surface}${mutation} · kernel ${kernelState}`;
}

function AutomationCard({item}: {item: AutomationItem}) {
  const kind = automationKind(item);
  const {actions,connected,builderOpen}=useAutomationState();
  const action=actions[item.id];
  const disabled=!connected || !!action;
  return <article className="automation-card deck-data-row" data-kind={kind}>
    <div className="automation-card__icon" aria-hidden="true">{kind === "event" ? <svg viewBox="0 0 24 24"><path d="M4 12h4l2-7 4 14 2-7h4"/></svg> : <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/><path d="M12 8v5l3 2"/></svg>}</div>
    <div className="automation-card__copy">
      <div><strong>{item.name}</strong><span>{kind === "event" ? "Event" : "Scheduled"}</span></div>
      <p>{item.prompt || "No instruction saved."}</p>
      <small>{item.schedule} · Last {relativeAutomationTime(item.last_run)}</small>
      {item.schedule_error && <small className="automation-card__runtime">Schedule blocked · {item.schedule_error}</small>}
      <small className="automation-card__runtime" title={item.runtime?.warning || item.runtime?.graph_revision || ""}>{runtimeLabel(item)}</small>
    </div>
    <div className="automation-card__actions">
      {action?.phase==="unknown" ? <>
        <span role="status">Run unconfirmed</span>
        <Button disabled={!connected} onClick={()=>checkAutomationRun(item.id)}>Check run</Button>
        <Button onClick={()=>dismissUnknownRun(item.id)}>Allow another run…</Button>
      </> : <>
      <Button tone="quiet" disabled={disabled} onClick={() => runAutomation(item.id)}>{action?.action==="run" ? action.phase==="checking" ? "Checking…" : "Sending…" : "Run"}</Button>
      <Button tone="quiet" disabled={builderOpen || !!action} onClick={() => openAutomationBuilder(item)}>Edit</Button>
      <Button tone="quiet" className="automation-card__delete" disabled={disabled} onClick={() => removeAutomation(item.id, item.name)}>{action?.action==="remove" ? "Deleting…" : "Delete"}</Button>
      </>}
    </div>
    <div className="automation-toggle">
      <Switch
        checked={item.enabled}
        disabled={disabled}
        caption={action?.action==="update" ? "Saving…" : item.enabled ? "On" : "Off"}
        aria-label={`${item.name} ${item.enabled ? "on" : "off"}`}
        onChange={next => toggleAutomation(item.id, next)}
      />
    </div>
  </article>;
}

export function AutomationsDestination() {
  const state = useAutomationState();
  const visible = useMemo(() => state.items.filter(item => {
    if (state.filter === "all") return true;
    if (state.filter === "active") return item.enabled;
    return automationKind(item) === state.filter;
  }), [state.items, state.filter]);
  const active = state.items.filter(item => item.enabled).length;
  const recent = state.history.filter(run => Number(run.finished_at || 0) >= Date.now() / 1000 - 7 * 86400);
  const healthy = recent.length
    ? Math.round(recent.filter(run => run.status === "ok").length / recent.length * 100)
    : null;

  return <div className="automations-scroll deck-destination-scroll">
    <div className="automations-page deck-destination-page">
    {state.builderOpen && <AutomationBuilder key={state.editorGeneration} item={state.editing}/>}
    <section className="automations-console deck-instrument" aria-labelledby="automations-library-title">
      <header className="automations-console__header deck-instrument__header">
        <div className="deck-instrument__heading">
          <span className="deck-instrument__eyebrow">Task orchestration</span>
          <h2 className="deck-instrument__title" id="automations-library-title">Automation library</h2>
          <p className="deck-instrument__description">Schedules, event triggers, runtime assignment, and recent outcomes.</p>
        </div>
        <div className="automations-console__actions">
          <div className="automations-console__signals">
            <span className="automations-console__connection deck-status" data-state={state.connected ? "online" : "offline"} data-tone={state.connected ? "positive" : undefined}>
              {state.connected ? "Connected" : "Offline"}
            </span>
            <span className="automations-console__state deck-status" data-state={active ? "live" : "idle"} data-tone={active ? "live" : undefined}>
              {active ? `${active} active` : "No active tasks"}
            </span>
          </div>
          <Button
            className="automations-create"
            aria-label="New automation — schedule a prompt"
            disabled={state.builderOpen}
            onClick={() => openAutomationBuilder()}
          >
            <span className="automations-create__mark" aria-hidden="true">
              <svg viewBox="0 0 24 24"><path d="M12 5v14M5 12h14"/></svg>
            </span>
            <span className="automations-create__copy">
              <strong>New automation</strong>
              <small>Schedule a prompt</small>
            </span>
          </Button>
        </div>
      </header>
      <section className="automations-metrics deck-metric-rail" aria-label="Automation metrics">
        <article className="deck-metric">
          <span className="deck-metric__label">Active</span>
          <strong className="deck-metric__value">{active}</strong>
          <small className="deck-metric__detail">of {state.items.length} definitions</small>
        </article>
        <article className="deck-metric">
          <span className="deck-metric__label">Runs retained</span>
          <strong className="deck-metric__value">{state.historyCount}</strong>
          <small className="deck-metric__detail">local history</small>
        </article>
        <article className="deck-metric">
          <span className="deck-metric__label">Recent success rate</span>
          <strong className="deck-metric__value">{healthy === null ? "—" : `${healthy}%`}</strong>
          <small className="deck-metric__detail">{recent.length} in the past 7 days · latest {state.history.length} of {state.historyCount} runs</small>
        </article>
      </section>
      <div className="automations-grid">
        <section className="automations-list-panel deck-section">
          <div className="automations-toolbar deck-section__header">
            <div className="deck-segmented">{(["all", "active", "scheduled", "event"] as const).map(filter => <button type="button" key={filter} className={state.filter === filter ? "active" : ""} aria-pressed={state.filter === filter} onClick={() => setAutomationFilter(filter)}>{filter[0].toUpperCase() + filter.slice(1)}</button>)}</div>
            <span>{visible.length} shown</span>
          </div>
          <div className="automations-list deck-data-list">{visible.map(item => <AutomationCard key={item.id} item={item}/>)}{!visible.length && <EmptyState tone="panel" title={state.items.length ? "No matching automations" : "No automations yet"} description="Schedule a prompt to run automatically." />}</div>
        </section>
        <aside className="automations-history deck-section">
          <div className="automations-history__heading deck-section__header"><span>Recent runs</span><strong>Activity</strong></div>
          <ol className="deck-data-list">{state.history.slice(0, 12).map((run, index) => {const item = state.items.find(candidate => candidate.id === run.automation_id); return <li className="deck-data-row" data-status={run.status} key={`${run.automation_id}-${run.finished_at || index}`}><i/><div><strong>{item?.name || "Removed automation"}</strong><p>{run.summary || run.status}</p><small>{relativeAutomationTime(run.finished_at)}</small></div></li>;})}</ol>
          {!state.history.length && <EmptyState title="No runs recorded yet" />}
        </aside>
      </div>
    </section>
    </div>
  </div>;
}
