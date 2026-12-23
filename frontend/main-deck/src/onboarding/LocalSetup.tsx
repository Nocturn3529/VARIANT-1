import {useEffect, useState} from "react";
import {openUserModelFolder} from "../generalStore";
import {activeEngineJob} from "../localEngine";
import {modelBytes} from "../LocalModelLibrary";
import {getLocalModels, modelJobFinished, modelMutationPending, refreshLocalModels, requestLocalModels,
  useLocalModels, type InstalledModel, type ModelVariant} from "../localModelsStore";
import {useModelSetup} from "../state/modelSetup";
import {send, usePlatformState} from "../store";
import type {InferencePlatform} from "../types";
import {Icon} from "../ui/Icon";
import {ConfirmModel} from "./ConfirmModel";
import {Back, Choice, deviceName, SetupIcon, Step, type PathProps} from "./Step";

type Download = {repo: string; revision: string; label: string; paths: string[]; bytes: number};

function matches(row: InstalledModel, download: Download) {
  return row.source?.repo === download.repo && row.source.revision === download.revision
    && row.source.paths?.length === download.paths.length
    && download.paths.every(path => row.source?.paths?.includes(path));
}

function installedName(row: InstalledModel) {
  return row.name.split(/[\\/]/).pop() || row.name;
}

function valid(variant: ModelVariant) {
  return variant.complete && variant.bytes > 0 && !!variant.paths.length;
}

