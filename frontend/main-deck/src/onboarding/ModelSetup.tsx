import {useEffect, useRef, useState} from "react";
import {useDesktopStatus} from "../desktopStore";
import {useGeneralState} from "../generalStore";
import {WelcomeGarden} from "../motion/WelcomeGarden";
import {useSessionContextState} from "../sessionContextStore";
import {useAppState} from "../state/appStore";
import {pauseModelSetup, setModelSetup, useModelSetup} from "../state/modelSetup";
import {useSessionState} from "../state/sessionStore";
import {usePlatformState} from "../store";
import type {ConfigState} from "../types";
import {Icon} from "../ui/Icon";
import {Overlay} from "../ui/Overlay";
import {focusMainComposer} from "../ui/SurfaceDocument";
import {CloudSetup} from "./CloudSetup";
import {LocalSetup} from "./LocalSetup";
import {deviceName, SetupIcon, Step} from "./Step";

const preference = "variant1.model-setup.v1";

function readPreference() {
  try { return window.localStorage.getItem(preference); }
  catch { return "later"; }
}
function remember(value: "later" | "done") {
  try { window.localStorage.setItem(preference, value); }
  catch { /* This window still remembers the choice. */ }
}

function hasAccount(config: ConfigState) {
  // Optional local desktop services appear as configured even on a clean install.
  return config.providers?.some(provider => provider.api_key_configured || provider.credential_count > 0
    || (provider.configured && provider.auth_style !== "optional" && !provider.auth_methods?.includes("external")) || provider.custom)
    || config.custom_endpoints?.length || config.oauth?.openai_codex || config.oauth?.xai
    || Object.values(config.credentials_by_provider || {}).some(keys => keys.length)
    || Object.values(config.oauth_by_provider || {}).some(account => account.connected || account.stored);
}

export function ModelSetup() {
  const {config, connected, configLoaded} = usePlatformState();
  const {modelsLoaded, model, modelsSwitching} = useGeneralState();
  const desktop = useDesktopStatus();
  const sessions = useSessionState();
  const context = useSessionContextState();
  const {view} = useAppState();
  const {canResume, open} = useModelSetup();
  const [source, setSource] = useState<"local" | "cloud" | null>(null);
  const decided = useRef(false);

  useEffect(() => {
    if (decided.current) return;
    const owner = window.variant1Deck;
    if (!owner?.modelSetupOwner || window !== window.top) return;
    if (desktop.pending || (owner.desktopPermissionOnboarding?.pending() && !desktop.status && !desktop.error)) return;
    if (!connected || !configLoaded || !modelsLoaded || modelsSwitching || sessions.loading || sessions.pendingAction
      || !sessions.displayedSessionId || context.sessionId !== sessions.displayedSessionId
      || !context.connected || !context.route || context.modelConfigured === null || context.settingsPending) return;
    decided.current = true;
    const prior = readPreference();
    if (prior === "done" || config.mode !== "local" || config.model_ready !== false || model
      || context.modelConfigured || context.model || context.route !== "local" || hasAccount(config)
      || sessions.items.some(row => row.messageCount > 0) || sessions.workingSessionIds.length) return;
    setModelSetup({canResume: true, open: !prior && view === "chat" && !document.querySelector("dialog[open]")});
  }, [config, configLoaded, connected, modelsLoaded, model, modelsSwitching, sessions, context, view, desktop]);

  useEffect(() => {
    if (!canResume || open || context.settingsPending || !context.connected) return;
    if (context.modelConfigured) setModelSetup({canResume: false});
  }, [canResume, open, context]);

  if (!canResume) return null;

  function close(done = false) {
    remember(done ? "done" : "later");
    if (done) setModelSetup({open: false, canResume: false});
    else pauseModelSetup();
    if (open) requestAnimationFrame(focusMainComposer);
  }
  const actions = {later: () => close(), finish: () => close(true), back: () => setSource(null)};
  return <Overlay className="model-setup" labelledBy="setup-title" open={open} onClose={actions.later}>
    <button type="button" className="setup-close" aria-label="Close model setup" onClick={actions.later}><Icon name="close"/></button>
    {source === "local" ? <LocalSetup {...actions}/> : source === "cloud" ? <CloudSetup {...actions}/> :
      <Step page="welcome" art={open && <WelcomeGarden/>}
        title={<>Welcome to VARIANT<span className="setup-dash">-</span>1</>}
        description="Where would you like to run your first model?">
        <div className="setup-options">
          <button type="button" className="setup-row setup-path" onClick={() => setSource("local")}>
            <i><SetupIcon name="desktop"/></i>
            <span><strong>On {deviceName()}</strong><small>Download a model and work offline.</small></span>
            <Icon name="chevron"/>
          </button>
          <button type="button" className="setup-row setup-path" onClick={() => setSource("cloud")}>
            <i><SetupIcon name="cloud"/></i>
            <span><strong>With a cloud provider</strong><small>Sign in with an account or use an API key.</small></span>
            <Icon name="chevron"/>
          </button>
        </div>
        <footer>
          <button type="button" className="setup-plain" onClick={actions.later}>Set up later</button>
          <small>You can switch models anytime.</small>
        </footer>
      </Step>}
  </Overlay>;
}
