import {Component, Suspense, useId, type ReactNode} from "react";
import {Overlay, OverlayHeader} from "./Overlay";

type Props = {
  children: ReactNode;
  label: string;
  fallback?: ReactNode;
  onDismiss?: () => void;
};

function SurfaceFailure({label,onDismiss}:{label:string;onDismiss?:()=>void}) {
  const title=useId();
  const message=<p role="alert" className="deck-overlay__loading">
    Could not open {label}. Save your work before restarting VARIANT-1.
  </p>;
  if(!onDismiss)return message;
  return <Overlay labelledBy={title} onClose={onDismiss}>
    <OverlayHeader title={label} id={title} onClose={onDismiss}/>
    {message}
  </Overlay>;
}

// An optional pane may fail to load after an update. Leave the conversation
// and unsaved editor contents mounted, even if importing the chunk rejects.
export class LazySurface extends Component<Props> {
  state = {failed: false};

  static getDerivedStateFromError() {
    return {failed: true};
  }

  render() {
    const {children, label, fallback, onDismiss} = this.props;
    if (this.state.failed)return <SurfaceFailure label={label} onDismiss={onDismiss}/>;
    return <Suspense fallback={fallback === undefined
      ? <div className="deck-lazy-surface" role="status" aria-live="polite">
          <span>Loading</span>
          <strong>{label}</strong>
        </div>
      : fallback}>
      {children}
    </Suspense>;
  }
}
