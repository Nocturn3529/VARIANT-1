import {useEffect,useRef,useState} from "react";
import {createPortal} from "react-dom";
import {createExternalStore} from "../state/createModuleStore";
import {closePane, getWorkbenchState, noteActiveGroup} from "./workbenchStore";
import {findGroupOfPane} from "./layoutModel";
import {primaryShortcut} from "../ui/keyboardShortcuts";
import {openPalette} from "../state/paletteStore";
import {getAppState, navigateTo} from "../state/appStore";

const slots=new Map<string,HTMLElement>();
const revision=createExternalStore(0);
export function ChatViewPane({chatId}:{chatId:string;title:string}) {
  const element=useRef<HTMLDivElement>(null);
  useEffect(()=>{
    if(!element.current)return;const slot=element.current;slots.set(chatId,slot);revision.replaceState(revision.getState()+1);
    return()=>{if(slots.get(chatId)===slot)slots.delete(chatId);revision.replaceState(revision.getState()+1);};
  },[chatId]);
  return <div ref={element} className="workbench-chat-slot" data-chat-view-id={chatId}/>;
}

export function PersistentChatViews({views,dragging}:{views:readonly {id:string;title:string}[];dragging:boolean}) {
  const version=revision.useStore();
  const [rects,setRects]=useState<Record<string,{left:number;top:number;width:number;height:number}>>({});
  useEffect(()=>{
    let frame=0;
    const measure=()=>{
      frame=0;const next:typeof rects={};
      for(const [id,slot] of slots){const rect=slot.getBoundingClientRect();if(slot.isConnected&&rect.width>2&&rect.height>2)next[id]={left:rect.left,top:rect.top,width:rect.width,height:rect.height};}
      setRects(previous=>JSON.stringify(previous)===JSON.stringify(next)?previous:next);
    };
    const schedule=()=>{if(!frame)frame=requestAnimationFrame(measure);};
    const resize=new ResizeObserver(schedule);for(const slot of slots.values())resize.observe(slot);
    const mutation=new MutationObserver(schedule);mutation.observe(document.body,{attributes:true,subtree:true,attributeFilter:["style","class","hidden"]});
    window.addEventListener("resize",schedule);window.addEventListener("scroll",schedule,true);measure();
    return()=>{cancelAnimationFrame(frame);resize.disconnect();mutation.disconnect();window.removeEventListener("resize",schedule);window.removeEventListener("scroll",schedule,true);};
  },[version]);
  return createPortal(<>{views.map(view=><iframe key={view.id} data-chat-id={view.id} className="workbench-chat-frame" title={`Chat: ${view.title}`}
    style={rects[view.id] ? {...rects[view.id],visibility:"visible",pointerEvents:dragging?"none":"auto"} : {visibility:"hidden",pointerEvents:"none"}}
    src={`variant1://app/frontend/main-deck/index.html?detached_chat=${encodeURIComponent(view.id)}&docked=1`}
    onLoad={event=>{
      try {const child=event.currentTarget.contentWindow;if(!child||child.location.origin!==location.origin)return;
        const focusChat = () => {
          if (getAppState().runtimeOpen) navigateTo("chat");
          const group = findGroupOfPane(getWorkbenchState().layout, `chatview:${view.id}`);
          if (group) noteActiveGroup(group.id);
        };
        child.addEventListener("focus", focusChat);
        child.document.addEventListener("pointerdown", focusChat, true);
        child.document.addEventListener("keydown",e=>{if(primaryShortcut(e)&&!e.shiftKey&&["k","w"].includes(e.key.toLowerCase())){e.preventDefault();e.stopPropagation();if(e.key.toLowerCase()==="w")closePane(`chatview:${view.id}`);else openPalette();}},true);
      }catch{ }
    }} allow="microphone"/>)}</>,document.body);
}
