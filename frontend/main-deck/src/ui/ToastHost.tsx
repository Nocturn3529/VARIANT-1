import {createPortal} from "react-dom";
import {useSurfaceDocument} from "./SurfaceDocument";
import {useEffect, useLayoutEffect, useState} from "react";
import {useToastState} from "../state/toastStore";
import {useNativeWindows} from "../workbench/nativeWindowStore";

export function ToastHost({surface = "main"}: {surface?: string}) {
  const toast = useToastState();
  const windows = useNativeWindows();
  const destination = toast.surface !== "main" && windows[toast.surface]?.phase === "ready" ? toast.surface : "main";
  const visible = toast.visible && destination === surface;
  const owner = useSurfaceDocument();
  const [modal, setModal] = useState<HTMLDialogElement | null>(null);
  // A native modal makes every sibling inert, regardless of z-index. Follow
  // the focused dialog, including confirmations stacked above Settings.
  useLayoutEffect(() => {
    if (!visible) { setModal(null); return; }
    const target = () => setModal(owner.activeElement?.closest<HTMLDialogElement>("dialog[open]")
      ?? Array.from(owner.querySelectorAll<HTMLDialogElement>("dialog[open]")).at(-1) ?? null);
    target();
    owner.addEventListener("focusin", target);
    owner.addEventListener("toggle", target, true);
    owner.addEventListener("close", target, true);
    return () => {
      owner.removeEventListener("focusin", target);
      owner.removeEventListener("toggle", target, true);
      owner.removeEventListener("close", target, true);
    };
  }, [owner, visible]);
  // Keep the last non-empty receipt during the CSS fade-out so the pill never collapses empty.
  const [renderedMessage, setRenderedMessage] = useState(visible ? toast.message : "");
  useEffect(() => {
    if (visible && toast.message) setRenderedMessage(toast.message);
  }, [visible, toast.message]);
  const receipt = <div className={`toast${visible ? " visible" : ""}`} id={surface === "main" ? "toast" : undefined}
    role="status" aria-live="polite" aria-atomic="true" aria-hidden={!visible || undefined}>
    {visible ? toast.message : renderedMessage}
  </div>;
  return modal?.open && modal.ownerDocument === owner ? createPortal(receipt, modal) : receipt;
}
