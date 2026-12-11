import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import path from "node:path";
import {runInNewContext} from "node:vm";
import type {RuntimeApi} from "../frontend/main-deck/src/types";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {DesktopSettings} from "../frontend/main-deck/src/DesktopSettings";
import {getDesktopStatus, ingestDesktop, refreshDesktopStatus, requestDesktopPermissions, setDesktopConnection, setDesktopContext} from "../frontend/main-deck/src/desktopStore";

export async function run() {
  const sent: Array<Record<string, unknown>> = [];
  setDesktopContext({send: (message: Record<string, unknown>) => { sent.push(message); return true; }, isOpen: () => true, notify() {}} as never);
  setDesktopConnection("connected");
  const host = document.createElement("div"); document.body.append(host); const root = createRoot(host);
  const reply = async (body: Record<string, unknown>) => act(async () => ingestDesktop({type: "desktop:status", request_id: sent.at(-1)!.request_id, ok: true, ...body}));
  const text = () => host.textContent || "";
  const button = (label: string) => [...host.querySelectorAll<HTMLButtonElement>("button")].find(node => node.textContent === label);
  const mac = {platform: "darwin", driver: {available: true, version: "0.34.0", state: "stopped"}, can_request_permissions: true, permissions: {accessibility: null, screen_recording: null}};
  try {
    await act(async () => root.render(<DesktopSettings/>));
    assert.equal(sent.at(-1)!.type, "desktop:status", "opening the page asks for status");
    await reply(mac);
    assert.match(text(), /Allow CuaDriver under System Settings › Privacy & Security › Accessibility and Screen Recording/);
    assert.match(text(), /stay in place when VARIANT-1 updates/);
    assert.match(text(), /Checked when CuaDriver first starts/);
    assert.equal(sent.filter(message => message.type === "desktop:permissions:request").length, 0, "status never asks macOS");

    await act(async () => button("Allow CuaDriver")!.click());
    assert.equal(sent.at(-1)!.type, "desktop:permissions:request");
    await reply({...mac, driver: {...mac.driver, state: "waiting_permissions"}, permission_request: {started: true}});
    assert.ok(button("Waiting for your answer in macOS…")?.disabled);
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 2100)); });
    assert.equal(sent.at(-1)!.type, "desktop:status", "waiting for the user polls status");
    await reply({...mac, driver: {...mac.driver, state: "running"}, permissions: {accessibility: true, screen_recording: true}});
    assert.equal(button("Allow CuaDriver"), undefined, "granted permissions need no button");
    assert.equal([...host.querySelectorAll("em")].filter(node => node.textContent === "Allowed").length, 2);

    const linux = {platform: "linux", driver: {available: true, version: "0.34.0", state: "stopped"}};
    const linuxStatus = async (body: Record<string, unknown>) => {
      await act(async () => button("Refresh")!.click());
      await reply({...linux, ...body});
    };
    await linuxStatus({session_type: "wayland", desktop: "ubuntu:GNOME"});
    assert.match(text(), /Wayland session \(ubuntu:GNOME\)/);
    assert.match(text(), /backend has not reported which apps it can control/);
    const badge = () => host.querySelector(".platform-badge")?.textContent;
    assert.equal(badge(), "Window access unknown");
    await linuxStatus({session_type: "wayland", desktop: "Hyprland", window_backend: "wayland"});
    assert.equal(badge(), "Native Wayland");
    assert.match(text(), /Wayland session \(Hyprland\)/);
    assert.match(text(), /Native Wayland control requires a window the backend can identify/);
    assert.match(text(), /Screen capture and input depend on the target app and compositor/);
    await linuxStatus({session_type: "wayland", window_backend: "xwayland", can_request_permissions: true, permissions: mac.permissions});
    assert.equal(badge(), "XWayland");
    assert.match(text(), /XWayland exposes only X11 windows/);
    assert.match(text(), /reopen it with its X11 backend/);
    assert.doesNotMatch(text(), /Native Wayland control/);
    assert.equal(button("Allow CuaDriver"), undefined);
    assert.equal(requestDesktopPermissions(), false, "only macOS accepts permission requests");
    await linuxStatus({session_type: "x11", window_backend: "x11"});
    assert.equal(badge(), "X11");
    assert.match(text(), /X11 backend targets X11 windows it can identify/);
    assert.match(text(), /depend on the target app and its permissions/);
    await linuxStatus({window_backend: "unavailable"});
    assert.equal(badge(), "Display unavailable");
    assert.match(text(), /no usable display connection/);
    assert.doesNotMatch(text(), /install/);
    await linuxStatus({window_backend: "unavailable", driver: {available: false, state: "unavailable", error: "CuaDriver is missing"}});
    assert.match(text(), /CuaDriver is missing/);
    assert.doesNotMatch(text(), /no usable display connection/);
    await linuxStatus({session_type: "tty", window_backend: "unsupported-future-value"});
    assert.match(text(), /Linux session/);
    assert.doesNotMatch(text(), /X11 session/);
    assert.equal(badge(), "Window access unknown");
    await act(async () => setDesktopConnection("offline"));
    assert.equal(badge(), "Offline");
    assert.equal(getDesktopStatus().status, null);
    await act(async () => setDesktopConnection("connected"));
    assert.equal(badge(), "Checking");
    await reply({platform: "win32", driver: {available: false, version: "", state: "unavailable", error: "cua-driver.exe is missing"}, can_request_permissions: false});
    assert.match(text(), /elevated apps can't be controlled/); assert.match(text(), /cua-driver\.exe is missing/);
    assert.equal(getDesktopStatus().status?.driver.state, "unavailable");

    await act(async () => button("Refresh")!.click());
    await act(async () => ingestDesktop({type: "desktop:status", request_id: "someone-else", ok: true, ...mac}));
    assert.equal(getDesktopStatus().status?.platform, "win32", "another request's reply is ignored");
    await act(async () => ingestDesktop({type: "desktop:status", request_id: sent.at(-1)!.request_id, ok: false, error: {code: "desktop_status_failed", message: "Status failed"}}));
    assert.match(text(), /Status failed/);
    console.log("Desktop Settings passed on-demand status, permission retry, polling, platform-specific controls and stale reply checks.");
  } finally {
    await act(async () => root.unmount()); host.remove(); setDesktopConnection("offline");
  }
  checkFirstLaunch(mac);
}

