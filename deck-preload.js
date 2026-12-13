'use strict';


const { contextBridge, ipcRenderer, webUtils } = require('electron');

function mainDeckFeature(flag) {
  return typeof window !== 'undefined' && window === window.top && process.argv.includes(flag)
    && location.protocol === 'variant1:' && location.host === 'app' && location.pathname === '/frontend/main-deck/index.html'
    && Array.from(new URLSearchParams(location.search).keys()).every(key => key === 'view');
}

function desktopPermissionOnboarding() {
  if (!mainDeckFeature('--variant1-desktop-permission-onboarding')) return;
  const key = 'variant1.desktop-permission-onboarding';
  return {
    pending() {
      try { return window.localStorage.getItem(key) === null; } catch { return false; }
    },
    claim(requestId) {
      try {
        const profile = window.localStorage;
        if (profile.getItem(key) !== null) return false;
        profile.setItem(key, requestId);
        return true;
      } catch { return false; }
    },
    release(requestId) {
      try {
        const profile = window.localStorage;
        if (profile.getItem(key) === requestId) profile.removeItem(key);
      } catch {}
    },
  };
}

contextBridge.exposeInMainWorld('variant1Deck', {
  supportsNativeWindows: true,
  nativeWindowControls: process.platform === 'darwin',
  desktopPermissionOnboarding: desktopPermissionOnboarding(),
  modelSetupOwner: mainDeckFeature('--variant1-model-setup'),
  workbenchBrowser: command => ipcRenderer.invoke('workbench:browser:view', command),
  onWorkbenchBrowserEvent: callback => {
    const listener = (_event, value) => callback(value);
    ipcRenderer.on('workbench:browser:event', listener);
    return () => ipcRenderer.removeListener('workbench:browser:event', listener);
  },
  listChatWindows:()=>ipcRenderer.invoke('chat-window:list'),
  manageChatWindow:(id,action)=>ipcRenderer.invoke('chat-window:manage',id,action),
  onChatWindowsChanged:callback=>{const listener=(_event,value)=>callback(value);ipcRenderer.on('chat-window:changed',listener);return()=>ipcRenderer.removeListener('chat-window:changed',listener);},
  openChatWindow: (id, title, draft) => ipcRenderer.invoke("chat-window:open", id, title, draft),
  onReturnChatDraft: callback => {
    const listener = (_event, id, draft) => callback(id, draft);
    ipcRenderer.on("chat-window:return-draft", listener);
    return () => ipcRenderer.removeListener("chat-window:return-draft", listener);
  },
  captureWorkbenchPreview: id => ipcRenderer.invoke('workbench:browser:capture', id),
  controlNativeWindow: (id, action, size) => ipcRenderer.invoke('workbench:window:control', String(id), String(action), size),
  bindWorkbenchBrowser: (tabId, guestId, operationId) => ipcRenderer.invoke('workbench:browser:bind', tabId, guestId, operationId),
  workbenchDownloads: command => ipcRenderer.invoke('workbench:browser:downloads', command),
  onWorkbenchDownloads: callback => {
    const handler = (_event, rows) => callback(rows);
    ipcRenderer.on('workbench:browser:downloads', handler);
    return () => ipcRenderer.removeListener('workbench:browser:downloads', handler);
  },
  onNativeWindowClosed: (cb) => {
    const handler = (_event, id) => cb(String(id));
    ipcRenderer.on('workbench:window:closed', handler);
    return () => ipcRenderer.removeListener('workbench:window:closed', handler);
  },
  openMonitor: () => ipcRenderer.invoke('deck:openMonitor'),
  getBackendInfo: () => ipcRenderer.invoke('backend:getInfo'),
  getBackendStatus: () => ipcRenderer.invoke('backend:getStatus'),
  retryBackend: () => ipcRenderer.invoke('backend:retry'),
  onBackendStatus: cb => {const listener=(_event,payload)=>cb(payload);ipcRenderer.on('backend:status',listener);return()=>ipcRenderer.removeListener('backend:status',listener);},

  getSettings: () => ipcRenderer.invoke('settings:get'),
  getStartupStatus: () => ipcRenderer.invoke('settings:getStartupStatus'),
  getLaunchAtLogin: () => ipcRenderer.invoke('settings:getLaunchAtLogin'),
  setLaunchAtLogin: (on) => ipcRenderer.invoke('settings:setLaunchAtLogin', !!on),
  setStartHidden: (on) => ipcRenderer.invoke('settings:setStartHidden', !!on),

  pickFolder: () => ipcRenderer.invoke('dialog:pickFolder'),
  getPathForFile: (file) => {
    try { return webUtils.getPathForFile(file); } catch (_) { return ''; }
  },

  getAppInfo: () => ipcRenderer.invoke('app:getInfo'),
  openAppPath: (key) => ipcRenderer.invoke('app:openPath', String(key || '')),
  openLocalPath: (localPath) => ipcRenderer.invoke('localPath:open', localPath),
  openExternal: (url) => ipcRenderer.invoke('external:open', String(url || '')),
  checkForUpdates: () => ipcRenderer.invoke('update:check'),
  getUpdateState: () => ipcRenderer.invoke('update:getState'),
  openMainWindow: () => ipcRenderer.invoke('chat-window:openMain'),
  openDeckSettings: category => ipcRenderer.invoke('chat-window:openSettings', category),
  openDeckUpdates: () => ipcRenderer.invoke('chat-window:openUpdates'),
  downloadUpdate: () => ipcRenderer.invoke('update:download'),
  cancelUpdateDownload: () => ipcRenderer.invoke('update:cancel'),
  installUpdate: () => ipcRenderer.invoke('update:install'),
  openUpdateRelease: () => ipcRenderer.invoke('update:openRelease'),
  onUpdateState: callback => {
    const listener = (_event, value) => callback(value);
    ipcRenderer.on('update:state', listener);
    return () => ipcRenderer.removeListener('update:state', listener);
  },

  getWorkbenchRoot: () => ipcRenderer.invoke('workbench:root'),
  readWorkbenchDirectory: (localPath) => ipcRenderer.invoke('workbench:fs:readDir', localPath),
  readWorkbenchFile: (localPath) => ipcRenderer.invoke('workbench:fs:readFile', localPath),
  writeWorkbenchFile: (localPath, text, expectedMtimeMs, revision) => (
    ipcRenderer.invoke('workbench:fs:writeFile', localPath, text, expectedMtimeMs, revision)
  ),
  onCloseFocusedPane: callback => {
    const listener = (_event, tabId) => callback(tabId);
    ipcRenderer.on('deck:close-focused-pane', listener);
    return () => ipcRenderer.removeListener('deck:close-focused-pane', listener);
  },
  pasteInTerminal: () => ipcRenderer.invoke('workbench:terminal:paste'),
  confirmFileDiscard: message => ipcRenderer.sendSync('workbench:fs:confirmDiscard', message),
  renameWorkbenchPath: (localPath, name) => ipcRenderer.invoke('workbench:fs:rename', localPath, name),
  trashWorkbenchPath: (localPath) => ipcRenderer.invoke('workbench:fs:trash', localPath),
  revealWorkbenchPath: (localPath) => ipcRenderer.invoke('workbench:fs:reveal', localPath),
  watchWorkbenchPath: (localPath, options) => ipcRenderer.invoke('workbench:fs:watch', localPath, options),
  stopWorkbenchWatch: (id) => ipcRenderer.invoke('workbench:fs:unwatch', id),
  onWorkbenchPathChanged: (cb) => {
    const listener = (_event, payload) => cb(payload || {});
    ipcRenderer.on('workbench:fs:changed', listener);
    return () => ipcRenderer.removeListener('workbench:fs:changed', listener);
  },
  getWorkbenchGitStatus: (localPath) => ipcRenderer.invoke('workbench:git:status', localPath),
  chooseContextExportPath: format => ipcRenderer.invoke('context-export:choose-path', format),
  getWorkbenchGitBranches: (localPath, options) => ipcRenderer.invoke('workbench:git:branches', localPath, options || {}),
  getWorkbenchGitHistory: (localPath, options) => ipcRenderer.invoke('workbench:git:history', localPath, options || {}),
  getWorkbenchReviewFiles: (localPath, options) => ipcRenderer.invoke('workbench:git:review-files', localPath, options || {}),
  getWorkbenchReviewDiff: (localPath, filePath, options) => ipcRenderer.invoke('workbench:git:review-diff', localPath, filePath, options || {}),
  runWorkbenchGit: (action, localPath, options) => (
    ipcRenderer.invoke('workbench:git:run', action, localPath, options || {})
  ),


  onNavigate: cb => {
    const listener = (_event, view) => cb(view);
    ipcRenderer.on('deck:navigate', listener);
    return () => ipcRenderer.removeListener('deck:navigate', listener);
  },
  onVoiceToggle: (cb) => {
    const listener = () => cb();
    ipcRenderer.on('voice:toggle', listener);
    return () => ipcRenderer.removeListener('voice:toggle', listener);
  },
  minimize: () => ipcRenderer.send('deck:minimize'),
  toggleMaximize: () => ipcRenderer.send('deck:toggleMaximize'),
  close: () => ipcRenderer.send('deck:close'),

  log: (msg) => ipcRenderer.send('log', String(msg)),
});
