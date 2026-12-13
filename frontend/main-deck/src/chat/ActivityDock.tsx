import {lazy, useEffect, useId, useState} from "react";
import {createPortal} from "react-dom";
import {useChatSelection, shallowChatSelection} from "../chatStore";
import {useTerminalState} from "../context/terminalStore";
import {Icon} from "../ui/Icon";
import {Overlay} from "../ui/Overlay";
import {ActivityMark, type MarkState} from "../motion/ActivityMark";
import {LazySurface} from "../ui/LazySurface";
import {InputQueuePanel} from "./InputQueuePanel";
import {BackgroundProcesses, processCounts, processMark, useProcessRefresh} from "./BackgroundProcesses";
import {queueAdmissionPending} from "./inputQueue";
import {closeTeamAgent} from "./agentTeam";

const AgentTeamPanel = lazy(() => import("../deferred/destinations").then(module => ({default: module.AgentTeamPanel})));

type Section = "agents" | "queue" | "processes";
type Chip = {section: Section; title: string; mark: MarkState; text: string; label: string};

const openByChat = new Map<string, Section | null>();
const plural = (count: number, one: string, many = `${one}s`) => `${count} ${count === 1 ? one : many}`;

export function ActivityDock({queueTarget}: {queueTarget?: HTMLElement | null}) {
  const {sessionId, connected, agentTeam: team, inputQueue: queue} = useChatSelection(state => ({
    sessionId: state.sessionId, connected: state.connected, agentTeam: state.agentTeam, inputQueue: state.inputQueue,
  }), shallowChatSelection);
  const chatId = sessionId || "";
  const {processes, executionError} = useTerminalState(chatId || undefined);
  useProcessRefresh(chatId, processes, connected);
  const [open, setOpenState] = useState<Section | null>(() => openByChat.get(chatId) ?? null);
  useEffect(() => { setOpenState(openByChat.get(chatId) ?? null); }, [chatId]);
  const setOpen = (next: Section | null) => {
    openByChat.set(chatId, next); setOpenState(next);
    if (next !== "agents" && team.selectedId) closeTeamAgent();
  };
  const titleId = useId();

  const chips: Chip[] = [];
  if (team.agents.length || team.error) {
    const working = team.active, blocked = team.blocked;
    chips.push({section: "agents", title: "Agents", mark: team.error ? "failed" : blocked ? "attention" : working ? "live" : "done",
      text: plural(working || team.agents.length, "agent"),
      label: `Subagents: ${working} working${blocked ? `, ${blocked} blocked` : ""}, ${team.agents.length} total`});
  }
  const items = queue.snapshot?.items || [];
  if (items.length || queue.action || queue.error || queueAdmissionPending()) {
    const parked = items.filter(item => item.state === "parked").length;
    chips.push({section: "queue", title: parked ? "Saved messages" : "Queued", mark: parked || queue.error ? "attention" : "queued",
      text: parked === items.length && parked ? `${parked} waiting` : parked ? `${items.length-parked} queued · ${parked} waiting` : `${items.length} queued`,
      label: `Queued messages: ${items.length}${parked ? `, ${parked} waiting for you` : ""}`});
  }
  if (processes.length || executionError) {
    const {running, unknown} = processCounts(processes);
    const failed = processes.some(process => processMark(process) === "failed");
    chips.push({section: "processes", title: "Processes", mark: executionError || unknown ? "attention" : running ? "live" : failed ? "failed" : "done",
      text: executionError ? "Refresh failed" : unknown && !running ? `${unknown} unknown` : plural(running || processes.length, "process", "processes"),
      label: executionError ? "Background process refresh failed" : `Background processes: ${running} running of ${processes.length}${unknown ? `, ${unknown} unknown` : ""}`});
  }

  if (!chips.length) return null;
  const present = new Set(chips.map(chip => chip.section));
  const shown = open && present.has(open) ? open : null;
  const inline = queueTarget && chips.find(chip => chip.section === "queue");
  const others = chips.filter(chip => chip !== inline);
  const control = (chip: Chip) => <button key={chip.section} type="button" className="activity-chip" data-section={chip.section} data-mark={chip.mark}
    aria-haspopup="dialog" aria-expanded={shown === chip.section} aria-label={chip.label}
    onClick={() => setOpen(shown === chip.section ? null : chip.section)}>
    {chip === inline ? <Icon name="queue"/> : <ActivityMark state={chip.mark}/>}
    <span key={chip.text} className="activity-chip__text">{chip.text}</span>
  </button>;
  return <div className="activity-dock">
    {inline && createPortal(control(inline), queueTarget)}
    {others.length > 0 && <div className="activity-dock__bar" role="toolbar" aria-label="Activity">
      {others.map(control)}
    </div>}
    <Overlay open={!!shown} onClose={() => setOpen(null)} labelledBy={titleId} className="activity-overlay">
      <header className="activity-overlay__header">
        <h1 id={titleId} className="activity-overlay__title">{chips.find(chip => chip.section === shown)?.title || "Activity"}</h1>
        {chips.length > 1 ? <nav className="activity-overlay__tabs" aria-label="Activity sections">
          {chips.map(chip => <button key={chip.section} type="button" aria-current={shown === chip.section ? "true" : undefined} onClick={() => setOpen(chip.section)}>
            <ActivityMark state={chip.mark}/>{chip.title}
          </button>)}
        </nav> : null}
        <button type="button" className="activity-overlay__close" aria-label="Close activity" onClick={() => setOpen(null)}><Icon name="close"/></button>
      </header>
      <div className="activity-overlay__body">
        {shown === "agents" && <LazySurface label="Agents"><AgentTeamPanel/></LazySurface>}
        <div hidden={shown !== "queue"}><InputQueuePanel/></div>
        <div hidden={shown !== "processes"}>{shown === "processes" ? <BackgroundProcesses chatId={chatId} processes={processes}/> : null}</div>
      </div>
    </Overlay>
  </div>;
}
