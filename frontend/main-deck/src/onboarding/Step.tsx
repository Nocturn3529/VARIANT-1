import {useEffect, useRef, type ReactNode} from "react";
import {useModelSetup} from "../state/modelSetup";
import {Icon} from "../ui/Icon";

const paths = {
  desktop: "M3 4h18v12H3zM12 16v4m-4 0h8",
  cloud: "M7 18a5 5 0 0 1-.8-9.9 6.3 6.3 0 0 1 12.1 1.8A4.1 4.1 0 0 1 18 18Z",
  account: "M5 20v-1a6 5 0 0 1 6-5h2a6 5 0 0 1 6 5v1M12 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8Z",
  key: "M14 4a6 6 0 1 1-4 10l-6 6H2v-3l6-6a6 6 0 0 1 6-7ZM16 8h.1",
  download: "M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4",
};

export function SetupIcon({name}: {name: keyof typeof paths}) {
  return <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5"
    strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d={paths[name]}/></svg>;
}

export function deviceName() {
  return navigator.platform.startsWith("Mac") ? "this Mac" : "this computer";
}

type Props = {
  page: "welcome" | "local" | "files" | "review" | "progress" | "providers" | "account" | "models" | "confirm";
  title: ReactNode;
  description?: ReactNode;
  category?: ReactNode;
  art?: ReactNode;
  children: ReactNode;
};

export function Step({page, title, description, category, art, children}: Props) {
  const {open} = useModelSetup();
  const panel = useRef<HTMLElement>(null);
  useEffect(() => {
    if (!open) return;
    const node = panel.current;
    node?.scrollTo?.(0, 0);
    node?.querySelector<HTMLElement>("h2")?.focus({preventScroll: true});
  }, [page, open]);
  return <section ref={panel} className="setup-step" data-page={page}>
    {art}
    <div className="setup-step__body">
      <header>
        {category && <div className="setup-category">{category}</div>}
        <h2 id="setup-title" tabIndex={-1}>{title}</h2>
        {description && <p>{description}</p>}
      </header>
      {children}
    </div>
  </section>;
}

export function Back({onClick, disabled}: {onClick: () => void; disabled?: boolean}) {
  return <button className="setup-plain" type="button" disabled={disabled} onClick={onClick}><Icon name="back"/>Back</button>;
}

export function Choice({title, description, checked, onChange, disabled, detail}: {
  title: string; description?: string; checked: boolean; onChange: () => void; disabled?: boolean; detail?: string;
}) {
  return <label className="setup-row">
    <input type="radio" name="setup-model" checked={checked} disabled={disabled} onChange={onChange}/>
    <span><strong>{title}</strong>{description && <small>{description}</small>}</span>
    {detail && <em>{detail}</em>}
  </label>;
}

export type PathProps = {back: () => void; later: () => void; finish: () => void};
