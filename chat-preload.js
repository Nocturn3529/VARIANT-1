'use strict';
const {contextBridge,ipcRenderer,webUtils}=require('electron');
contextBridge.exposeInMainWorld('variant1Deck',{
  nativeWindowControls: process.platform === 'darwin',
  chatWindowDraft: update => ipcRenderer.invoke('chat-window:draft', update),
  getBackendInfo:()=>ipcRenderer.invoke('chat-window:backendInfo'),
  getBackendStatus:()=>ipcRenderer.invoke('chat-window:backendStatus'),
  openMainWindow:()=>ipcRenderer.invoke('chat-window:openMain'),
  openDeckSettings:category=>ipcRenderer.invoke('chat-window:openSettings',category),
  openDeckUpdates:()=>ipcRenderer.invoke('chat-window:openUpdates'),
  onBackendStatus:callback=>{const listener=(_event,value)=>callback(value);ipcRenderer.on('backend:status',listener);return()=>ipcRenderer.removeListener('backend:status',listener);},
  pickFolder:()=>ipcRenderer.invoke('chat-window:pickFolder'),
  getPathForFile:file=>{try{return webUtils.getPathForFile(file);}catch{return ''; }},
  openExternal:url=>ipcRenderer.invoke('chat-window:external',url),
  minimize:()=>ipcRenderer.invoke('chat-window:control','minimize'),
  toggleMaximize:()=>ipcRenderer.invoke('chat-window:control','maximize'),
  close:()=>ipcRenderer.invoke('chat-window:control','close'),
});
