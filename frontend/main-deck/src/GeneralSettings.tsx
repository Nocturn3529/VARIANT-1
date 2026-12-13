import {useEffect} from "react";
import {
  loadLocalShellSettings,
  notifyGeneral,
  sendGeneral,
  setLaunchAtLogin,
  setStartHidden,
  useGeneralState,
} from "./generalStore";
import {send as sendPlatform, usePlatformState} from "./store";
import {LocalRuntimePanel} from "./ProviderCenter";
import {LocalModelLibrary} from "./LocalModelLibrary";
import {SettingsSection, SettingToggleRow} from "./ui/Settings";
import {DesktopSettingsAction} from "./ui/DesktopSettingsAction";
import {AppearanceSettings} from "./ui/AppearanceSettings";

export type GeneralSettingsPage = "general" | "local-models";

export function GeneralSettings({page = "general"}: {page?: GeneralSettingsPage}) {
  const s = useGeneralState();
  const {config: platformConfig} = usePlatformState();

  useEffect(() => {
    if (page !== "general") return;
    const refresh = () => { void loadLocalShellSettings(); };
    window.addEventListener("focus", refresh);
    refresh();
    return () => window.removeEventListener("focus", refresh);
  }, [page]);

  const cap = s.capabilities;
  const capPassed = cap
    ? [cap.tools, cap.thinking, cap.vision, Number(cap.ctx_size || 0) > 0].filter(Boolean).length
    : null;

  return <div className={`gen-shell gen-shell--${page}`}>
    {page === "general" ? <AppearanceSettings/> : null}
    {page === "local-models" ? <LocalRuntimePanel/> : null}
    {page === "general" ? <SettingsSection title="Startup">
      <DesktopSettingsAction category="general">
        <SettingToggleRow
          title="Launch VARIANT-1 at login"
          disabled={!s.launchAtLoginSupported}
          description={!s.launchAtLoginSupported ? "Startup registration is unavailable on this system."
            : s.launchRequiresApproval ? "Approve VARIANT-1 in System Settings under General → Login Items."
            : "Start the AI host automatically when you sign in."}
          checked={s.launchAtLogin}
          onChange={value => { void setLaunchAtLogin(value); }}
        />
        <SettingToggleRow
          title="Start hidden in the tray"
          description="Launch without opening the main window."
          checked={s.startHidden}
          onChange={value => { void setStartHidden(value); }}
        />
      </DesktopSettingsAction>
    </SettingsSection> : null}

    {page === "general" ? <SettingsSection title="Local engine">
        <SettingToggleRow
          title="Pre-warm local engine"
          description="Keep the selected local runtime ready while this chat uses a cloud model."
          checked={!!platformConfig.local_prewarm}
          onChange={value => sendPlatform({type: "local:prewarm:set", value})}
        />
    </SettingsSection> : null}

    {page === "local-models" ? <>
      <LocalModelLibrary/>
        <button
          type="button"
          className="gen-action deck-data-row"
          onClick={() => {
            const sent=sendGeneral({type: "capabilities:get"});
            notifyGeneral(sent ? "Reading model capabilities…" : "Reconnect to read model capabilities.");
          }}
        >
          <span>
            <strong>Model capability snapshot</strong>
            <small>Configured tool surface, reasoning, vision, and context support.</small>
          </span>
          <em>
            {capPassed == null
              ? "Not loaded"
              : `${capPassed}/4 · ${cap?.source || "model"}`}
          </em>
        </button>
    </> : null}


  </div>;
}
