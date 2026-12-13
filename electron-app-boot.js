'use strict';


const path = require('path');
const fs = require('fs');
const { app, BrowserWindow, dialog, globalShortcut, session, shell } = require('electron');
const {
  isAllowedExternalUrl,
  isAllowedGuestUrl,
  isTrustedAppUrl,
} = require('./electron-security');

function applyGpuFlags(app) {
  const gpu = (process.env.VARIANT1_GPU || '').toLowerCase();
  if (gpu === '1' || gpu === 'on' || gpu === 'true') {
  } else if (gpu.startsWith('angle-')) {
    app.commandLine.appendSwitch('use-angle', gpu.slice('angle-'.length));
  } else {
    app.disableHardwareAcceleration();
  }
}

function registerVariant1Scheme(protocol) {
  protocol.registerSchemesAsPrivileged([
    {
      scheme: 'variant1',
      privileges: {
        standard: true,
        secure: true,
        supportFetchAPI: true,
        stream: true,
      },
    },
  ]);
}

function registerVariant1Protocol(protocol, appRoot) {
  protocol.registerFileProtocol('variant1', (request, callback) => {
    let parsed;
    try {
      parsed = new URL(request.url);
    } catch (_) {
      callback({ error: -6 });
      return;
    }
    if (
      parsed.protocol !== 'variant1:'
      || parsed.hostname !== 'app'
      || parsed.username
      || parsed.password
    ) {
      callback({ error: -6 });
      return;
    }
    let relative;
    try {
      relative = decodeURIComponent(parsed.pathname.replace(/^\/+/, '')).replace(/\\/g, '/');
    } catch (_) {
      callback({ error: -6 });
      return;
    }
    const first = relative.split('/')[0];
    if (
      !relative
      || relative.includes('\0')
      || relative.includes('..')
      || path.isAbsolute(relative)
      || (first !== 'frontend' && first !== 'assets')
    ) {
      callback({ error: -6 });
      return;
    }
    const resolved = path.normalize(path.join(appRoot, relative));
    const rootPrefix = appRoot.endsWith(path.sep) ? appRoot : appRoot + path.sep;
    if (resolved !== appRoot && !resolved.startsWith(rootPrefix)) {
      callback({ error: -6 });
      return;
    }
    callback({ path: resolved });
  });
}

function isAudioOnlyMediaDetails(details) {
  if (!details || typeof details !== 'object') return false;
  if (typeof details.mediaType === 'string') {
    return details.mediaType === 'audio';
  }
  if (!Array.isArray(details.mediaTypes) || details.mediaTypes.length === 0) {
    return false;
  }
  return details.mediaTypes.every((mediaType) => mediaType === 'audio');
}

/**
 * @param {object} deps
 * @param {() => import('electron').BrowserWindow|null} deps.getDeckWindow
 * @param {() => import('electron').BrowserWindow|null} deps.getMonitorWindow
 * @param {(msg: string) => void} deps.log
 */
