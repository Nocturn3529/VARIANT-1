'use strict';


const path = require('path');
const fs = require('fs');
const {randomUUID} = require('node:crypto');

/**
 * @param {object} opts
 * @param {string|(() => string)} opts.configPath fixed path or live getter
 * @param {(msg: string) => void} [opts.log]
 */
function createSettingsStore({ configPath, log }) {
  const cfg = () => (typeof configPath === 'function' ? configPath() : configPath);

  const record = value => value && typeof value === 'object' && !Array.isArray(value) ? value : {};

  function readSettings() {
    // Recover in memory. Keep the original file untouched during startup.
    let settings = {};
    try {
      settings = record(JSON.parse(fs.readFileSync(cfg(), 'utf-8')));
    } catch (err) {
      if (err.code !== 'ENOENT') log?.('Settings unavailable. Using startup defaults.');
    }
    const general = record(settings.general);
    const voice = record(settings.voice);
    delete general.projectRoot;
    return {
      ...settings,
      general: {...general, autoStart: general.autoStart === true, startHidden: general.startHidden === true},
      voice: {...voice, muted: voice.muted === true},
    };
  }

  function writeSettings(settings) {
    const configPathNow = cfg();
    const temporary = `${configPathNow}.${randomUUID()}.tmp`;
    let fd;
    let created = false;
    try {
      fs.mkdirSync(path.dirname(configPathNow), { recursive: true });
      const contents = JSON.stringify(settings, null, 2);
      fd = fs.openSync(temporary, 'wx', 0o600);
      created = true;
      fs.writeFileSync(fd, contents, 'utf-8');
      fs.fsyncSync(fd);
      fs.closeSync(fd); fd = undefined;
      fs.renameSync(temporary, configPathNow);
      created = false;
    } catch (err) {
      if (typeof log === 'function') log('Failed to write settings: ' + err.message);
      throw err;
    } finally {
      if (fd !== undefined) { try { fs.closeSync(fd); } catch (_) {  } }
      if (created) { try { fs.unlinkSync(temporary); } catch (_) {  } }
    }
  }

  return { readSettings, writeSettings };
}

module.exports = { createSettingsStore };
