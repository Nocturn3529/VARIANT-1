import {useLayoutEffect, useRef, useState, type ReactNode} from "react";
import {Icon, type IconName} from "../ui/Icon";

type NoticeProps = {
  icon: IconName;
  title: string;
  detail?: string;
  foldDetail?: boolean;
  tone?: "neutral" | "warning" | "error";
  className?: string;
  label?: string;
  id?: string;
  dismissLabel?: string;
  onDismiss?: () => void;
  children?: ReactNode;
};

// Keep short receipts on one line. Longer diagnostics can be read in place
// without a hover, a modal or a second visit to Settings.
export function ChatNotice({icon, title, detail, foldDetail, tone = "neutral", className = "", label, id,
  dismissLabel, onDismiss, children}: NoticeProps) {
  const copy = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false);
  const [clipped, setClipped] = useState(false);
  const [hidden, setHidden] = useState(false);
  useLayoutEffect(() => {
    const node = copy.current;
    if (!node || expanded) return;
    const measure = () => setClipped(node.scrollWidth > node.clientWidth);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [expanded, title, detail, hidden]);
  if (hidden) return null;
  return <div className={`chat-notice ${className}`} data-tone={tone} data-expanded={expanded || undefined}
    role="group" aria-label={label || title}>
    <Icon name={icon}/>
    <div className="chat-notice__copy" id={id} ref={copy} role={tone === "error" ? "alert" : "status"}>
      <strong>{title}</strong>{detail && <span hidden={foldDetail && !expanded}> {detail}</span>}
    </div>
    {(clipped || (foldDetail && detail)) && <button type="button" className="chat-notice__icon" aria-expanded={expanded}
      aria-label={expanded ? "Collapse details" : "Show details"} onClick={() => setExpanded(!expanded)}>
      <Icon name={expanded ? "up" : "down"}/>
    </button>}
    {children && <div className="chat-notice__actions">{children}</div>}
    {dismissLabel && <button type="button" className="chat-notice__icon" aria-label={dismissLabel} title="Dismiss"
      onClick={onDismiss || (() => setHidden(true))}><Icon name="close"/></button>}
  </div>;
}