export function LocalSetup({back, finish}: PathProps) {
  const {open} = useModelSetup();
  const state = useLocalModels();
  const {connected, snapshot, results, files, pending, errors} = state;
  const platform = usePlatformState().config.inference_platform as Partial<InferencePlatform> | undefined;
  const runtime = platform?.local_runtime;
  const install = activeEngineJob(platform?.install_jobs);
  const latest = platform?.install_jobs?.find(job => job.runtime_id === "llamacpp");
  const [engineRequest, setEngineRequest] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [searched, setSearched] = useState(false);
  const [repo, setRepo] = useState("");
  const [selection, select] = useState("");
  const [projector, setProjector] = useState("");
  const [download, setDownload] = useState<Download | null>(null);
  const [request, setRequest] = useState("");
  const [error, setError] = useState("");
  const installed = snapshot?.installed || [];
  const selected = installed.find(row => row.id === selection);
  const candidate = download && installed.find(row => matches(row, download));
  const job = request ? snapshot?.jobs.find(item => item.request_id === request) : undefined;
  const busy = modelMutationPending(state);
  const can = (operation: string) => connected && snapshot?.supported_actions.includes(operation);
  const [reviewInstalled, setReviewInstalled] = useState(false);
  const [confirm, setConfirm] = useState<InstalledModel | null>(null);
  const memory = Number(snapshot?.hardware.ram_total_mb || 0);
  const memoryLabel = memory > 0 ? Math.round(memory / 1024) + " GB memory" : "";
  const waitingForEngine = engineRequest !== null || !!install;
  const verifyJob = !!request && !errors.download && !job && !pending.download && !candidate;
  const working = !!job && !modelJobFinished(job.status);

  useEffect(() => {
    if (!open || !connected) return;
    refreshLocalModels();
    send({type: "inference:platform:get"});
  }, [open, connected]);
  useEffect(() => {
    if (!open || !connected || !snapshot?.jobs.some(row => !modelJobFinished(row.status))) return;
    const timer = window.setInterval(refreshLocalModels, 1250);
    return () => window.clearInterval(timer);
  }, [open, connected, snapshot]);

  useEffect(() => {
    if (engineRequest === null) return;
    if (!connected || runtime?.installed || (latest && latest.id !== engineRequest)) {
      setEngineRequest(null);
      return;
    }
    const timer = window.setTimeout(() => {
      setEngineRequest(null);
      setError("No installation response. Refresh the engine status before trying again.");
    }, 20000);
    return () => window.clearTimeout(timer);
  }, [engineRequest, latest?.id, runtime?.installed, connected]);

  function installEngine() {
    setError("");
    setEngineRequest(latest?.id || "");
    if (!send({type: "inference:install", request_id: crypto.randomUUID(), runtime_id: "llamacpp", target_id: "managed-binary:llamacpp",
      operation: "install", backend: "auto"})) {
      setError("The engine request could not be sent.");
      setEngineRequest(null);
    }
  }

  function startDownload() {
    if (!download || busy) return;
    const {repo, revision, paths} = download;
    if (requestLocalModels("download", {repo, revision, paths})) {
      setError("");
      setRequest(getLocalModels().pending.download || "");
    } else setError("Could not start this download. Refresh the library and try again.");
  }

  const category = <><SetupIcon name="desktop"/>On {deviceName()}</>;
  const notice = !connected ? "Reconnect to continue." : errors.get || snapshot?.warning || "";
  const refresh = <button type="button" className="setup-plain" disabled={!connected || !!pending.get} onClick={() => {
    refreshLocalModels(); send({type: "inference:platform:get"});
  }}><Icon name="refresh"/>Refresh</button>;

  if (confirm) return <ConfirmModel choice={{mode: "local", provider: "local", model: confirm.path, label: installedName(confirm)}}
    back={() => { select(confirm.id); setConfirm(null); setDownload(null); setRequest(""); setReviewInstalled(false); setRepo(""); setSearched(false); }} finish={finish}/>;

  if (download || (reviewInstalled && selected)) {
    const ready = runtime?.installed && !waitingForEngine;
    const model = download ? candidate : selected;
    const failed = !!request && (errors.download || job?.error);
    const progress = !!pending.download || working || waitingForEngine;
    const title = waitingForEngine ? "Installing llama.cpp…" : working || pending.download ? "Downloading…"
      : model && ready ? "Files ready" : model ? "Install local engine" : "Review download";
    const problem = error || failed || errors.cancel || (!ready && latest?.status === "error" && latest.error)
      || (job?.status === "done" && !candidate ? "Refresh the library to find the downloaded model." : "");
    return <Step page={progress ? "progress" : "review"} category={<><SetupIcon name="download"/>Local setup</>}
      title={title} description={!ready ? "You need llama.cpp to run local models."
        : model ? "Your files are ready. Confirm before loading the model." : "The model files will download from Hugging Face."}>
      <div className="setup-fact"><span>{download?.label || (model && installedName(model))}</span>
        <strong>{model ? "Installed" : modelBytes(download?.bytes || 0)}</strong></div>
      <div className="setup-fact"><span>llama.cpp engine</span>
        <strong>{!runtime ? "Checking…" : runtime.installed ? "Installed" : runtime.supported ? "Required" : "Unavailable"}</strong></div>
      {install && <div role="status"><progress max="100" value={install.progress}/>{install.step || "Installing llama.cpp"}</div>}
      {working && job && <div role="status"><progress aria-label="Model download" max={job.total_bytes} value={job.done_bytes}/>
        {job.phase} · {job.done_bytes > 0 ? modelBytes(job.done_bytes) : "0 MB"} of {modelBytes(job.total_bytes)}</div>}
      {notice && <p role="status">{notice}</p>}
      {problem && <p role="alert">{problem}</p>}
      {verifyJob && <p role="status">{pending.get ? "Checking download…" : "Refresh the library to check the download status."}</p>}
      <footer>
        {install ? <button type="button" className="setup-plain" onClick={() => send({type: "inference:install:cancel", request_id: crypto.randomUUID(), id: install.id})}>Cancel installation</button>
          : working && job ? <button type="button" className="setup-plain" disabled={busy || !can("cancel")}
            onClick={() => requestLocalModels("cancel", {job_id: job.id})}>Cancel download</button>
          : <Back disabled={busy || waitingForEngine} onClick={() => {
            setDownload(null); setError(""); setRequest(""); setReviewInstalled(false);
          }}/>}
        {progress || verifyJob || !connected || errors.get || job?.status === "done" && !candidate || !runtime ? refresh
          : !ready ? <button type="button" className="setup-primary" disabled={!connected || !runtime.supported} onClick={installEngine}>Install llama.cpp</button>
          : model ? <button type="button" className="setup-primary" onClick={() => setConfirm(model)}>Continue<Icon name="forward"/></button>
          : <button type="button" className="setup-primary" disabled={busy || !can("download")} onClick={startDownload}>
            <SetupIcon name="download"/>Download {modelBytes(download?.bytes || 0)}</button>}
      </footer>
    </Step>;
  }

  if (repo) {
    const variants = files?.repo === repo ? files.variants : [];
    const primary = variants.filter(item => !item.projector)
      .sort((a, b) => Number(valid(b)) - Number(valid(a)) || a.bytes - b.bytes);
    const chosen = primary.find(row => row.paths[0] === selection) || primary.find(valid);
    const vision = variants.filter(item => item.projector && valid(item));
    const extra = vision.find(item => item.paths[0] === projector);
    const total = (chosen?.bytes || 0) + (extra?.bytes || 0);
    function review() {
      if (!files || !chosen || !valid(chosen)) return;
      setDownload({repo: files.repo, revision: files.revision, label: chosen.label,
        bytes: total, paths: [...chosen.paths, ...(extra?.paths || [])]});
    }
    return <Step page="files" category={category} title="Choose model files" description={repo}>
      {chosen && <>
        <div className="setup-file-info">
          <span><SetupIcon name="download"/><strong>{modelBytes(total)}</strong> total download</span>
          {memoryLabel && <span><Icon name="kernel"/>{memoryLabel}</span>}
        </div>
        <p className="setup-file-tip">Smaller files usually need less memory. Leave room for chat history and other apps.</p>
      </>}
      {pending.files ? <p role="status">Loading available files…</p> : errors.files ? <p role="alert">{errors.files}</p> :
        <div className="setup-catalog">
          {primary.map(row => <Choice key={row.paths[0]} title={row.label} checked={row === chosen} disabled={!valid(row)}
            onChange={() => select(row.paths[0])} detail={modelBytes(row.bytes)}
            description={!row.complete ? "Missing parts" : row.paths.length > 1 ? row.paths.length + " parts included" : ""}/>)}
          {!primary.length && <p role="status">No downloadable GGUF files.</p>}
        </div>}
      {!!vision.length && <label className="setup-projector">Vision projector<select value={projector} onChange={event => setProjector(event.target.value)}>
        <option value="">None</option>{vision.map(row => <option value={row.paths[0]} key={row.paths[0]}>{row.label} · {modelBytes(row.bytes)}</option>)}
      </select></label>}
      <footer><Back onClick={() => { setRepo(""); select(""); }}/>
        <button type="button" className="setup-primary" disabled={!chosen || !can("download")} onClick={review}>Review download<Icon name="forward"/></button>
      </footer>
    </Step>;
  }

  return <Step page="local" category={category} title="Choose a local model" description="Use a GGUF file you already have or find a model on Hugging Face.">
    {memoryLabel && <p className="setup-hint"><Icon name="kernel"/>{memoryLabel}</p>}
    <form onSubmit={event => {
      event.preventDefault();
      if (requestLocalModels("search", {query: query.trim(), limit: 20})) {setSearched(true); select("");}
    }}>
      <input type="search" aria-label="Search Hugging Face models" placeholder="Model name or publisher" value={query}
        onChange={event => { setQuery(event.target.value); setSearched(false); }}/>
      <button className="setup-secondary" disabled={!!pending.search || !can("search")}>{pending.search ? "Searching…" : query.trim() ? "Search" : "Browse"}</button>
    </form>
    {notice && <p role="status">{notice}</p>}
    {searched && errors.search && <p role="alert">{errors.search}</p>}
    <div className="setup-catalog">
      {searched ? <>
        {results.map(result => <button key={result.repo} type="button" className="setup-row" disabled={!can("files") || !!pending.files}
          onClick={() => {if (requestLocalModels("files", {repo: result.repo})) {setRepo(result.repo); setProjector("");}}}>
          <span><strong>{result.repo}</strong><small>{result.gated ? "Access approval required" : "Choose a file to see its size"}</small></span>
          <Icon name="chevron"/>
        </button>)}
        {!pending.search && !results.length && !errors.search && <p role="status">No models found.</p>}
      </> : <>
        {installed.map(row => <Choice key={row.id} title={installedName(row)} description={row.vision ? "Installed · Vision" : "Installed"}
          detail={modelBytes(Number(row.size_bytes || 0))} checked={row.id === selection} onChange={() => select(row.id)}/>)}
        {!installed.length && <p role="status">{!snapshot && !errors.get ? "Checking installed models…" : "No models installed. Browse to see available downloads."}</p>}
      </>}
    </div>
    <footer><Back onClick={back}/>
      {!searched && window.variant1Deck?.openAppPath && <button type="button" className="setup-plain"
        onClick={() => void openUserModelFolder()}>Open models folder<Icon name="popout"/></button>}
      {searched ? <button className="setup-plain" type="button" onClick={() => setSearched(false)}>Installed models</button>
        : selected ? <button type="button" className="setup-primary" disabled={!connected || busy}
          onClick={() => runtime?.installed ? setConfirm(selected) : setReviewInstalled(true)}>Use installed model<Icon name="forward"/></button> : refresh}
    </footer>
  </Step>;
}
