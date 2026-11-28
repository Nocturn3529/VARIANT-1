'use strict';

/**
 * System tray icon + context menu for VARIANT-1.
 */

const { Tray, Menu, nativeImage } = require('electron');
const { resolveTrayIcon } = require('./electron-app-icon');

/**
 * @param {object} deps
 * @param {string} deps.appRoot
 * @param {() => void} deps.openDeckWindow
 * @param {() => void} deps.openMonitor
 * @param {() => void} deps.quitApp
 */
function createTray(deps) {
  const {
    appRoot,
    openDeckWindow,
    openMonitor,
    quitApp,
  } = deps;

  function buildTrayIcon() {
    // Fail-soft: a missing or undecodable icon yields an empty image, never a throw.
    return resolveTrayIcon({ appRoot, nativeImage, size: 18 });
  }

  const tray = new Tray(buildTrayIcon());
  tray.setToolTip('VARIANT-1');

  const contextMenu = Menu.buildFromTemplate([
    {
      label: 'Open Main Deck',
      click: () => openDeckWindow('chat'),
    },
    {
      label: 'Settings…',
      click: () => openDeckWindow('settings'),
    },
    { type: 'separator' },
    {
      label: 'Live Logs…',
      click: () => openMonitor(),
    },
    { type: 'separator' },
    {
      label: 'Quit VARIANT-1',
      click: () => quitApp(),
    },
  ]);

  tray.setContextMenu(contextMenu);
  tray.on('click', () => openDeckWindow('chat'));
  return tray;
}

module.exports = { createTray };