function checkFirstLaunch(mac: Record<string, unknown>) {
  const sent: string[] = [];
  let open = false;
  let acceptRequest = false;
  const requestType = "desktop:permissions:request";
  const api: RuntimeApi = runInNewContext(readFileSync(path.join(__dirname, "../deck-preload.js"), "utf8"), {
    require: () => ({contextBridge: {exposeInMainWorld: (_name: string, bridge: RuntimeApi) => bridge}}),
    window, location: new URL("variant1://app/frontend/main-deck/index.html?view=chat"), URLSearchParams,
    process: {argv: ["--variant1-desktop-permission-onboarding"]},
  });
  assert.ok(api.desktopPermissionOnboarding?.pending());
  setDesktopContext({
    api,
    notify() {},
    isOpen: () => open,
    send: ({type}) => {
      if (type === requestType && !acceptRequest) return false;
      sent.push(type);
      return true;
    },
  });
  const connect = () => { setDesktopConnection("offline"); setDesktopConnection("connected"); };
  const reply = (body: Record<string, unknown>) => ingestDesktop({
    type: "desktop:status", request_id: getDesktopStatus().pending, ok: true, ...body,
  });
  try {
    connect();
    assert.deepEqual(sent, [], "a simulated connected state has no open socket");
    open = true;
    connect();
    setDesktopConnection("connected");
    assert.deepEqual(sent, ["desktop:status"]);
    ingestDesktop({type: "desktop:status", request_id: "old", ok: true, ...mac});
    assert.deepEqual(sent, ["desktop:status"]);
    reply({ok: false});
    for (const status of [
      {...mac, platform: "win32"}, {...mac, platform: "linux"},
      {...mac, can_request_permissions: false, driver: {available: false, state: "unavailable"}},
    ]) {
      connect();
      reply(status);
    }
    assert.deepEqual(sent, Array(4).fill("desktop:status"));
    connect();
    reply(mac);
    assert.equal(getDesktopStatus().error, "Request could not be sent.");
    acceptRequest = true;
    connect();
    reply(mac);
    assert.deepEqual(sent.slice(-2), ["desktop:status", requestType], "a failed send leaves onboarding available");
    reply({ok: false, error: {code: "desktop_status_failed", message: "Driver failed to start"}});
    assert.ok(api.desktopPermissionOnboarding.pending(), "a rejection before acceptance releases the claim");
    const afterRejection = sent.length;
    assert.ok(refreshDesktopStatus());
    reply(mac);
    assert.deepEqual(sent.slice(afterRejection), ["desktop:status"], "a Settings refresh after rejection stays silent");
    connect();
    reply(mac);
    assert.deepEqual(sent.slice(-2), ["desktop:status", requestType], "a later connection retries a rejected request");
    const count = sent.length;
    connect();
    assert.equal(sent.length, count, "a lost acknowledgment does not repeat a sent request");
    assert.ok(refreshDesktopStatus());
    reply(mac);
    assert.ok(requestDesktopPermissions());
    reply({ok: false, error: {message: "Manual retry failed"}});
    assert.equal(api.desktopPermissionOnboarding.pending(), false, "a failed manual retry cannot release another request's marker");
    const granted = {...mac, permissions: {accessibility: true, screen_recording: true}};
    assert.ok(requestDesktopPermissions(), "Settings can still retry");
    reply({...granted, permission_request: {started: false}});
    assert.equal(getDesktopStatus().error, "", "an already-granted driver is not waiting for a prompt");

    for (const first of [granted, {...mac, driver: {available: true, state: "waiting_permissions"}}]) {
      window.localStorage.clear();
      const before = sent.length;
      connect();
      reply(first);
      connect();
      assert.deepEqual(sent.slice(before), ["desktop:status"]);
      assert.ok(refreshDesktopStatus());
      reply(mac);
      assert.deepEqual(sent.slice(before), ["desktop:status", "desktop:status"]);
    }
    for (const accessibility of [true, false]) {
      window.localStorage.removeItem("variant1.desktop-permission-onboarding");
      const before = sent.length;
      connect();
      reply({...mac, permissions: {accessibility, screen_recording: !accessibility}});
      reply({ok: false, permission_request: {started: true}, error: {message: "Status failed after the request started"}});
      connect();
      assert.deepEqual(sent.slice(before), ["desktop:status", requestType], "an accepted request keeps its marker even if status reporting fails");
    }
    console.log("First-launch checks passed for offline and stale replies, unsupported hosts, transport failures, backend rejection and acceptance, partial grants, pending permissions and manual retry.");
  } finally {
    setDesktopConnection("offline");
    window.localStorage.clear();
  }
}
