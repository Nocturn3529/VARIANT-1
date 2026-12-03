"use strict";
const fs = require("node:fs");
const path = require("node:path");
const os = require("node:os");
const {spawnSync} = require("node:child_process");
const assert = require("node:assert/strict");
const {setTimeout: delay} = require("node:timers/promises");
const esbuild = require("esbuild");
const {inspectSrgbPng} = require("./native-screenshot-pixels");
const root = path.resolve(__dirname, "..");

function pdfData() {
  const stream = "BT /F1 18 Tf 50 740 Td (VARIANT-1 PDF preview check) Tj ET\n" +
    "q 0.878 0.063 0.878 rg 72 655 60 40 re f 0.125 0.816 0.125 rg 132 655 60 40 re f Q";
  const objects = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`];
  let pdf = "%PDF-1.4\n";
  const offsets = [];
  objects.forEach((body, index) => { offsets.push(pdf.length); pdf += `${index + 1} 0 obj\n${body}\nendobj\n`; });
  const xref = pdf.length;
  pdf += `xref\n0 6\n0000000000 65535 f \n${offsets.map(offset => `${String(offset).padStart(10, "0")} 00000 n \n`).join("")}trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return `data:application/pdf;base64,${Buffer.from(pdf).toString("base64")}`;
}

async function prepareRenderer(temp) {
  const deck = path.join(temp, "frontend/main-deck");
  fs.mkdirSync(deck, {recursive: true});
  const component = path.join(root, "frontend/main-deck/src/workbench/PdfPreview.tsx").replaceAll("\\", "/");
  await esbuild.build({stdin: {contents: `
    import {createRoot} from 'react-dom/client';
    import {PdfPreview} from ${JSON.stringify(component)};
    document.addEventListener('securitypolicyviolation', event => console.error('PDF_CSP', event.violatedDirective, event.blockedURI));
    document.getElementById('variant1-boot')?.remove();
    createRoot(document.getElementById('variant1-react-root')).render(<PdfPreview source={${JSON.stringify(pdfData())}} label="Sample PDF"/>);
  `, loader: "tsx", resolveDir: root}, jsx: "automatic", bundle: true, platform: "browser", format: "esm",
    outfile: path.join(deck, "renderer.js"), logLevel: "silent"});
  const html = fs.readFileSync(path.join(root, "frontend/main-deck/index.html"), "utf8")
    .replace('./dist/platform.css', './fixture.css').replace('./dist/platform.js', './renderer.js');
  fs.writeFileSync(path.join(deck, "index.html"), html);
  fs.writeFileSync(path.join(deck, "fixture.css"), 'html,body,#variant1-react-root,iframe {width:100%;height:100%;margin:0;border:0}');
}

function firstPageVisible(bitmap, width, height, viewport = {width, height}) {
  const scaleX = width / viewport.width, scaleY = height / viewport.height;
  if (viewport.width < 24 || Math.abs(scaleX - scaleY) > 0.01 || bitmap.length !== width * height * 4) return false;
  let matchingRows = 0;
  for (let y = 0; y < viewport.height; y += 2) {
    const row = Math.floor(y * scaleY) * width;
    let pink = 0, greenRun = 0, edge = 0;
    for (let x = 0; x < viewport.width; x++) {
      const offset = (row + Math.floor(x * scaleX)) * 4;
      const red = bitmap[offset], green = bitmap[offset + 1], blue = bitmap[offset + 2];
      const opaque = bitmap[offset + 3] === 255;
      if (opaque && Math.abs(red - 224) < 25 && Math.abs(green - 16) < 25 && Math.abs(blue - 224) < 25) {
        pink++; greenRun = 0; edge = 0;
      } else if (opaque && pink >= 10 && Math.abs(red - 32) < 25 && Math.abs(green - 208) < 25 && Math.abs(blue - 32) < 25) {
        if (++greenRun >= 10) break;
      } else if (++edge > 2 || greenRun || pink < 10) {
        pink = 0; greenRun = 0; edge = 0;
      }
    }
    matchingRows = greenRun >= 10 ? matchingRows + 1 : 0;
    if (matchingRows >= 4) return true;
  }
  return false;
}

function requireSuccessfulExit(result) {
  if (result.error) throw result.error;
  if (result.status !== 0 || result.signal) throw new Error('PDF fixture exited with ' + (result.signal || result.status));
}

async function runWindow(temp, screenshot) {
  const {app, BrowserWindow, protocol} = require('electron');
  const boot = require('../electron-app-boot');
  boot.applyGpuFlags(app);
  boot.registerVariant1Scheme(protocol);
  app.setPath('userData', path.join(temp, 'profile'));
  await app.whenReady();
  boot.registerVariant1Protocol(protocol, temp);
  const win = new BrowserWindow({show:false,width:760,height:800,webPreferences:{sandbox:true,contextIsolation:true,nodeIntegration:false,backgroundThrottling:false}});
  const errors = [];
  win.webContents.on('console-message', event => { if (/PDF_CSP|Error/.test(event.message || '')) errors.push(event.message); });
  await win.loadURL('variant1://app/frontend/main-deck/index.html');
  const [width, height] = win.getContentSize();
  const deadline = Date.now() + 20000;
  do {
    const png = (await win.webContents.capturePage()).toPNG();
    if (await inspectSrgbPng(win.webContents, png, firstPageVisible, {width, height})) {
      assert.deepEqual(errors, [], 'PDF rendering must respect the application CSP');
      fs.writeFileSync(screenshot, png);
      console.log('PDF preview rendered the two first-page markers through the production Blob frame.');
      app.quit();
      return;
    }
    await delay(150);
  } while (Date.now() < deadline);
  throw new Error('The PDF first-page markers were not painted. ' + errors.join('\n'));
}

async function runFixture() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-pdf-preview-'));
  try {
    await prepareRenderer(temp);
    const screenshot = path.join(require('./native-test-artifacts')('pdf'), 'frontend-pdf-preview.png');
    const env = {...process.env};
    delete env.ELECTRON_RUN_AS_NODE;
    const result = spawnSync(require('electron'), [__filename, temp, screenshot], {
      cwd:root, env, windowsHide:true, stdio:'inherit', timeout:45000, killSignal:'SIGKILL',
    });
    requireSuccessfulExit(result);
    assert.ok(fs.statSync(screenshot).size > 0, 'This run must retain its verified first-page image');
  } finally {
    assert.equal(path.dirname(temp), path.resolve(os.tmpdir()));
    assert.ok(path.basename(temp).startsWith('variant1-pdf-preview-'));
    fs.rmSync(temp, {recursive:true, force:true, maxRetries:5, retryDelay:150});
  }
}

if (require.main === module || (process.type === "browser" && process.argv[1] && path.resolve(process.argv[1]) === __filename)) {
  const run = process.versions.electron ? runWindow(...process.argv.slice(2)) : runFixture();
  run.catch(error => {
    console.error(error);
    process.exitCode = 1;
    if (process.versions.electron) require('electron').app.exit(1);
  });
}
module.exports = {firstPageVisible, requireSuccessfulExit};
