import {lazy,useState} from "react";
import {createPortal} from "react-dom";
import {useSurfaceDocument} from "../ui/SurfaceDocument";
import {Icon} from "../ui/Icon";
import {LazySurface} from "../ui/LazySurface";

const PeerDialog = lazy(() => import("../deferred/destinations").then(module => ({default:module.PeerDialog})));

export function PeerControl({chatId}:{chatId:string|null}) {
  const owner=useSurfaceDocument(),[open,setOpen]=useState(false);
  return <><button type="button" className="composer-icon-button" aria-label="Peers" title="Message an independent peer" disabled={!chatId} onClick={()=>setOpen(true)}><Icon name="peers"/></button>
    {open && chatId ? createPortal(<LazySurface key={chatId} label="Peers" onDismiss={()=>setOpen(false)}><PeerDialog chatId={chatId} onClose={()=>setOpen(false)}/></LazySurface>,owner.body):null}</>;
}
