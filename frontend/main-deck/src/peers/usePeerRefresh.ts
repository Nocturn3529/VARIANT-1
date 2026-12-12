import {useEffect,useRef,useState} from "react";
import {useSurfaceDocument} from "../ui/SurfaceDocument";
import {peerRequestKey,refreshInvalidatedReceipts,requestPeer,usePeers} from "./peerStore";

export const peerInbox={operation:"inbox",direction:"all",newest:true,limit:100} as const;
export const peerList=(query:string)=>({operation:"list" as const,...(query ? {query} : {})});

export function usePeerRefresh(chatId:string,kind:"messages"|"grok",query="") {
  const state=usePeers(),owner=useSurfaceDocument();
  const [visibility,setVisibility]=useState(0);
  const applied=useRef("");
  const changed=(kind==="grok" ? state.scopes[chatId]?.grokChanged : state.scopes[chatId]?.changed) || 0;
  const pending=state.requests[peerRequestKey(chatId,kind==="grok" ? {operation:"grok:status"} : peerInbox)]?.phase==="pending";
  const directory=state.requests[peerRequestKey(chatId,peerList(query))];
  const searching=directory?.phase==="pending" && directory.request.operation==="list" && (directory.request.query || "")===query;
  const listed=useRef("");
  useEffect(()=>{
    if(kind!=="messages" || !state.connected){listed.current="";return;}
    const key=JSON.stringify([chatId,query,changed,visibility]);
    if(owner.hidden || searching || listed.current===key)return;
    const timer=setTimeout(()=>{
      listed.current=key;
      requestPeer(chatId,peerList(query));
    },120);
    return ()=>clearTimeout(timer);
  },[chatId,kind,query,state.connected,changed,visibility,owner,searching]);
  useEffect(()=>{
    const refresh=()=>setVisibility(value=>value+1);
    owner.addEventListener("visibilitychange",refresh);
    return ()=>owner.removeEventListener("visibilitychange",refresh);
  },[owner]);
  useEffect(()=>{
    if(!state.connected){applied.current="";return;}
    const key=JSON.stringify([chatId,changed,visibility]);
    if(owner.hidden || pending || applied.current===key)return;
    const timer=setTimeout(()=>{
      applied.current=key;
      if(kind==="grok")requestPeer(chatId,{operation:"grok:status"});
      else requestPeer(chatId,peerInbox);
    },120);
    return ()=>clearTimeout(timer);
  },[chatId,kind,state.connected,changed,visibility,owner,pending]);
  const scope=state.scopes[chatId];
  const inspectionView=useRef("");
  useEffect(()=>{
    if(kind!=="messages" || !state.connected || owner.hidden){inspectionView.current="";return;}
    if(pending || !scope?.invalidations || !Object.keys(scope.invalidations).length)return;
    const key=JSON.stringify([chatId,visibility]);
    const timer=setTimeout(()=>{
      const retry=inspectionView.current!==key;
      inspectionView.current=key;
      refreshInvalidatedReceipts(chatId,retry);
    },120);
    return ()=>clearTimeout(timer);
  },[chatId,kind,state.connected,owner,visibility,pending,scope?.invalidations,state.requests]);
}
