'use strict';

/**
 * Fail-soft app/tray icon resolution for Electron main.
 *
 * `new BrowserWindow({ icon })`, `new Tray(img)` and `app.dock.setIcon()`
 * decode synchronously on the main process. A missing, truncated, or
 * zero-byte image inside app.asar (an interrupted electron-builder run) must
 * never take the app down before its first window opens. Every candidate is
 * decoded eagerly; a candidate that throws or decodes to an empty image is
 * skipped exactly like a missing one, and callers fall through to the next
 * candidate or to the platform default icon.
 *
 * Node built-ins + electron only (scripts/test-packaged-files.js).
 */

const fs = require('fs');
const path = require('path');

/** Resolve Electron's nativeImage lazily so plain-Node tests can load this module. */
function defaultNativeImage() {
  try {
    const electron = require('electron');
    return electron && typeof electron === 'object' ? electron.nativeImage || null : null;
  } catch (_) {
    return null;
  }
}

/**
 * Decode a file into a non-empty NativeImage, or return null.
 * @param {string} filePath
 * @param {object} [nativeImage]
 */
function loadIconImage(filePath, nativeImage = defaultNativeImage()) {
  if (!filePath || !nativeImage || typeof nativeImage.createFromPath !== 'function') return null;
  try {
    if (!fs.statSync(filePath).isFile()) return null;
  } catch (_) {
    return null;
  }
  try {
    const img = nativeImage.createFromPath(filePath);
    if (!img || typeof img.isEmpty !== 'function' || img.isEmpty()) return null;
    return img;
  } catch (_) {
    return null;
  }
}

/**
 * First candidate that exists AND decodes; `{ path, image }` or null.
 * @param {readonly string[]} candidates
 * @param {object} [nativeImage]
 */
function resolveIcon(candidates, nativeImage = defaultNativeImage()) {
  for (const candidate of candidates) {
    const image = loadIconImage(candidate, nativeImage);
    if (image) return { path: candidate, image };
  }
  return null;
}

/**
 * Platform-aware candidate ladder for the app window icon. Branding assets
 * come first; the long-standing assets/tray artwork stays as the fallback.
 * @param {{appRoot: string, platform?: string}} opts
 */
function appIconCandidates({ appRoot, platform = process.platform }) {
  const branding = path.join(appRoot, 'assets', 'branding');
  const tray = path.join(appRoot, 'assets', 'tray');
  if (platform === 'win32') {
    return [
      path.join(branding, 'icon.ico'),
      path.join(tray, 'icon.ico'),
      path.join(branding, 'icon_256.png'),
      path.join(tray, 'icon_256.png'),
    ];
  }
  return [
    path.join(branding, 'icon_512.png'),
    path.join(tray, 'icon_256.png'),
    path.join(tray, 'icon_1024.png'),
  ];
}

/**
 * Validated window icon (NativeImage) or undefined — BrowserWindow treats a
 * missing icon as "use the executable's icon".
 * @param {{appRoot: string, platform?: string, nativeImage?: object}} opts
 */
function resolveWindowIcon({ appRoot, platform = process.platform, nativeImage = defaultNativeImage() }) {
  // macOS ignores BrowserWindow.icon; the .app bundle / Dock owns it.
  if (platform === 'darwin') return undefined;
  const found = resolveIcon(appIconCandidates({ appRoot, platform }), nativeImage);
  return found ? found.image : undefined;
}

/**
 * Validated tray icon, resized for the notification area. Never throws:
 * falls back to an empty image so Tray construction still succeeds.
 * @param {{appRoot: string, nativeImage?: object, size?: number}} opts
 */
function resolveTrayIcon({ appRoot, nativeImage = defaultNativeImage(), size = 18 }) {
  const tray = path.join(appRoot, 'assets', 'tray');
  const found = resolveIcon([
    path.join(tray, 'icon.png'),
    path.join(tray, 'icon_32.png'),
    path.join(tray, 'icon_64.png'),
  ], nativeImage);
  if (found) {
    try {
      const resized = found.image.resize({ width: size, height: size });
      if (resized && !resized.isEmpty()) return resized;
    } catch (_) { /* fall through to the decoded original */ }
    return found.image;
  }
  try {
    return nativeImage && typeof nativeImage.createEmpty === 'function' ? nativeImage.createEmpty() : undefined;
  } catch (_) {
    return undefined;
  }
}

/**
 * Only a development run replaces the Dock icon: a packaged .app already
 * carries the bundle icon (build.mac.icon), and overriding it with a flat PNG
 * at runtime hides it from macOS 26 Clear/Tinted Liquid Glass styling.
 * @param {{platform?: string, isPackaged: boolean}} opts
 */
function shouldOverrideDockIcon({ platform = process.platform, isPackaged, executable = process.execPath }) {
  const bundle = path.resolve(path.dirname(executable), '../..');
  return platform === 'darwin' && !isPackaged && path.basename(bundle) === 'Electron.app';
}

/**
 * Set the dev-run Dock icon when appropriate. Returns true when applied.
 * @param {{app: import('electron').App, appRoot: string, platform?: string, nativeImage?: object, log?: (line: string) => void}} opts
 */
function applyDockIcon({ app, appRoot, platform = process.platform, nativeImage = defaultNativeImage(), log }) {
  if (!app || !shouldOverrideDockIcon({ platform, isPackaged: !!app.isPackaged })) return false;
  if (!app.dock || typeof app.dock.setIcon !== 'function') return false;
  const icon = loadIconImage(path.join(appRoot, 'assets', 'branding', 'icon-mac.png'), nativeImage);
  if (!icon) return false;
  try {
    app.dock.setIcon(icon);
    return true;
  } catch (error) {
    if (typeof log === 'function') log(`[icon] dock icon skipped: ${String((error && error.message) || error)}`);
    return false;
  }
}

module.exports = {
  loadIconImage,
  resolveIcon,
  appIconCandidates,
  resolveWindowIcon,
  resolveTrayIcon,
  shouldOverrideDockIcon,
  applyDockIcon,
};