function createWindowSecurity(deps) {
  const { getDeckWindow, getMonitorWindow, log } = deps;

  function isTrustedIpcSender(event, expectedWindow) {
    if (!expectedWindow || expectedWindow.isDestroyed()) return false;
    if (expectedWindow !== getDeckWindow() && expectedWindow !== getMonitorWindow()) return false;
    const sender = event?.sender;
    if (!sender || sender !== expectedWindow.webContents || sender.isDestroyed()) return false;
    const frame = event.senderFrame;
    return !!frame && frame === sender.mainFrame && isTrustedAppUrl(frame.url);
  }

  function hardenAppWindow(win) {
    win.webContents.on('will-navigate', (event, targetUrl) => {
      if (isTrustedAppUrl(targetUrl)) return;
      event.preventDefault();
      if (isAllowedExternalUrl(targetUrl)) {
        shell.openExternal(targetUrl).catch(
          err => log('[main] external navigation failed: ' + err)
        );
      }
    });
    win.webContents.setWindowOpenHandler(({ url }) => {
      if (isAllowedExternalUrl(url)) {
        shell.openExternal(url).catch(
          err => log('[main] external window failed: ' + err)
        );
      }
      return { action: 'deny' };
    });
  }

  function hardenGuestContents(contents) {
    if (!contents || contents.isDestroyed?.()) return;
    if (contents.session && contents.session !== session.defaultSession) configurePreviewSession(contents.session);
    contents.setWindowOpenHandler(({ url }) => {
      if (isAllowedExternalUrl(url)) {
        shell.openExternal(url).catch(
          err => log('[main] guest external window failed: ' + err)
        );
      }
      return { action: 'deny' };
    });
    const block = (event, url) => {
      if (isAllowedGuestUrl(url)) return;
      event.preventDefault();
    };
    contents.on('will-navigate', block);
    contents.on('will-redirect', block);
  }

  function registerGuestWebviewPolicy() {
    app.on('web-contents-created', (_event, contents) => {
      contents.on('will-attach-webview', (event, webPreferences, params) => {
        webPreferences.nodeIntegration = false;
        webPreferences.contextIsolation = true;
        webPreferences.sandbox = true;
        webPreferences.webSecurity = true;
        webPreferences.allowRunningInsecureContent = false;
        delete webPreferences.preload;
        delete webPreferences.preloadURL;
        params.allowpopups = false;
        const partition = String(params.partition || webPreferences.partition || '');
        if (!/^variant1-preview-(?:unowned|chat-(?:[a-f0-9]{2}){1,1536})$/.test(partition)) {
          event.preventDefault();
          return;
        }
        configurePreviewSession(session.fromPartition(partition));
        webPreferences.partition = params.partition = partition;
      });
      contents.on('did-attach-webview', (_event, guest) => {
        hardenGuestContents(guest);
      });
      if (typeof contents.getType === 'function' && contents.getType() === 'webview') {
        hardenGuestContents(contents);
      }
    });
  }

  function isTrustedMediaRequest(webContents, origin, details) {
    if (!webContents || ![getDeckWindow(), ...(deps.getChatWindows?.() || [])].includes(
      BrowserWindow.fromWebContents(webContents))) return false;
    const requestUrl = (details && (
      details.requestingUrl || details.securityOrigin || details.requestingOrigin
    )) || origin || webContents.getURL();
    if (!isTrustedAppUrl(requestUrl)) return false;
    return isAudioOnlyMediaDetails(details);
  }

  function configurePermissionHandlers() {
    const appSession = session.defaultSession;
    appSession.setPermissionRequestHandler((webContents, permission, callback, details) => {
      const mediaRequest = permission === 'media' || permission === 'audioCapture';
      callback(mediaRequest && isTrustedMediaRequest(webContents, '', details));
    });
    appSession.setPermissionCheckHandler((webContents, permission, requestingOrigin, details) => {
      const mediaRequest = permission === 'media' || permission === 'audioCapture';
      return mediaRequest && isTrustedMediaRequest(webContents, requestingOrigin, details);
    });

  }

  const configured = new WeakSet();
  function configurePreviewSession(previewSession) {
    if (configured.has(previewSession)) return;
    configured.add(previewSession);
    deps.watchPreviewDownloads?.(previewSession);
    const previewAllowed = new Set(['clipboard-sanitized-write', 'fullscreen']);
    previewSession.setPermissionRequestHandler((_webContents, permission, callback) => {
      callback(previewAllowed.has(permission));
    });
    previewSession.setPermissionCheckHandler((_webContents, permission) => (
      previewAllowed.has(permission)
    ));

  }

  return {
    isTrustedIpcSender,
    hardenAppWindow,
    hardenGuestContents,
    configurePermissionHandlers,
    registerGuestWebviewPolicy,
  };
}

/**
 * Writable data dir + config seed. Mutates paths via callbacks.
 *
 * @param {object} deps
 * @param {import('electron').App} deps.app
 * @param {string} deps.appRoot
 * @param {(dir: string) => void} deps.setDataDir
 * @param {(p: string) => void} deps.setConfigPath
 * @param {(dir: string) => void} deps.setLogDir
 * @param {() => void} deps.rebindSettingsStore
 * @param {() => void} deps.beginSessionLog
 * @param {(msg: string) => void} deps.log
 */
