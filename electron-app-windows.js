'use strict';


const path = require('path');
const { app, BaseWindow, BrowserWindow, Menu } = require('electron');
const DECK_ROUTES = require('./deck-routes.json');

const DECK_VIEWS = new Set(DECK_ROUTES.primary);
const SETTINGS_VIEWS = new Set(DECK_ROUTES.desktopSettings.map(id => 'settings:' + id));
const windowFrame = process.platform === 'darwin'
  ? {titleBarStyle: 'hidden', trafficLightPosition: {x: 12, y: 10}}
  : {frame: false};

/** Bounded wait before a hidden window is revealed even without first paint. */
const WINDOW_REVEAL_FALLBACK_MS = 4000;
/** Chromium net::ERR_ABORTED — a superseded navigation, not a failed load. */
const ERR_ABORTED = -3;

/**
 * Wire a `show: false` window's reveal to its load lifecycle (Hermes-style):
 * reveal on `ready-to-show`, reveal anyway after a bounded fallback so a slow
 * or wedged renderer never leaves the window hidden forever, and reveal on a
 * main-frame `did-fail-load` so the user sees (and can close or reload) the
 * window instead of an app that silently never appeared.
 *
 * `show` runs exactly once. Callers that maximize pass it here so the window
 * is maximized in the same step it becomes visible: maximizing a hidden window
 * on Windows makes it visible immediately, before the renderer has painted,
 * which flashes an unrendered frame.
 *
 * @param {import('electron').BrowserWindow} win
 * @param {object} [options]
 * @param {() => void} [options.show]
 * @param {(reason: string) => void} [options.onRevealed]
 * @param {number} [options.delayMs]
 */
function wireWindowReveal(win, { show, onRevealed, delayMs = WINDOW_REVEAL_FALLBACK_MS } = {}) {
  let revealed = false;
  let disposed = false;
  let fallbackTimer = null;
  const isDead = () => disposed || (typeof win.isDestroyed === 'function' && win.isDestroyed());
  const cancelFallback = () => {
    if (fallbackTimer === null) return;
    clearTimeout(fallbackTimer);
    fallbackTimer = null;
  };
  const reveal = (reason = 'ready-to-show') => {
    if (revealed || isDead()) return false;
    revealed = true;
    cancelFallback();
    const visible = typeof win.isVisible === 'function' ? win.isVisible() : false;
    if (!visible || show) {
      try {
        if (show) show();
        else win.show();
      } catch (_) { /* a window torn down mid-reveal has nothing to show */ }
    }
    if (typeof onRevealed === 'function') onRevealed(reason);
    return true;
  };
  const dispose = () => {
    disposed = true;
    cancelFallback();
  };

  fallbackTimer = setTimeout(() => {
    fallbackTimer = null;
    reveal('fallback');
  }, delayMs);
  // Never keep a quitting main process (or a headless test) alive for the timer.
  if (fallbackTimer && typeof fallbackTimer.unref === 'function') fallbackTimer.unref();

  win.once('ready-to-show', () => reveal('ready-to-show'));
  win.on('closed', dispose);
  if (win.webContents && typeof win.webContents.on === 'function') {
    win.webContents.on('did-fail-load', (_event, errorCode, _description, _url, isMainFrame) => {
      if (isMainFrame === false || errorCode === ERR_ABORTED) return;
      reveal('did-fail-load');
    });
  }

  return {
    reveal,
    dispose,
    isRevealed: () => revealed,
  };
}

/**
 * @param {object} deps
 * @param {string} deps.appRoot
 * @param {(win: import('electron').BrowserWindow) => void} deps.hardenAppWindow
 * @param {(win: import('electron').BrowserWindow) => void} [deps.onDeckCreated]
 * @param {() => void} [deps.onDeckClosed]
 * @param {() => void} [deps.onMonitorClosed]
 */
