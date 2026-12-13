'use strict';
const {BaseWindow, BrowserWindow, WebContentsView, View, ipcMain} = require('electron');
const {isAllowedGuestUrl} = require('./electron-security');
const {randomUUID} = require('node:crypto');

const guestPreferences = {
  contextIsolation:true, nodeIntegration:false,
  sandbox:true, webSecurity:true, allowRunningInsecureContent:false, webviewTag:false,
};

function createBrowserViewManager({getDeckWindow, getNativeWindow, isTrustedIpcSender, hardenGuestContents, log = () => {}}) {
  const tabs = new Map(), owners = new Set(), hosts = new Set();
  let generation = 0;
  let paintHost = null;
  const key = (owner, tabId) => `${owner.id}:${tabId}`;
  const alive = value => value && !value.isDestroyed();
  function state(row) {
    const wc = row.view.webContents;
    return {tabId:row.tabId, partition:row.partition, guestId:wc.id, generation:row.generation, document:row.document,
      attachmentId:row.attachmentId, url:wc.getURL(), title:wc.getTitle(), loading:wc.isLoading(), ready:row.ready,
      canGoBack:wc.navigationHistory.canGoBack(), canGoForward:wc.navigationHistory.canGoForward(),
      zoomFactor:wc.getZoomFactor(), devToolsOpened:wc.isDevToolsOpened(), visible:row.visible,
      viewport:row.viewport, bounds:row.bounds};
  }
  function publish(row, event, details = {}) {
    if (!alive(row.owner) || !alive(row.view.webContents)) return;
    try { row.owner.send('workbench:browser:event', {tabId:row.tabId, guestId:row.view.webContents.id, event, details, state:state(row)}); }
    catch (error) { log('[browser-view] event: ' + error.message); }
  }
  // A fully clipped guest reports a zero viewport on macOS. Paint it in a
  // never-shown native host for the duration of background work. Keep row.host
  // as the logical attachment so capture ownership and transfer checks still apply.
  function mount(row, host) {
    if (row.mounted === host) return;
    row.clip.setVisible(false);
    if (alive(row.mounted)) row.mounted.contentView.removeChildView(row.clip);
    if (row.boundary && row.boundary !== host) {
      const boundary = row.boundary;
      row.boundary = null;
      if (alive(boundary)) boundary.destroy();
    }
    if (host) host.contentView.addChildView(row.clip);
    row.mounted = host;
    if (alive(paintHost) && host !== paintHost && !paintHost.contentView.children.length) {
      paintHost.destroy();
      paintHost = null;
    }
  }
  function park(row) {
    if (alive(row.view.webContents)) row.view.webContents.setBackgroundThrottling(true);
    row.clip.setVisible(false); row.visible = false;
    mount(row, null);
    row.host = null;
  }
  function destroy(row) {
    clearTimeout(row.leaseTimer);
    if (tabs.get(key(row.owner, row.tabId)) !== row) return;
    tabs.delete(key(row.owner, row.tabId));
    park(row);
    if (alive(row.view.webContents)) row.view.webContents.close({waitForBeforeUnload:false});
  }
  function watchOwner(owner) {
    if (owners.has(owner)) return;
    owners.add(owner);
    const clear = () => { for (const row of [...tabs.values()]) if (row.owner === owner) destroy(row); };
    owner.once('destroyed', () => { clear(); owners.delete(owner); });
    owner.on('render-process-gone', clear);
    owner.on('did-start-navigation', (_event, _url, inPlace, mainFrame) => { if (mainFrame && !inPlace) clear(); });
  }
  function watchHost(host) {
    if (hosts.has(host)) return;
    hosts.add(host);
    if (process.platform === 'darwin') {
      const refresh = () => {
        for (const row of tabs.values()) {
          if (row.host === host && row.visible && alive(host)) present(row, row.hiddenClip);
        }
      };
      host.on('show', refresh);
      host.on('restore', refresh);
    }
    host.once('closed', () => { hosts.delete(host); for (const row of tabs.values()) if (row.host === host) park(row); });
  }
  function create(owner, tabId, partition, popup = null) {
    const view = new WebContentsView(popup ? {webContents:popup} : {webPreferences:{...guestPreferences, partition}});
    const clip = new View();
    clip.addChildView(view); clip.setVisible(false);
    const row = {owner, tabId, partition, view, clip, host:null, mounted:null, attachmentId:'', generation:++generation,
      document:0, ready:false, visible:false, viewport:{width:800,height:480}, bounds:{x:0,y:0,width:0,height:0}};
    tabs.set(key(owner, tabId), row); watchOwner(owner);
    const wc = view.webContents;
    const dependents = new Set();
    hardenGuestContents(wc);
    wc.setWindowOpenHandler(({url, disposition}) => {
      if (!isAllowedGuestUrl(url) || !alive(owner)) return {action:'deny'};
      // A URL replay loses the opener, the initial about:blank document and
      // form submissions. Keep Chromium's child in the same sandboxed tab host.
      return {
        // The workbench closes transient children with their opener. Electron's
        // blanket teardown would also destroy independent noopener links.
        action:'allow', outlivesOpener:true,
        overrideBrowserWindowOptions:{webPreferences:{...guestPreferences, partition}},
        createWindow(options) {
          // A regular noopener link is independent and can be reopened like
          // any normal tab. Only a live popup depends on its opener.
          const transient = !!options.webContents.opener || disposition === 'new-window' || url === 'about:blank';
          const id = (transient ? 'popup:' : 'url:') + randomUUID();
          const child = create(owner, id, partition, options.webContents);
          if (transient) {
            dependents.add(child);
            child.view.webContents.once('destroyed', () => dependents.delete(child));
          }
          publish(row, 'popup-opened', {id, url, background:!row.visible || disposition === 'background-tab'});
          return child.view.webContents;
        },
      };
    });
    wc.on('did-start-navigation', (_event, url, isInPlace, isMainFrame) => {
      if (isMainFrame && !isInPlace) { row.document++; row.ready = false; }
      publish(row, 'did-start-navigation', {url,isInPlace,isMainFrame});
    });
    wc.on('dom-ready', () => { row.ready = true; publish(row, 'dom-ready'); });
    wc.on('did-navigate-in-page', (_event, url, isMainFrame) => publish(row, 'did-navigate-in-page', {url, isMainFrame}));
    for (const name of ['did-start-loading','did-stop-loading','did-navigate','page-title-updated','devtools-opened','devtools-closed']) {
      wc.on(name, () => publish(row, name));
    }
    wc.on('did-fail-load', (_event,errorCode,errorDescription,validatedURL,isMainFrame) => publish(row,'did-fail-load',{errorCode,errorDescription,validatedURL,isMainFrame}));
    wc.on('render-process-gone', (_event, details) => { row.ready = false; publish(row,'render-process-gone',details); });
    wc.on('context-menu', (_event, params) => publish(row,'context-menu',{params:{x:params.x,y:params.y,linkURL:params.linkURL,selectionText:params.selectionText}}));
    wc.on('console-message', event => {
      publish(row,'console-message',{level:event.level,message:event.message,line:event.lineNumber,sourceId:event.sourceId});
    });
    wc.once('destroyed', () => {
      // The opener can disappear before the renderer has adopted its child.
      for (const child of dependents) destroy(child);
      clearTimeout(row.leaseTimer);
      if (tabs.get(key(owner, tabId)) !== row) return;
      tabs.delete(key(owner,tabId));
      park(row);
      if (popup && alive(owner)) owner.send('workbench:browser:event', {tabId, event:'popup-closed'});
    });
    return row;
  }
  function geometry(command) {
    const rect = command.bounds, viewport = command.viewport;
    if (!rect || !['x','y','width','height'].every(k => Number.isFinite(rect[k]))
      || rect.width < 0 || rect.height < 0 || Object.values(rect).some(n => Math.abs(n) > 16384)) throw new Error('invalid_browser_bounds');
    if (!viewport || !Number.isFinite(viewport.width) || !Number.isFinite(viewport.height)
      || viewport.width < 1 || viewport.width > 3840 || viewport.height < 1 || viewport.height > 2160) throw new Error('invalid_browser_viewport');
    const scroll = command.scroll || {x:0,y:0};
    if (![scroll.x,scroll.y].every(n => Number.isFinite(n) && n >= 0 && n <= 16384)) throw new Error('invalid_browser_scroll');
    return {bounds:Object.fromEntries(['x','y','width','height'].map(k=>[k,Math.round(rect[k])])),
      viewport:{width:Math.round(viewport.width),height:Math.round(viewport.height)}, scroll};
  }
  function layout(row, dimensions, visible) {
    const {bounds,viewport,scroll} = dimensions;
    const size = row.host.getContentBounds();
    const x = Math.max(0,bounds.x), y = Math.max(0,bounds.y);
    const clipped = {x,y,width:Math.max(0,Math.min(size.width,bounds.x+bounds.width)-x),
      height:Math.max(0,Math.min(size.height,bounds.y+bounds.height)-y)};
    const guest = {x:-Math.round(scroll.x)+Math.min(0,bounds.x),y:-Math.round(scroll.y)+Math.min(0,bounds.y),...viewport};
    row.bounds = bounds; row.viewport = viewport; row.hiddenClip = clipped; row.guestBounds = guest;
    row.visible = visible !== false && clipped.width > 0 && clipped.height > 0;
    present(row, row.visible ? clipped : null);
  }
  // On macOS an oversized native Chromium surface paints outside its parent
  // View. A borderless child of the same window supplies a real clipping edge.
  // Keep input and screenshots in the original, unscaled page coordinates.
  function clippedHost(row, clip, guest) {
    const parent = row.host;
    if (process.platform !== 'darwin' || !clip || !parent.isVisible() || parent.isMinimized()
      || (guest.x >= 0 && guest.y >= 0 && guest.x + guest.width <= clip.width
        && guest.y + guest.height <= clip.height)) return parent;
    const origin = parent.getContentBounds();
    const bounds = {...clip, x:origin.x + clip.x, y:origin.y + clip.y};
    if (!alive(row.boundary)) {
      row.boundary = new BaseWindow({parent, ...bounds, show:false, frame:false, hasShadow:false,
        roundedCorners:false, skipTaskbar:true, movable:false, resizable:false, closable:false,
        minimizable:false, maximizable:false, fullscreenable:false});
    } else {
      const old = row.boundary.getBounds();
      if (Object.keys(bounds).some(key => old[key] !== bounds[key])) row.boundary.setBounds(bounds, false);
    }
    return row.boundary;
  }
  function present(row, clip) {
    const lent = !clip && row.lent > 0;
    if (lent && !alive(paintHost)) {
      const {x,y} = row.host.getContentBounds();
      paintHost = new BaseWindow({show:false, focusable:false, skipTaskbar:true, frame:false, x, y, ...row.viewport});
    }
    const guest = lent ? {x:0,y:0,...row.viewport} : row.guestBounds || row.view.getBounds();
    const host = lent ? paintHost : clippedHost(row, clip, guest);
    mount(row, host);
    if (!clip && !lent) row.clip.setVisible(false);
    const bounds = row.boundary ? {...clip,x:0,y:0} : clip
      || (lent ? {x:0,y:0,...row.viewport} : row.hiddenClip || {x:0,y:0,width:0,height:0});
    if (JSON.stringify(row.view.getBounds()) !== JSON.stringify(guest)) row.view.setBounds(guest);
    if (JSON.stringify(row.clip.getBounds()) !== JSON.stringify(bounds)) row.clip.setBounds(bounds);
    if (clip || lent) row.clip.setVisible(true);
    if (row.boundary && !row.boundary.isVisible()) row.boundary.showInactive();
    row.view.webContents.setBackgroundThrottling(!clip && !lent);
  }
  async function lease(row, ms) {
    if (row.visible || !alive(row.host)) return;
    clearTimeout(row.leaseTimer);
    row.leaseTimer = setTimeout(() => {
      row.leaseTimer = null; row.leased = false; row.lent -= 1;
      if (!row.visible && alive(row.view.webContents) && alive(row.host)) present(row, null);
    }, ms);
    if (row.leased) return;
    row.leased = true; row.lent = (row.lent || 0) + 1;
    present(row, null);
    for (let attempt = 0; attempt < 20; attempt++) {
      const width = await row.view.webContents.executeJavaScript('innerWidth').catch(() => 0);
      if (width > 0 || !row.leased) return;
      await new Promise(resolve => setTimeout(resolve, 25));
    }
  }
  function lendCaptureSurface(guestId) {
    const row = [...tabs.values()].find(item => alive(item.view.webContents) && item.view.webContents.id === guestId);
    if (!row) return null;
    if (row.visible) return () => {};
    if (!alive(row.host)) return null;
    row.lent = (row.lent || 0) + 1;
    present(row, null);
    let returned = false;
    return () => {
      if (returned) return;
      returned = true;
      row.lent -= 1;
      if (!row.visible && alive(row.view.webContents) && alive(row.host)) present(row, null);
    };
  }
  async function call(row, method, args) {
    const wc = row.view.webContents;
    if (!Array.isArray(args)) throw new Error('invalid_browser_arguments');
    if (method === 'loadURL') {
      if (!isAllowedGuestUrl(args[0])) throw new Error('invalid_browser_url');
      return wc.loadURL(args[0]);
    }
    if (method === 'executeJavaScript') {
      if (typeof args[0] !== 'string' || args[0].length > 4*1024*1024) throw new Error('invalid_browser_script');
      return wc.executeJavaScript(args[0], args[1] === true);
    }
    if (method === 'goBack' || method === 'goForward') return wc.navigationHistory[method]();
    const methods = new Set(['reload','reloadIgnoringCache','stop','sendInputEvent','focus','openDevTools','closeDevTools',
      'getZoomFactor','setZoomFactor','inspectElement','findInPage','stopFindInPage','insertText','copy','cut','paste','selectAll']);
    if (!methods.has(method)) throw new Error('unsupported_browser_method');
    const value = await wc[method](...args);
    if (method === 'setZoomFactor') publish(row,'zoom-changed');
    return value;
  }
  async function command(event, input) {
    let row;
    try {
      if (!isTrustedIpcSender(event,getDeckWindow()) || typeof input?.tabId !== 'string' || !input.tabId || input.tabId.length > 512) throw new Error('untrusted_browser_request');
      const owner = event.sender;
      row = tabs.get(key(owner,input.tabId));
      if (input.action === 'attach') {
        if (typeof input.attachmentId !== 'string' || !input.attachmentId || input.attachmentId.length > 256) throw new Error('invalid_browser_attachment');
        const host = input.windowId ? getNativeWindow(input.windowId,owner) : BrowserWindow.fromWebContents(owner);
        if (!alive(host)) throw new Error('browser_host_unavailable');
        const dimensions = geometry(input);
        if (!row && input.tabId.startsWith('popup:')) return {ok:false,code:'GUEST_REPLACED',error:'popup_closed'};
        if (!row && !isAllowedGuestUrl(input.url)) throw new Error('invalid_browser_url');
        const created = !row;
        // In-memory only. The owner stays fixed across attach, Dock and
        // child windows. Never open the historical shared persistent profile.
        const chat = input.ownerChatId;
        if (typeof chat !== 'string' || chat.length > 512) throw new Error('invalid_browser_owner');
        const partition = chat ? 'variant1-preview-chat-' + Buffer.from(chat, 'utf8').toString('hex') : 'variant1-preview-unowned';
        if (row && row.partition !== partition) throw new Error('browser_owner_mismatch');
        if (!row) row = create(owner,input.tabId,partition);
        if (row.host !== host) { park(row); row.host = host; watchHost(host); }
        row.attachmentId = input.attachmentId;
        layout(row,dimensions,input.visible);
        if (created) void row.view.webContents.loadURL(input.url).catch(error=>log('[browser-view] initial navigation: '+error.message));
        return {ok:true,created,state:state(row)};
      }
      if (!row || !alive(row.view.webContents)) return {ok:false,code:'GUEST_REPLACED',error:'browser_tab_not_found'};
      if (input.action === 'layout' || input.action === 'detach') {
        if (input.attachmentId !== row.attachmentId) return {ok:false,error:'stale_browser_attachment'};
        if (input.action === 'detach') { park(row); row.attachmentId = ''; }
        else { if (!alive(row.host)) throw new Error('browser_host_unavailable'); layout(row,geometry(input),input.visible); }
        return {ok:true,state:state(row)};
      }
      if (input.action === 'destroy') { destroy(row); return {ok:true}; }
      if (input.action === 'state') return {ok:true,state:state(row)};
      if (input.action === 'lease') {
        await lease(row, Math.min(10000, Math.max(250, Number(input.ms) || 2000)));
        return {ok:true,state:state(row)};
      }
      if (input.action === 'call') {
        const value = await call(row,input.method,input.args || []);
        return {ok:true,value:value === undefined ? null : value,state:alive(row.view.webContents) ? state(row) : null};
      }
      throw new Error('unknown_browser_action');
    } catch (error) {
      if (row && (!alive(row.view.webContents) || row.view.webContents.isCrashed?.())) {
        return {ok:false,code:'GUEST_STOPPED',error:'Browser renderer stopped'};
      }
      return {ok:false,error:String(error.message || error)};
    }
  }
  ipcMain.handle('workbench:browser:view',command);
  // Native guest clicks need not update the Deck document's activeElement.
  function focusedBrowser(window) {
    if (!window) return;
    for (const row of tabs.values()) {
      if (!row.visible || !alive(row.view.webContents)) continue;
      if (row.boundary === window || (row.host === window && row.view.webContents.isFocused())) {
        return {host: row.host, tabId: row.tabId};
      }
    }
  }
  return {command, lendCaptureSurface, focusedBrowser, getGuest(id) {
    const row = [...tabs.values()].find(row=>row.view.webContents.id === id && alive(row.view.webContents));
    return row ? {contents:row.view.webContents, owner:row.owner, host:row.host, tabId:row.tabId,
      attachmentId:row.attachmentId, visible:row.visible, lent:row.lent > 0, document:row.document} : null;
  }, dispose() { for (const row of [...tabs.values()]) destroy(row); ipcMain.removeHandler('workbench:browser:view'); }};
}
module.exports = {createBrowserViewManager};