function createInitDataDir(deps) {
  const {
    app, appRoot, setDataDir, setConfigPath, setLogDir,
    rebindSettingsStore, beginSessionLog, log,
  } = deps;

  return function initDataDir() {
    let dataDir;
    const smokeDataDir = process.env.VARIANT1_E2E_SMOKE === '1'
      ? String(process.env.VARIANT1_E2E_DATA_DIR || '').trim()
      : '';
    if (smokeDataDir) {
      dataDir = path.resolve(smokeDataDir);
    } else if (!app.isPackaged) {
      dataDir = appRoot;
    } else {
      dataDir = app.getPath('userData');
    }
    setDataDir(dataDir);
    setConfigPath(path.join(dataDir, 'config', 'settings.json'));
    const logDir = path.join(dataDir, 'logs');
    setLogDir(logDir);
    const speechDir = path.join(dataDir, 'models', 'speech');
    for (const directory of [path.join(dataDir, 'config'), path.join(dataDir, 'data'), logDir,
      path.join(dataDir, 'models', 'user'), path.join(speechDir, 'whisper'), path.join(speechDir, 'kokoro'),
      path.join(dataDir, 'runtimes', 'playwright')]) {
      try { fs.mkdirSync(directory, {recursive: true}); }
      catch (error) { log('[boot] could not create data directory ' + directory + ': ' + String(error?.message || error)); }
    }
    try {
      const speechReadme = path.join(speechDir, 'README.txt');
      if (!fs.existsSync(speechReadme)) {
        fs.writeFileSync(speechReadme, [
          'VARIANT-1 user-supplied speech models',
          '',
          'For speech recognition, place a complete whisper.cpp server distribution in whisper/.',
          process.platform === 'win32'
            ? 'Include whisper-server.exe, its adjacent DLLs, and a compatible ggml *.bin model.'
            : 'Include an executable whisper-server, its required libraries, and a compatible ggml *.bin model.',
          'VARIANT-1 uses the configured model filename when present, otherwise the first *.bin.',
          '',
          'For text to speech, install and start your own Kokoro-compatible speech server separately.',
          'In Settings > Voice > Kokoro set its API base URL (including /v1), model and voice.',
          'A local server may use http://127.0.0.1:8880/v1. Use Preview to verify the connection.',
          'Model files alone do not install a speech engine. No offline speech runtime is bundled.',
          '',
          'Use Settings > Voice to refresh availability.',
          '',
        ].join('\n'), {encoding: 'utf8', flag: 'wx'});
      }
    } catch (error) { if (error?.code !== 'EEXIST') log('[boot] could not seed speech instructions: ' + String(error?.message || error)); }
    rebindSettingsStore();
    beginSessionLog();
    if (app.isPackaged) {
      const bundledConfig = path.join(process.resourcesPath, 'config');
      const seeds = [
        ['llm_config.json', 'llm_config.default.json'],
        ['tools.json', 'tools.default.json'],
        ['messaging.json', 'messaging.default.json'],
      ];
      for (const [dstName, srcName] of seeds) {
        try {
          const dst = path.join(dataDir, 'config', dstName);
          const src = path.join(bundledConfig, srcName);
          if (!fs.existsSync(dst) && fs.existsSync(src)) fs.copyFileSync(src, dst);
        } catch (e) { log('seed config ' + dstName + ' failed: ' + e.message); }
      }
    }
  };
}

function focusDeckForSecondInstance(app, openDeckWindow) {
  const open = () => openDeckWindow('chat');
  if (typeof app.isReady === 'function' && !app.isReady()) {
    app.whenReady().then(open);
    return null;
  }
  return open();
}

function closeDeckBeforeQuit(win) {
  if (!win || win.isDestroyed()) return true;
  return new Promise(resolve => {
    const contents = win.webContents;
    const finish = ok => {
      win.removeListener('closed', closed);
      contents.removeListener('will-prevent-unload', cancelled);
      resolve(ok);
    };
    const closed = () => finish(true);
    const cancelled = () => finish(false);
    win.once('closed', closed);
    contents.once('will-prevent-unload', cancelled);
    win.close();
  });
}

function createBeforeQuitHandler({
  closeDeck,
  setQuitting,
  stopBackend,
  unregisterShortcuts,
  quit,
  reportShutdownFailure,
  log,
}) {
  let cleanupStarted = false;
  let cleanupComplete = false;
  return function beforeQuit(event) {
    if (cleanupComplete) return;
    if (event && typeof event.preventDefault === 'function') event.preventDefault();
    if (cleanupStarted) return;
    cleanupStarted = true;
    setQuitting(true);
    const finish = async () => {
      try {
        if (closeDeck && !await closeDeck()) {
          cleanupStarted = false;
          setQuitting(false);
          return;
        }
      } catch (error) {
        cleanupStarted = false;
        setQuitting(false);
        log('deck close failed: ' + String(error?.message || error));
        return;
      }
      try {
        if (await stopBackend() === false) throw new Error('the backend is still running');
      } catch (error) {
        cleanupStarted = false;
        setQuitting(false);
        const reason = String(error?.message || error);
        log('backend shutdown failed; quit can be retried: ' + reason);
        reportShutdownFailure?.(reason);
        return;
      }
      try { unregisterShortcuts(); } catch (_) {}
      cleanupComplete = true;
      try { quit(); } catch (error) { log('final app quit failed: ' + String(error?.message || error)); }
    };
    void finish();
  };
}

// Use the same cancellable path as the application menu and tray. In particular,
// don't exit synchronously while there is an unsaved editor or a backend to stop.
function registerQuitSignals(app, source) {
  const signals = source.platform === 'win32'
    ? ['SIGINT', 'SIGTERM', 'SIGBREAK']
    : ['SIGINT', 'SIGTERM', 'SIGHUP', 'SIGUSR2'];
  const quit = () => app.quit();
  for (const signal of signals) source.on(signal, quit);
  app.once('will-quit', () => {
    for (const signal of signals) source.removeListener(signal, quit);
  });
}

