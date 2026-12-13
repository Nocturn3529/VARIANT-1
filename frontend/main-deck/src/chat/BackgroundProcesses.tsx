import {useEffect,useState} from "react";
import {Icon} from "../ui/Icon";
import {ActivityMark,type MarkState} from "../motion/ActivityMark";
import {clearProcessSelection,dismissExitedProcesses,dismissProcess,observeTerminal,processFinished,processLive,refreshExecution,selectProcess,useTerminalState,type ProcessSummary} from "../context/terminalStore";

const REFRESH_WHILE_RUNNING_MS=10_000;

export function processCounts(processes:readonly ProcessSummary[]) {
  const running=processes.filter(process=>processLive(process.state)).length;
  const finished=processes.filter(process=>processFinished(process.state)).length;
  return {running,finished,unknown:processes.length-running-finished};
}

export function processMark(process:ProcessSummary):MarkState {
  if(["starting","restarting"].includes(process.state))return "queued";
  if(processLive(process.state))return process.state==="terminating"?"idle":"live";
  if(!processFinished(process.state))return "attention";
  if(process.state==="failed" || (process.exitCode!==null && process.exitCode!==0))return "failed";
  if(["terminated","stopped","cancelled"].includes(process.state))return "stopped";
  return "done";
}
export function processStateLabel(process:ProcessSummary):string {
  if(processLive(process.state))return process.pid?`${process.state} · pid ${process.pid}`:process.state;
  if(!processFinished(process.state))return "Outcome unknown";
  return process.exitCode===null?process.state:`exited ${process.exitCode}`;
}

export function useProcessRefresh(chatId:string,processes:readonly ProcessSummary[],connected:boolean):void {
  const live=processes.some(process=>processLive(process.state));
  useEffect(()=>{if(chatId && connected)refreshExecution(chatId);},[chatId,connected]);
  useEffect(()=>{
    if(!chatId || !connected || !live)return;
    const timer=window.setInterval(()=>{if(document.visibilityState!=="hidden")refreshExecution(chatId);},REFRESH_WHILE_RUNNING_MS);
    return ()=>window.clearInterval(timer);
  },[chatId,connected,live]);
}

function ProcessOutput({chatId,process,onBack}:{chatId:string;process:ProcessSummary;onBack:()=>void}) {
  const output=useTerminalState(chatId).processOutput;
  useEffect(()=>{
    selectProcess(process.id,chatId);
    const release=observeTerminal(chatId);
    return ()=>{release();clearProcessSelection(chatId);};
  },[chatId,process.id]);
  return <div className="background-processes__detail">
    <button type="button" className="agent-team__back" onClick={onBack}><Icon name="back"/>All processes</button>
    <header><ActivityMark state={processMark(process)}/><code title={process.cwd}>{process.command || process.id}</code><small>{processStateLabel(process)}</small>
      {!processLive(process.state)?<button type="button" onClick={()=>{dismissProcess(process.id,chatId);onBack();}}>Dismiss</button>:null}</header>
    <pre aria-label={`Output of ${process.command || process.id}`}>{output || "No output yet."}</pre>
  </div>;
}

export function BackgroundProcesses({chatId,processes}:{chatId:string;processes:readonly ProcessSummary[]}) {
  const [openId,setOpenId]=useState<string|null>(null);
  const {executionError}=useTerminalState(chatId);
  if(!processes.length && !executionError)return null;
  const open=processes.find(process=>process.id===openId);
  if(open)return <section className="background-processes" aria-label="Background processes"><ProcessOutput chatId={chatId} process={open} onBack={()=>setOpenId(null)}/></section>;
  const {running,finished,unknown}=processCounts(processes);
  return <section className="background-processes" aria-label="Background processes">
    {executionError?<div role="alert">{executionError}</div>:null}
    <header><span>{running ? `${running} running` : unknown || executionError ? "" : "None running"}{unknown?`${running?" · ":""}${unknown} unknown`:""}{finished?` · ${finished} finished`:""}</span>
      {finished?<button type="button" className="background-processes__clear" onClick={()=>dismissExitedProcesses(chatId)}>Clear finished</button>:null}
      <button type="button" aria-label="Refresh background processes" onClick={()=>refreshExecution(chatId)}><Icon name="refresh"/></button></header>
    <ul>{processes.map(process=><li key={process.id}>
      <button type="button" className="background-processes__row" data-process-id={process.id} data-process-state={processMark(process)} onClick={()=>setOpenId(process.id)}
        aria-label={`Show output of ${process.command || process.id}`} title={process.cwd ? `${process.command}\n${process.cwd}` : process.command}>
        <ActivityMark state={processMark(process)}/>
        <span className="background-processes__main"><code>{process.command || process.id}</code><small>{processStateLabel(process)}</small></span>
        <Icon name="chevron" className="background-processes__go"/>
      </button>
    </li>)}</ul>
  </section>;
}
