'use strict';


const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('variant1Monitor', {
  nativeWindowControls: process.platform === 'darwin',
  controlWindow: (action) => ipcRenderer.invoke('monitor:window', String(action)),
  getLogHistory: () => ipcRenderer.invoke('logs:getHistory'),

  clearLogs: () => ipcRenderer.invoke('logs:clear'),

  copyLogs: () => ipcRenderer.invoke('logs:copy'),

  openLogFolder: () => ipcRenderer.invoke('logs:openFolder'),

  onLogLine: (cb) => {
    const handler = (_e, line, sequence) => {
      if (typeof cb === 'function' && line != null) cb(String(line), sequence);
    };
    ipcRenderer.on('logs:line', handler);
    return () => ipcRenderer.removeListener('logs:line', handler);
  },

  close: () => ipcRenderer.send('monitor:close'),
});
