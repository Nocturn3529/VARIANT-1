'use strict';
const fs = require('node:fs');
const path = require('node:path');
const esbuild = require('esbuild');

module.exports = async function buildNativeBrowserFixture(temp, entry = 'test-browser-host-native-entry.tsx') {
  const deck = path.join(temp, 'frontend/main-deck');
  const source = path.resolve(__dirname, '../frontend/main-deck');
  await esbuild.build({
    stdin:{
      contents:[
        'import "@xterm/xterm/css/xterm.css";',
        'import "../frontend/main-deck/src/styles/index.css";',
        'import ' + JSON.stringify('./' + entry) + ';',
        'document.getElementById("variant1-boot")?.remove();',
      ].join('\n'),
      resolveDir:__dirname,
    },
    outfile:path.join(deck, 'dist/platform.js'),
    bundle:true, jsx:'automatic', platform:'browser', format:'esm', target:'chrome136',
    loader:{'.woff2':'file'}, assetNames:'fonts/[name]', logLevel:'silent',
  });
  for (const name of ['index.html', 'popout.html']) {
    fs.copyFileSync(path.join(source, name), path.join(deck, name));
  }
};
