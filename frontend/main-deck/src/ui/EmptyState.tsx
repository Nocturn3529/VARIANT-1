import type {ReactNode} from "react";

export type EmptyStateProps = {
  title: string;
  description?: ReactNode;
  action?: ReactNode;
  tone?: "panel" | "inline";
  hidden?: boolean;
  id?: string;
  className?: string;
};

export function EmptyState({
  title,
  description,
  action,
  tone = "inline",
  hidden,
  id,
  className,
}: EmptyStateProps) {
  return <div
    className={["deck-empty", `deck-empty--${tone}`, className].filter(Boolean).join(" ")}
    id={id}
    hidden={hidden}
    role="status"
  >
    <strong className="deck-empty__title">{title}</strong>
    {description ? <p className="deck-empty__description">{description}</p> : null}
    {action ? <div className="deck-empty__action">{action}</div> : null}
  </div>;
}
