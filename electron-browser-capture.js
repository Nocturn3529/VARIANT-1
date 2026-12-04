'use strict';
const {ipcMain, webContents} = require('electron');
const MAX_CAPTURE_WIDTH = 3840;
const MAX_CAPTURE_HEIGHT = 2160;

function readLayoutViewport() {
  const width = innerWidth, height = innerHeight;
  const scale = Number.isFinite(devicePixelRatio) && devicePixelRatio > 0 ? devicePixelRatio : 1;
  function rasterLength(axis, cssLength) {
    const nearest = Math.round(cssLength * scale);
    let low = Math.ceil((cssLength - 0.5) * scale);
    let high = Math.floor((cssLength + 0.5) * scale);
    if (low >= high || !Number.isSafeInteger(low) || !Number.isSafeInteger(high)) return nearest;
    while (low < high) {
      const middle = low + Math.floor((high - low) / 2);
      const threshold = (middle + 0.5) / scale;
      const query = '(min-' + axis + ': ' + threshold + 'px)';
      let matches;
      try {
        matches = globalThis.matchMedia(query).matches;
      } catch {
        return nearest;
      }
      if (typeof matches !== 'boolean') return nearest;
      if (matches) low = middle + 1;
      else high = middle;
    }
    return low;
  }
  return {
    width, height, scale,
    rasterWidth: rasterLength('width', width),
    rasterHeight: rasterLength('height', height),
  };
}

function registerBrowserCapture({getDeckWindow, isTrustedIpcSender, isNativeHost, getRetainedGuest, lendCaptureSurface, log = () => {}}) {
  ipcMain.handle('workbench:browser:capture', async (event, id) => {
    const deck = getDeckWindow();
    if (!isTrustedIpcSender(event, deck) || !Number.isSafeInteger(id)) return {ok:false, error:'untrusted_capture'};
    const guest = webContents.fromId(id);
    const retained = getRetainedGuest?.(id);
    const owner = retained?.owner || guest?.hostWebContents;
    const deny = (reason, guidance = 'Refresh this chat\'s browser state before capturing again') => {
      log(`[browser-capture] guest=${id} denied=${reason}`);
      return {ok:false, error:`browser_guest_not_owned: ${reason}. ${guidance}`};
    };
    if (!guest) return deny('guest_missing');
    if (guest.isDestroyed()) return deny('guest_destroyed');
    if (!owner) return deny('owner_missing');
    let release = () => {}, lent = false;
    if (retained) {
      if (retained.contents !== guest) return deny('retained_guest_mismatch');
      if (retained.owner !== event.sender) return deny('owner_mismatch');
      if (!retained.visible && lendCaptureSurface) {
        const surface = lendCaptureSurface(id);
        if (!surface) return deny('attachment_hidden', 'Open this chat\'s browser panel before capturing again');
        release = surface; lent = true;
      }
    } else {
      if (guest.getType() !== 'webview') return deny('unsupported_guest_type');
      if (owner !== deck?.webContents && !isNativeHost(owner)) return deny('foreign_owner');
    }
    const sameAttachment = () => {
      if (!retained) return guest.hostWebContents === owner;
      const current = getRetainedGuest?.(id);
      return current?.contents === guest && current.owner === owner && current.attachmentId === retained.attachmentId
        && current.host === retained.host && current.document === retained.document;
    };
    let changed = false;
    let abandoned = false;
    let capturedViewport;
    const throttled = guest.getBackgroundThrottling();
    if (retained && !retained.visible) guest.setBackgroundThrottling(false);
    const navigation = (_event, _url, inPlace, mainFrame) => { if (mainFrame && !inPlace) changed = true; };
    guest.on('did-start-navigation', navigation);
    let timer;
    try {
      const image = await Promise.race([
        (async () => {
          const measure = () => guest.executeJavaScript(`new Promise(resolve => {
            let frame, settled = false;
            const finish = () => {
              if (settled) return;
              settled = true; clearTimeout(timer); cancelAnimationFrame(frame);
              resolve((${readLayoutViewport.toString()})());
            };
            const timer = setTimeout(finish, 200);
            frame = requestAnimationFrame(() => {frame = requestAnimationFrame(finish);});
          })`);
          let viewport = await measure();
          for (let attempt = 0; lent && attempt < 10 && !(viewport?.width >= 1 && viewport?.height >= 1); attempt++) {
            if (abandoned) break;
            await new Promise(resolve => setTimeout(resolve, 50));
            viewport = await measure();
          }
          if (abandoned) throw new Error('browser_capture_cancelled');
          if (changed || guest.isDestroyed() || !sameAttachment()) throw new Error('browser_document_changed_during_capture');
          if (!viewport || !Number.isInteger(viewport.width) || !Number.isInteger(viewport.height)
            || viewport.width < 1 || viewport.width > MAX_CAPTURE_WIDTH || viewport.height < 1 || viewport.height > MAX_CAPTURE_HEIGHT) throw new Error('browser_capture_invalid_viewport');
          capturedViewport = viewport;
          const rect = {x:0, y:0, width:viewport.width, height:viewport.height};
          const zoom = guest.getZoomFactor();
          if (zoom !== 1) {
            const pixelsPerDip = viewport.scale / zoom;
            rect.width = Math.min(MAX_CAPTURE_WIDTH, Math.ceil(viewport.rasterWidth / pixelsPerDip));
            rect.height = Math.min(MAX_CAPTURE_HEIGHT, Math.ceil(viewport.rasterHeight / pixelsPerDip));
          }
          while (!abandoned) {
            if (changed || guest.isDestroyed() || !sameAttachment()) throw new Error('browser_document_changed_during_capture');
            try {
              return await guest.capturePage(rect, {stayHidden:true});
            } catch (error) {
              if (!/Current display surface not available for capture/.test(String(error?.message || error))) throw error;
              await new Promise(resolve => setTimeout(resolve, 50));
            }
          }
          throw new Error('browser_capture_cancelled');
        })(),
        new Promise((_, reject) => { timer = setTimeout(() => { abandoned = true; reject(new Error('browser_capture_timeout')); }, 6000); }),
      ]);
      if (changed || guest.isDestroyed() || !sameAttachment()) return {ok:false, error:'browser_document_changed_during_capture'};
      if (image.isEmpty()) return {ok:false, error:'browser_capture_empty'};
      const scale = Number.isFinite(capturedViewport.scale) && capturedViewport.scale > 0 ? capturedViewport.scale : 1;
      const png = image.toPNG();
      const width = png.readUInt32BE(16), height = png.readUInt32BE(20);
      const matchesCssSize = width === capturedViewport.width && height === capturedViewport.height;
      const matchesRasterSize = width === capturedViewport.rasterWidth && height === capturedViewport.rasterHeight;
      if (!matchesCssSize && !matchesRasterSize) {
        return {ok:false,error:'browser_capture_clipped: move or enlarge the browser panel, or request a smaller viewport'};
      }
      return {ok:true, image:png.toString('base64'), image_width:width, image_height:height,
        image_css_width:capturedViewport.width, image_css_height:capturedViewport.height, device_scale_factor:scale};
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      log(`[browser-capture] guest=${id} error=${message}`);
      return {ok:false, error:message};
    } finally {
      abandoned = true; clearTimeout(timer); release();
      if (!guest.isDestroyed()) {
        guest.removeListener('did-start-navigation', navigation);
        const current = getRetainedGuest?.(id);
        guest.setBackgroundThrottling(current ? !(current.visible || current.lent) : throttled);
      }
    }
  });
}
module.exports = {registerBrowserCapture};
