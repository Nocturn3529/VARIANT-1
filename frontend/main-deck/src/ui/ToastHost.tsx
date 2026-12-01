import {useEffect, useState} from "react";
import {useToastState} from "../state/toastStore";
import {useNativeWindows} from "../workbench/nativeWindowStore";

/** Operation receipts retain their surface; ordinary background notices stay in Chat. */
export function ToastHost({surface = "main"}: {surface?: string}) {
  const toast = useToastState();
  const windows = useNativeWindows();
  const destination = toast.surface !== "main" && windows[toast.surface]?.phase === "ready" ? toast.surface : "main";
  const visible = toast.visible && destination === surface;
  // Keep the last non-empty receipt during the CSS fade-out so the pill never collapses empty.
  const [renderedMessage, setRenderedMessage] = useState(visible ? toast.message : "");
  useEffect(() => {
    if (visible && toast.message) setRenderedMessage(toast.message);
  }, [visible, toast.message]);
  return <div className={`toast${visible ? " visible" : ""}`} id={surface === "main" ? "toast" : undefined}
    role="status" aria-live="polite" aria-atomic="true" aria-hidden={!visible || undefined}>
    {visible ? toast.message : renderedMessage}
  </div>;
}
