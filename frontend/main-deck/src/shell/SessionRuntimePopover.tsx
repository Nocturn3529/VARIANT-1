import {useState, type RefObject} from "react";
import {createPortal} from "react-dom";
import {shallowChatSelection, useChatSelection} from "../chatStore";
import {KernelManager, useLiveKernelInventory} from "../runtime/KernelManager";
import {AnchoredPopover} from "../ui/AnchoredPopover";
import {Icon} from "../ui/Icon";
import {Overlay, OverlayHeader} from "../ui/Overlay";

type Props = {
  anchor: RefObject<HTMLButtonElement | null>;
  sessionId: string;
  cache: number | null;
  onClose: () => void;
};

function RuntimeSummary({anchor, sessionId, cache, onClose, manage}: Props & {manage: () => void}) {
  const chat = useChatSelection(state => ({
    id: state.sessionId, title: state.title, connected: state.connected, runtime: state.runtime,
  }), shallowChatSelection);
  const inventory = useLiveKernelInventory();
  const current = !!sessionId && sessionId === chat.id;
  const live = current && chat.connected && inventory.connected;
  const runtime = current ? chat.runtime : null;
  const sample = live && inventory.observed ? inventory.items.find(item => item.chatId === sessionId) : undefined;
  const row = sample && sample.generation >= (runtime?.kernelGeneration || 0) ? sample : undefined;
  const state = row?.currentCell ? "running" : row?.state || (inventory.observed && !sample ? "absent" : runtime?.kernelState);
  const generation = row?.generation || runtime?.kernelGeneration;
  let kernel = "Awaiting status";
  if (!current) kernel = "No chat selected";
  else if (!live) kernel = "Offline";
  else if (state === "absent") kernel = "No live kernel";
  else if (state) kernel = state[0].toUpperCase() + state.slice(1).replace(/_/g, " ");
  return <AnchoredPopover anchor={anchor} id="session-runtime" className="session-runtime" label="Session runtime" width={310} onClose={onClose}>
    <header><h2>Session runtime</h2>{current && chat.title && <span title={chat.title}>{chat.title}</span>}</header>
    <dl>
      <div><dt><Icon name="layers"/>Prompt cache</dt><dd>{cache === null ? "Unreported" : cache > 0 ? "Warm" : "Cold"}</dd></div>
      {cache !== null && <div className="session-runtime__detail"><dt>Tokens reused on last request</dt><dd>{cache.toLocaleString()}</dd></div>}
      <div><dt><Icon name="kernel"/>Python kernel</dt><dd>{kernel}</dd></div>
      {live && state && state !== "absent" && !!generation && <div className="session-runtime__detail"><dt>Generation</dt><dd>{generation}</dd></div>}
      {row?.currentCell?.label && <div className="session-runtime__detail"><dt>Running cell</dt><dd title={row.currentCell.label}>{row.currentCell.label}</dd></div>}
      {!!row?.queuedCells && <div className="session-runtime__detail"><dt>Queued cells</dt><dd>{row.queuedCells}</dd></div>}
    </dl>
    <button type="button" className="session-runtime__manage" onClick={manage}>Manage kernels<Icon name="chevron"/></button>
  </AnchoredPopover>;
}

export default function SessionRuntimePopover(props: Props) {
  const [managing, setManaging] = useState(false);
  if (!managing) return <RuntimeSummary {...props} manage={() => setManaging(true)}/>;
  const close = () => {
    props.onClose();
    props.anchor.current?.focus();
  };
  return createPortal(<Overlay labelledBy="kernel-manager-title" className="kernel-manager" onClose={close}>
    <OverlayHeader title="Kernel manager" id="kernel-manager-title" onClose={close}/>
    <KernelManager/>
  </Overlay>, props.anchor.current?.ownerDocument.body || document.body);
}
