import {lazy,useState} from "react";
import {createPortal} from "react-dom";
import {useSurfaceDocument} from "../ui/SurfaceDocument";
import {Icon} from "../ui/Icon";
import {LazySurface} from "../ui/LazySurface";
import {usePeers} from "./peerStore";

const ConnectorDialog = lazy(() => import("../deferred/destinations").then(module => ({default:module.ConnectorDialog})));

export function ConnectorControl({chatId,terminalId}:{chatId:string;terminalId?:string}) {
  const owner=useSurfaceDocument(),[open,setOpen]=useState(false),state=usePeers();
  const peer=terminalId ? Object.values(state.peers).find(item=>item.kind==="external_harness" && item.terminal_id===terminalId) : undefined;
  return <><button type="button" title={peer ? `${peer.display_name} · ${peer.status}` : "Terminal agent connections"} disabled={!chatId} onClick={()=>setOpen(true)}><Icon name="peers"/><span className="deck-sr-only">Connectors</span></button>
    {open ? createPortal(<LazySurface key={chatId} label="Agent connectors" onDismiss={()=>setOpen(false)}><ConnectorDialog chatId={chatId} onClose={()=>setOpen(false)}/></LazySurface>,owner.body):null}</>;
}