function createAppWindows(deps) {
  const { appRoot, hardenAppWindow, onDeckCreated, onDeckClosed, onMonitorClosed, getWindowIcon } = deps;
  let deckWindow = null;
  let deckReveal = null;
  let monitorWindow = null;
  let monitorReveal = null;
  function windowIconOption() {
    if (typeof getWindowIcon !== 'function') return {};
    try {
      const icon = getWindowIcon();
      return icon ? { icon } : {};
    } catch (_) {
      return {};
    }
  }
  let pendingNavigation = null;
  function clearPendingNavigation(win) {
    if (!pendingNavigation || (win && pendingNavigation.win !== win)) return;
    pendingNavigation.win.webContents.removeListener('did-finish-load', pendingNavigation.flush);
    pendingNavigation = null;
  }

  function getDeckWindow() { return deckWindow; }
  function getMonitorWindow() { return monitorWindow; }

  function openDeckWindow(initialView = 'chat') {
    const targetView = initialView === 'updates' || DECK_VIEWS.has(initialView) || SETTINGS_VIEWS.has(initialView) ? initialView : 'chat';

    if (deckWindow && !deckWindow.isDestroyed()) {
      if (deckReveal && !deckReveal.isRevealed()) deckReveal.reveal('reopen');
      else deckWindow.show();
      deckWindow.focus();
      const current = deckWindow;
      if (current.webContents.isLoading()) {
        if (pendingNavigation?.win === current) pendingNavigation.view = targetView;
        else {
          clearPendingNavigation();
          const pending = {win: current, view: targetView, flush: () => {
            if (pendingNavigation !== pending) return;
            pendingNavigation = null;
            if (!current.isDestroyed()) current.webContents.send('deck:navigate', pending.view);
          }};
          pendingNavigation = pending;
          current.webContents.once('did-finish-load', pending.flush);
        }
      } else {
        clearPendingNavigation();
        current.webContents.send('deck:navigate', targetView);
      }
      return deckWindow;
    }
    deckWindow = new BrowserWindow({
      width: 1200,
      height: 760,
      minWidth: 760,
      minHeight: 520,
      title: 'VARIANT-1',
      backgroundColor: '#090a0a',
      ...windowFrame,
      autoHideMenuBar: true,
      show: false,
      ...windowIconOption(),
      webPreferences: {
        preload: path.join(appRoot, 'deck-preload.js'),
        additionalArguments: process.env.VARIANT1_E2E_SMOKE === '1' || app.commandLine.hasSwitch('headless') ? [] : [
          '--variant1-model-setup',
          ...(process.platform === 'darwin' ? ['--variant1-desktop-permission-onboarding'] : []),
        ],
        contextIsolation: true,
        webviewTag: true,
        nodeIntegration: false,
        sandbox: true,
        backgroundThrottling: false,
      },
    });
    const created = deckWindow;
    hardenAppWindow(deckWindow);
    if (typeof onDeckCreated === 'function') onDeckCreated(deckWindow);
    deckWindow.setMenuBarVisibility(false);
    const reveal = wireWindowReveal(created, {
      show: () => {
        if (created.isDestroyed()) return;
        created.maximize();
        created.show();
      },
    });
    deckReveal = reveal;
    deckWindow.loadURL(
      `variant1://app/frontend/main-deck/index.html?view=${encodeURIComponent(targetView)}`
    );
    deckWindow.on('closed', () => {
      clearPendingNavigation(created);
      if (deckReveal === reveal) deckReveal = null;
      if (deckWindow !== created) return;
      deckWindow = null;
      if (typeof onDeckClosed === 'function') onDeckClosed();
    });
    return deckWindow;
  }

  function openMonitorWindow() {
    if (monitorWindow && !monitorWindow.isDestroyed()) {
      if (monitorWindow.isMinimized()) monitorWindow.restore();
      if (monitorReveal && !monitorReveal.isRevealed()) monitorReveal.reveal('reopen');
      else monitorWindow.show();
      monitorWindow.focus();
      return monitorWindow;
    }
    monitorWindow = new BrowserWindow({
      width: 920,
      height: 480,
      minWidth: 480,
      minHeight: 280,
      title: 'VARIANT-1 — Logs',
      backgroundColor: '#090a0a',
      ...windowFrame,
      transparent: false,
      alwaysOnTop: true,
      minimizable: true,
      maximizable: true,
      movable: true,
      resizable: true,
      fullscreenable: false,
      skipTaskbar: false,
      autoHideMenuBar: true,
      show: false,
      ...windowIconOption(),
      webPreferences: {
        preload: path.join(appRoot, 'monitor-preload.js'),
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
      },
    });
    const created = monitorWindow;
    hardenAppWindow(monitorWindow);
    monitorWindow.setMenuBarVisibility(false);
    monitorWindow.setAlwaysOnTop(true);
    const reveal = wireWindowReveal(created);
    monitorReveal = reveal;
    monitorWindow.loadURL('variant1://app/frontend/monitor.html');
    monitorWindow.on('closed', () => {
      if (monitorReveal === reveal) monitorReveal = null;
      if (monitorWindow !== created) return;
      monitorWindow = null;
      if (typeof onMonitorClosed === 'function') onMonitorClosed();
    });
    return monitorWindow;
  }

  return {
    openDeckWindow,
    openMonitorWindow,
    getDeckWindow,
    getMonitorWindow,
  };
}

function installMacCloseMenu(getDeckWindow, focusedBrowser) {
  if (process.platform !== 'darwin') return;
  const close = {label: 'Close Pane or Window', accelerator: 'Command+W', click: (_item, focused) => {
    const browser = focusedBrowser?.(focused || BaseWindow.getFocusedWindow());
    focused = browser?.host || focused;
    if (focused && focused === getDeckWindow() && !focused.webContents.isLoadingMainFrame()) {
      focused.webContents.send('deck:close-focused-pane', browser?.tabId);
    } else {
      focused?.close();
    }
  }};
  Menu.setApplicationMenu(Menu.buildFromTemplate([
    {role:'appMenu'}, {role:'fileMenu', submenu:[close]}, {role:'editMenu'}, {role:'viewMenu'}, {role:'windowMenu'},
  ]));
}

module.exports = { windowFrame, installMacCloseMenu, createAppWindows, DECK_VIEWS, wireWindowReveal, WINDOW_REVEAL_FALLBACK_MS };
