import {peerCapabilities} from "./peerModels";

export type DeliveryReview=Readonly<{
  expected_profile_id:string;expected_review_id:string;expected_connection_epoch:number;expected_revision:number;
}>;

function review(status:Record<string,unknown>,row:Record<string,unknown>):DeliveryReview|null {
  if(status.guarded_delivery!==true || status.published!==true || row.status!=="connected" || row.delivery_mode!=="inbox"
    || row.automatic_wake_available!==false || row.preferred_delivery_mode!=="agent_context_prompt"
    || typeof status.profile_id!=="string" || !/^[a-f0-9]{32}$/.test(status.profile_id)
    || typeof row.review_id!=="string" || !/^[a-f0-9]{64}$/.test(row.review_id)
    || typeof row.connection_epoch!=="number" || !Number.isSafeInteger(row.connection_epoch) || row.connection_epoch<=0
    || typeof row.revision!=="number" || !Number.isSafeInteger(row.revision) || row.revision<0)return null;
  return {expected_profile_id:status.profile_id,expected_review_id:row.review_id,
    expected_connection_epoch:row.connection_epoch,expected_revision:row.revision};
}

export type GrokBinding=Readonly<{
  binding_id:string;request_id:string;viewer_chat_id:string;owner_chat_id:string;terminal_chat_id:string;peer_id:string;
  session_id:string;terminal_id:string;status:string;error:unknown;
  delivery_mode:string;session_activity:string;
  preferred_delivery_mode:"inbox"|"agent_context_prompt";
  automatic_wake_available:boolean;native_agent_origin:boolean;
  review?:DeliveryReview|null;
  capabilities:Record<string,unknown>;pending_permissions:readonly unknown[];
}>;
export function parseGrokBinding(value:unknown,chatId:string,bridge?:Record<string,unknown>):GrokBinding|null {
  if(!value || typeof value!=="object" || Array.isArray(value))return null;
  const row=value as Record<string,unknown>;
  if(row.viewer_chat_id!==chatId || typeof row.binding_id!=="string" || !row.binding_id)return null;
  return {binding_id:row.binding_id,request_id:String(row.request_id || ""),viewer_chat_id:chatId,owner_chat_id:typeof row.owner_chat_id==="string" ? row.owner_chat_id : "",
    ...(bridge ? {review:review(bridge,row)} : {}),
    terminal_chat_id:typeof row.terminal_chat_id==="string" ? row.terminal_chat_id : "",
    peer_id:String(row.peer_id || ""),session_id:String(row.session_id || ""),terminal_id:String(row.terminal_id || ""),
    status:typeof row.status==="string" ? row.status : "unknown",error:row.error,
    delivery_mode:typeof row.delivery_mode==="string" ? row.delivery_mode : "",session_activity:typeof row.session_activity==="string" ? row.session_activity : "unknown",
    preferred_delivery_mode:row.preferred_delivery_mode==="agent_context_prompt" ? "agent_context_prompt" : "inbox",
    automatic_wake_available:row.automatic_wake_available===true,native_agent_origin:row.native_agent_origin===true,
    capabilities:peerCapabilities(row),
    pending_permissions:Array.isArray(row.pending_permissions) ? row.pending_permissions : []};
}
export function grokBindingError(value:unknown):string {
  if(typeof value==="string")return value;
  return value && typeof value==="object" && "message" in value ? String(value.message || "") : "";
}
