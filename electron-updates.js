'use strict';


const fs = require('fs');
const path = require('path');

const CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;
const RELEASES_URL = 'https://github.com/Nocturn3529/VARIANT-1/releases';
const LINUX_SUDO = ['gksudo', 'kdesudo', 'pkexec', 'beesu'];
const PROGRESS_INTERVAL_MS = 250;
const INSTALLER_LAUNCH_GRACE_MS = 1500;

function errorText(error) {
  const text = String((error && error.message) || error || 'Update failed');
  return text.split('\n')[0].slice(0, 300);
}

function hasUpdateFeed(overrideUrl, resourcesPath, fileSystem) {
  if (!overrideUrl) {
    return Boolean(resourcesPath && fileSystem.existsSync(path.join(resourcesPath, 'app-update.yml')));
  }
  if (/REPLACE-ME|example\.com/i.test(overrideUrl) || !/^https:\/\//i.test(overrideUrl)) return false;
  try {
    return new URL(overrideUrl).protocol === 'https:';
  } catch {
    return false;
  }
}

function onPath(command, env, fileSystem) {
  return String(env.PATH || '').split(path.delimiter).filter(Boolean).some(dir => {
    try { fileSystem.accessSync(path.join(dir, command), fs.constants.X_OK); return true; } catch (_) { return false; }
  });
}

function installModeFor({platform, env, resourcesPath, fileSystem}) {
  if (platform === 'win32') return 'in-app';
  if (platform === 'darwin') return 'release-page';
  if (platform !== 'linux') return 'release-page';
  const appImage = String(env.APPIMAGE || '');
  if (appImage) {
    try {
      fileSystem.accessSync(appImage, fs.constants.W_OK);
      fileSystem.accessSync(path.dirname(appImage), fs.constants.W_OK);
      return 'in-app';
    } catch (_) {
      return 'release-page';
    }
  }
  let packageType = '';
  try { packageType = fileSystem.readFileSync(path.join(resourcesPath || '', 'package-type'), 'utf8').trim(); } catch (_) {}
  if (!packageType) return 'release-page';
  return LINUX_SUDO.some(command => onPath(command, env, fileSystem)) ? 'in-app' : 'release-page';
}

/**
 * @param {object} deps
 * @param {import('electron').App} deps.app
 * @param {{openExternal: (url: string) => Promise<void>}} deps.shell
 * @param {(state: object) => void} deps.broadcast  sends each state change to the Deck
 * @param {() => Promise<void>} deps.prepareInstall  flushes storage and stops the backend;
 *   rejects when the backend is still running, which aborts the install
 * @param {() => Promise<void>} [deps.resumeAfterFailedInstall]  restarts what preparation stopped
 * @param {(msg: string) => void} deps.log
 */
function createUpdateService(deps) {
  const {
    app, shell, broadcast, prepareInstall, log,
    resumeAfterFailedInstall = async () => {},
    platform = process.platform,
    env = process.env,
    resourcesPath = process.resourcesPath,
    fileSystem = fs,
    now = Date.now,
    every = setInterval,
    stopEvery = clearInterval,
    after = (ms, fn) => { const id = setTimeout(fn, ms); return () => clearTimeout(id); },
    loadUpdater = () => require('electron-updater').autoUpdater,
    newCancellation = () => new (require(require.resolve('builder-util-runtime',
      {paths: [path.dirname(require.resolve('electron-updater'))]})).CancellationToken)(),
  } = deps;

  const overrideUrl = String(env.VARIANT1_UPDATE_URL || '').trim();
  const reason = !app.isPackaged ? 'dev_mode'
    : hasUpdateFeed(overrideUrl, resourcesPath, fileSystem) ? '' : 'unconfigured';
  let updater = null;
  let timer = null;
  let cancellation = null;
  let lastProgressAt = 0;
  let state = {
    status: reason ? 'unavailable' : 'idle',
    reason,
    currentVersion: app.getVersion(),
    platform,
    version: '',
    releaseName: '',
    releaseUrl: RELEASES_URL,
    installMode: installModeFor({platform, env, resourcesPath, fileSystem}),
    percent: 0,
    transferred: 0,
    total: 0,
    error: '',
    checkedAt: 0,
  };

  function set(patch) {
    state = {...state, ...patch};
    try { broadcast({...state}); } catch (_) {}
  }

  function getUpdater() {
    if (state.reason) return null;
    if (updater) return updater;
    try {
      updater = loadUpdater();
      updater.autoDownload = false;
      updater.autoInstallOnAppQuit = false;
      if (overrideUrl) updater.setFeedURL({provider: 'generic', url: overrideUrl});
      updater.on('download-progress', progress => {
        if (state.status !== 'downloading') return;
        const at = now();
        if (at - lastProgressAt < PROGRESS_INTERVAL_MS && progress.percent < 100) return;
        lastProgressAt = at;
        set({percent: Math.max(0, Math.min(100, Number(progress.percent) || 0)),
          transferred: Number(progress.transferred) || 0, total: Number(progress.total) || 0});
      });
    } catch (error) {
      log('[updates] updater unavailable: ' + errorText(error));
      updater = null;
      set({status: 'unavailable', reason: 'updater_unavailable'});
    }
    return updater;
  }

  async function check() {
    const up = getUpdater();
    if (!up) return {...state};
    if (['checking', 'downloading', 'downloaded', 'installing'].includes(state.status)) return {...state};
    set({status: 'checking', error: ''});
    try {
      const result = await up.checkForUpdates();
      const info = result && result.updateInfo;
      if (result && result.isUpdateAvailable && info && info.version) {
        set({status: 'available', checkedAt: now(), version: String(info.version),
          releaseName: String(info.releaseName || ''),
          releaseUrl: `${RELEASES_URL}/tag/v${String(info.version).replace(/^v/, '')}`});
      } else {
        set({status: 'up-to-date', checkedAt: now(), version: '', releaseName: '', releaseUrl: RELEASES_URL});
      }
    } catch (error) {
      log('[updates] check failed: ' + errorText(error));
      set({status: 'error', checkedAt: now(), error: errorText(error)});
    }
    return {...state};
  }

  async function download() {
    const up = getUpdater();
    if (!up || state.status !== 'available' || state.installMode !== 'in-app') {
      return {ok: false, reason: 'not_available'};
    }
    cancellation = newCancellation();
    set({status: 'downloading', percent: 0, transferred: 0, total: 0, error: ''});
    try {
      await up.downloadUpdate(cancellation);
      set({status: 'downloaded', percent: 100});
      return {ok: true};
    } catch (error) {
      if (cancellation && cancellation.cancelled) {
        set({status: 'available', percent: 0, transferred: 0, total: 0});
        return {ok: false, reason: 'cancelled'};
      }
      log('[updates] download failed: ' + errorText(error));
      set({status: 'error', error: errorText(error)});
      return {ok: false, reason: 'failed'};
    } finally {
      cancellation = null;
    }
  }

  function cancel() {
    if (state.status !== 'downloading' || !cancellation) return {ok: false};
    cancellation.cancel();
    return {ok: true};
  }

  function launchInstaller(up) {
    if (platform === 'linux' && env.APPIMAGE) {
      // AppImageUpdater moves the image and can change its versioned filename.
      // Electron's relaunch waits for this process to release its instance lock.
      let execPath = env.APPIMAGE;
      const renamed = destination => { execPath = destination; };
      let installError = '';
      const onError = error => { installError = errorText(error); };
      up.on('appimage-filename-updated', renamed);
      up.on('error', onError);
      try {
        if (!up.install(true, false)) {
          return {ok: false, error: installError || "The installer couldn't be started"};
        }
        app.relaunch({execPath});
        return {ok: true};
      } catch (error) {
        return {ok: false, error: errorText(error)};
      } finally {
        up.removeListener('error', onError);
        up.removeListener('appimage-filename-updated', renamed);
      }
    }
    return new Promise(resolve => {
      let settled = false;
      let cancelGrace = null;
      const finish = result => {
        if (settled) return;
        settled = true;
        up.removeListener('error', onError);
        if (cancelGrace) cancelGrace();
        resolve(result);
      };
      const onError = error => finish({ok: false, error: errorText(error)});
      up.on('error', onError);
      let started = false;
      try { started = up.install(true, true); } catch (error) { onError(error); }
      if (settled) return;
      if (!started) { finish({ok: false, error: "The installer couldn't be started"}); return; }
      cancelGrace = after(INSTALLER_LAUNCH_GRACE_MS, () => finish({ok: true}));
    });
  }

  async function failInstall(up, reason, message) {
    log(`[updates] install stopped (${reason}): ${message}`);
    if (up && 'quitAndInstallCalled' in up) up.quitAndInstallCalled = false;
    set({status: 'downloaded', error: message});
    try { await resumeAfterFailedInstall(); } catch (error) { log('[updates] restart after the failed install failed: ' + errorText(error)); }
    return {ok: false, reason, error: message};
  }

  async function install() {
    const up = getUpdater();
    if (!up || state.status !== 'downloaded') return {ok: false, reason: 'not_downloaded'};
    set({status: 'installing', error: ''});
    try {
      if (await prepareInstall() === false) {
        set({status: 'downloaded', error: ''});
        return {ok: false, reason: 'cancelled'};
      }
    } catch (error) {
      return failInstall(up, 'prepare_failed', `VARIANT-1 couldn't get ready to install: ${errorText(error)}`);
    }
    log(`[updates] installing ${state.version}`);
    const launched = await launchInstaller(up);
    if (!launched.ok) return failInstall(up, 'install_failed', `The installer didn't start: ${launched.error}`);
    app.quit();
    return {ok: true};
  }

  async function openRelease() {
    await shell.openExternal(state.releaseUrl || RELEASES_URL);
    return {ok: true};
  }

  function start() {
    if (state.reason || timer) return;
    void check();
    timer = every(() => { void check(); }, CHECK_INTERVAL_MS);
    if (timer && typeof timer.unref === 'function') timer.unref();
  }

  function stop() {
    if (timer) stopEvery(timer);
    timer = null;
  }

  return {start, stop, check, download, cancel, install, openRelease, getState: () => ({...state})};
}

module.exports = {createUpdateService, installModeFor, CHECK_INTERVAL_MS, RELEASES_URL};