/**
 * Wire whenReady + quit hooks.
 *
 * @param {object} deps
 * @param {import('electron').App} deps.app
 * @param {import('electron').Protocol} deps.protocol
 * @param {string} deps.appRoot
 * @param {() => void} deps.initDataDir
 * @param {(path: string) => void} deps.setPortFile
 * @param {() => void} deps.configurePermissionHandlers
 * @param {() => object} deps.readSettings
 * @param {(view?: string) => import('electron').BrowserWindow|null} deps.openDeckWindow
 * @param {() => void} deps.installTray
  * @param {() => void} deps.startBackend
  * @param {() => Promise<boolean>} deps.stopBackend
  * @param {NodeJS.Process} [deps.signalSource]
 * @param {() => void} [deps.startUpdates]  checks at start and every 24 h; never installs
 * @param {() => import('electron').BrowserWindow|null} deps.getDeckWindow
 * @param {(v: boolean) => void} deps.setQuitting
 * @param {(msg: string) => void} deps.log
 * @param {() => string} deps.getUserDataBackendJsonPath
 */
function registerAppLifecycle(deps) {
  const {
    app,
    protocol,
    appRoot,
    initDataDir,
    setPortFile,
    configurePermissionHandlers,
    registerGuestWebviewPolicy,
    readSettings,
    openDeckWindow,
    installTray,
    startBackend,
    stopBackend,
    startUpdates,
    getDeckWindow,
    setQuitting,
    log,
    getUserDataBackendJsonPath,
  } = deps;

  function sendDeckWhenReady(win, channel) {
    if (!win || win.isDestroyed() || !win.webContents) return;
    const send = () => {
      if (!win.isDestroyed()) win.webContents.send(channel);
    };
    if (win.webContents.isLoading()) win.webContents.once('did-finish-load', send);
    else send();
  }

  const gotLock = app.requestSingleInstanceLock();
  if (!gotLock) {
    app.quit();
    return { gotLock: false };
  }
  let quitting = false;
  app.on('second-instance', () => {
    if (!quitting) focusDeckForSecondInstance(app, openDeckWindow);
  });

  try {
    if (typeof registerGuestWebviewPolicy === 'function') registerGuestWebviewPolicy();
  } catch (e) { log('webview policy failed: ' + e); }

  app.whenReady().then(() => {
    if (quitting) return;
    registerVariant1Protocol(protocol, appRoot);
    initDataDir();
    setPortFile(getUserDataBackendJsonPath());

    try {
      configurePermissionHandlers();
    } catch (e) { log('permission handler failed: ' + e); }

    const startHidden = process.argv.includes('--hidden')
      || readSettings()?.general?.startHidden === true;

    if (!startHidden) openDeckWindow('chat');
    installTray();
    startBackend();
    log('VARIANT-1 started.');

    try {
      if (typeof startUpdates === 'function') startUpdates();
    } catch (e) { log('update checks skipped: ' + e); }

    try {
      const ok = globalShortcut.register('CommandOrControl+Space', () => {
        const deckWindow = openDeckWindow('chat') || getDeckWindow();
        sendDeckWhenReady(deckWindow, 'voice:toggle');
      });
      log('Mic hotkey Ctrl+Space ' + (ok ? 'registered (Main Deck)' : 'NOT registered (in use)'));
    } catch (e) { log('globalShortcut failed: ' + e); }

    app.on('activate', () => {
      if (quitting) return;
      const deckWindow = getDeckWindow();
      if (!deckWindow || deckWindow.isDestroyed()) openDeckWindow('chat');
    });
  });

  // A window close leaves the tray available. Quit owns process teardown.
  app.on('window-all-closed', () => {});

  app.on('before-quit', createBeforeQuitHandler({
    closeDeck: () => closeDeckBeforeQuit(getDeckWindow()),
    setQuitting: value => { quitting = value; setQuitting(value); },
    stopBackend,
    unregisterShortcuts: () => globalShortcut.unregisterAll(),
    reportShutdownFailure: reason => dialog.showErrorBox('VARIANT-1 could not quit',
      'Backend shutdown failed: ' + reason + '. You can retry Quit from the tray menu.'),
    quit: () => app.quit(),
    log,
  }));
  if (deps.signalSource) registerQuitSignals(app, deps.signalSource);

  return { gotLock: true };
}

module.exports = {
  applyGpuFlags,
  registerVariant1Scheme,
  registerVariant1Protocol,
  isAudioOnlyMediaDetails,
  createWindowSecurity,
  createInitDataDir,
  focusDeckForSecondInstance,
  createBeforeQuitHandler,
  registerQuitSignals,
  closeDeckBeforeQuit,
  registerAppLifecycle,
};
