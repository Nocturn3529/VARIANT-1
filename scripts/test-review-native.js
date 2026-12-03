'use strict';
// Exercise the real Review IPC and renderer in an isolated repository/profile.
const fs=require('node:fs'),path=require('node:path'),os=require('node:os');
const {execFileSync,spawn}=require('node:child_process');
const {buildSync}=require('esbuild');
const root=path.resolve(__dirname,'..'),temp=fs.mkdtempSync(path.join(os.tmpdir(),'variant-review-native-'));
const repo=path.join(temp,'repo'),out=require('./native-test-artifacts')('review');
async function run() {
fs.mkdirSync(repo);
const gitEnv = Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.toUpperCase().startsWith('GIT_')));
Object.assign(gitEnv,{GIT_CONFIG_NOSYSTEM:'1',GIT_CONFIG_GLOBAL:path.join(temp,'empty.gitconfig'),GIT_TERMINAL_PROMPT:'0'});
fs.writeFileSync(gitEnv.GIT_CONFIG_GLOBAL,'');
delete gitEnv.ELECTRON_RUN_AS_NODE;
function git(args){return execFileSync('git',['-c','core.hooksPath='+ (process.platform==='win32'?'NUL':'/dev/null'),...args],{cwd:repo,env:gitEnv,windowsHide:true,encoding:'utf8'}).trim();}
git(['init','-q','-b','main']);git(['config','init.defaultBranch','main']);git(['config','user.name','Review fixture']);git(['config','user.email','fixture@example.invalid']);
const source=Array.from({length:130},(_,i)=>`const value${i+1} = ${i+1};`);
fs.writeFileSync(path.join(repo,'sample.ts'),source.join('\n')+'\n');git(['add','.']);git(['commit','-qm','Initial source']);
git(['checkout','-qb','feature']);
source[70]='const value71 = "reviewed";';fs.writeFileSync(path.join(repo,'sample.ts'),source.join('\n')+'\n');git(['commit','-qam','Improve source']);
git(['branch','reference']);
const featureOid=git(['rev-parse','HEAD']);
git(['checkout','-qb','side','main']);
const sideSource=Array.from({length:130},(_,i)=>`const value${i+1} = ${i+1};`);sideSource[70]='const value71 = "other branch";';
fs.writeFileSync(path.join(repo,'sample.ts'),sideSource.join('\n')+'\n');git(['commit','-qam','Independent branch edit']);const sideOid=git(['rev-parse','HEAD']);git(['checkout','-q','feature']);
source[95]='const value96 = "'+ 'working '.repeat(80)+'";';fs.writeFileSync(path.join(repo,'sample.ts'),source.join('\n')+'\n');
fs.mkdirSync(path.join(repo,'backend'));fs.writeFileSync(path.join(repo,'backend/new.ts'),'export const message = "New file";\n');
const renderer=path.join(temp,'renderer.js');
buildSync({stdin:{contents:`import React,{useState} from 'react';import {createRoot} from 'react-dom/client';import {createPortal} from 'react-dom';import {SurfaceDocumentContext} from './frontend/main-deck/src/ui/SurfaceDocument';import {ReviewPanel} from './frontend/main-deck/src/context/ReviewPanel';function Fixture(){const [owner,setOwner]=useState(document);window.detachReviewFixture=()=>{const child=window.open('about:blank','variant-review-test','width=850,height=620');child.document.write('<!doctype html><html><head><style>'+document.querySelector('style').textContent+'</style></head><body class="app-shell"><div id="root"></div></body></html>');child.document.close();window.fixtureChild=child;setOwner(child.document);};return createPortal(<SurfaceDocumentContext.Provider value={owner}><ReviewPanel directory={window.fixtureDirectory} chatId="native-review"/></SurfaceDocumentContext.Provider>,owner.getElementById('root'));}createRoot(document.getElementById('root')).render(<Fixture/>);`,resolveDir:root,loader:'tsx'},bundle:true,format:'iife',outfile:renderer,jsx:'automatic'});
const css=['design-system','workbench','refinement'].map(name=>fs.readFileSync(path.join(root,`frontend/main-deck/src/styles/${name}.css`),'utf8')).join('\n');
fs.writeFileSync(path.join(temp,'index.html'),`<!doctype html><html><head><meta charset="utf-8"><style>${css}\nhtml,body,#root{margin:0;height:100%;width:100%;background:#080909;}body{font-family:var(--font-ui);}</style></head><body class="app-shell"><div id="root"></div><script src="renderer.js"></script></body></html>`);
fs.writeFileSync(path.join(temp,'preload.cjs'),`const {contextBridge,ipcRenderer}=require('electron');contextBridge.exposeInMainWorld('fixtureDirectory',${JSON.stringify(repo)});contextBridge.exposeInMainWorld('variant1Deck',Object.fromEntries([['getWorkbenchGitStatus','status'],['getWorkbenchGitBranches','branches'],['getWorkbenchGitHistory','history'],['getWorkbenchReviewFiles','review-files'],['getWorkbenchReviewDiff','review-diff']].map(([name,channel])=>[name,(...args)=>ipcRenderer.invoke('workbench:git:'+channel,...args)])));`);
fs.writeFileSync(path.join(temp,'main.cjs'),`
const {app,BrowserWindow}=require('electron'),fs=require('node:fs'),assert=require('node:assert/strict');
app.setPath('userData',${JSON.stringify(path.join(temp,'profile'))});app.disableHardwareAcceleration();
let win,childWin;const pause=ms=>new Promise(r=>setTimeout(r,ms));
const run=async code=>{try{return await win.webContents.executeJavaScript(code);}catch(error){throw new Error(code+': '+error.message);}};
async function wait(code){for(let i=0;i<160;i++){if(await run(code))return;await pause(50);}throw new Error('Timeout: '+code+' '+await run('document.body.innerText')); }
const capture=async name=>fs.writeFileSync(${JSON.stringify(out)}+'/'+name,(await win.webContents.capturePage()).toPNG());
app.whenReady().then(async()=>{
 win=new BrowserWindow({show:false,width:1100,height:720,webPreferences:{preload:${JSON.stringify(path.join(temp,'preload.cjs'))},contextIsolation:true,sandbox:true}});
 win.webContents.on('did-create-window',child=>{childWin=child;});
 win.webContents.on('console-message',event=>{if(event.level==='error' || event.level===3)console.log('renderer:',event.message);});
 require(${JSON.stringify(path.join(root,'electron-deck-ipc.js'))}).registerDeckIpc({app,appRoot:${JSON.stringify(root)},getDeckWindow:()=>win,getMonitorWindow:()=>null,isTrustedIpcSender:(event,target)=>!!target && event.sender===target.webContents,readSettings:()=>({}),log:()=>{}});
 await win.loadFile(${JSON.stringify(path.join(temp,'index.html'))});win.showInactive();
 await wait('[...document.querySelectorAll(".workbench-diff__line.is-add code")].some(x=>x.textContent.length>500)');
 assert.equal(await run('document.querySelector(".workbench-review__files")===null'),true);
 assert.equal(await run('document.querySelector("textarea")===null'),true);
 assert.equal(await run('(()=>{const diff=document.querySelector(".workbench-review__diff"),probe=document.createElement("span");probe.style.color="var(--deck-canvas)";diff.append(probe);const canvas=getComputedStyle(probe).color;probe.remove();return getComputedStyle(diff).backgroundColor===canvas})()'),true,'Review diffs use the shared Deck canvas');
 await capture('review-diffs.png');
 await run('[...document.querySelectorAll("button")].find(x=>x.getAttribute("aria-label")==="Changed files").click()');
 assert.equal(await run('document.querySelector(".workbench-review__files").getBoundingClientRect().left>document.querySelector(".workbench-review__diff").getBoundingClientRect().left'),true);
 assert.equal(await run('document.querySelector(".workbench-review__folder").textContent.includes("backend")'),true);
 const scroll=await run('(()=>{const host=document.querySelector(".workbench-review__diff"),row=document.querySelector(".workbench-diff__line.is-add"),number=row.querySelector(".workbench-diff__new"),code=row.querySelector("code");const before=[number.getBoundingClientRect().left,code.getBoundingClientRect().left];host.scrollLeft=120;return {delta:host.scrollLeft,n:number.getBoundingClientRect().left-before[0],c:code.getBoundingClientRect().left-before[1]};})()');
 assert.ok(scroll.delta>0,'fixture is horizontally scrollable');assert.equal(scroll.n,-scroll.delta,'line numbers scroll with the code');assert.equal(scroll.c,-scroll.delta,'code and gutters move together');
 await pause(120);assert.equal(await run('document.querySelector(".workbench-review__diff").scrollLeft'),scroll.delta,'horizontal scroll remains stable after painting');
 await capture('review-horizontal-scroll.png');await run('document.querySelector(".workbench-review__diff").scrollLeft=0');
 const resize=await run('(()=>{const r=document.querySelector("[role=separator]").getBoundingClientRect();return {x:Math.round(r.left+r.width/2),y:200,width:document.querySelector(".workbench-review__files").getBoundingClientRect().width};})()');
 win.webContents.sendInputEvent({type:'mouseDown',x:resize.x,y:resize.y,button:'left',clickCount:1});win.webContents.sendInputEvent({type:'mouseMove',x:resize.x-100,y:resize.y});win.webContents.sendInputEvent({type:'mouseUp',x:resize.x-100,y:resize.y,button:'left',clickCount:1});
 await wait('document.querySelector(".workbench-review__files").getBoundingClientRect().width>'+resize.width);
 assert.equal(await run('document.querySelector(".workbench-review__files").getBoundingClientRect().width'),resize.width+100,'pointer drag expands the sidebar');
 win.setSize(400,620);await pause(150);
 assert.equal(await run('document.querySelector(".workbench-review__files").getBoundingClientRect().width<=document.querySelector(".workbench-review__body").clientWidth*.6'),true,'resize clamps the sidebar to its narrow-window cap');
 win.setSize(1100,720);await pause(150);
 await capture('review-sidebar.png');
 await run('document.querySelector(".workbench-review__scope").click()');
 await wait('!!document.querySelector("[data-commit-oid]")');await capture('review-scope.png');
 win.webContents.sendInputEvent({type:'mouseDown',x:900,y:600,button:'left',clickCount:1});win.webContents.sendInputEvent({type:'mouseUp',x:900,y:600,button:'left',clickCount:1});
 await wait('!document.querySelector("[data-deck-menu]")');
 await run('document.querySelector(".workbench-review__scope").click()');
 await run('document.querySelector("[data-commit-oid]").click()');
 await wait('document.querySelector(".workbench-review__scope").textContent.includes("1 commit") && !!document.querySelector(".workbench-diff__line.is-remove")');
 await run('document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true}))');
 await run('document.querySelector(".workbench-diff__expand").click()');
 await wait('document.querySelectorAll(".workbench-diff__line.is-context").length>15');await capture('review-context.png');
 await run('document.querySelector(".workbench-review__branch").click()');
 await run('[...document.querySelectorAll("[role=menuitemradio]")].find(x=>x.textContent==="reference").click()');
 await wait('document.querySelector(".workbench-review__branch").textContent.includes("reference")');
 await wait('document.querySelector(".workbench-review__scope").textContent.includes("All commits") && !!document.querySelector(".workbench-diff__line.is-remove")');
 assert.equal(await run('document.querySelector(".workbench-review__scope").textContent.includes("+1")'),true,'net branch counts are displayed');
 await run('document.querySelector(".workbench-review__scope").click()');
 await wait('!!document.querySelector("[data-commit-oid]")');
 await run('document.querySelector("[data-commit-oid]").click()');
 await run('document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true}))');
 await wait('!!document.querySelector(".workbench-diff__line.is-remove")');
 await run('document.querySelector(".workbench-review__branch").click()');
 await run('[...document.querySelectorAll("[role=menuitemradio]")].find(x=>x.textContent==="All branches").click()');
 await wait('[...document.querySelectorAll("[data-commit-oid]")].some(x=>x.dataset.commitOid===${JSON.stringify(sideOid)})');
 await run('[...document.querySelectorAll("[data-commit-oid]")].find(x=>x.dataset.commitOid===${JSON.stringify(featureOid)}).click()');
 await run('[...document.querySelectorAll("[data-commit-oid]")].find(x=>x.dataset.commitOid===${JSON.stringify(sideOid)}).click()');
 await wait('document.querySelectorAll(".workbench-review__commit-section").length===2');
 assert.equal(await run('document.querySelector(".workbench-review__scope").textContent.includes("+2")'),true,'selected-commit counts sum exact independent edits');
 await run('document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true}))');
 win.setSize(400,620);await pause(200);
 await run('[...document.querySelectorAll("button")].find(x=>x.getAttribute("aria-label")==="Changed files").click()');
 assert.equal(await run('document.querySelector(".workbench-review__toolbar").scrollWidth<=document.querySelector(".workbench-review__toolbar").clientWidth'),true,'narrow toolbar fits');
 await capture('review-narrow.png');
 const originalBranch=${JSON.stringify(git(['branch','--show-current']))};
 const branch=await run('window.variant1Deck.getWorkbenchGitStatus(window.fixtureDirectory)');assert.equal(branch.branch,originalBranch);
 await run('window.detachReviewFixture()');
 await wait('!!window.fixtureChild.document.querySelector(".workbench-review__scope")');
 await run('window.fixtureChild.document.querySelector(".workbench-review__scope").click()');
 await wait('!!window.fixtureChild.document.querySelector("[data-deck-menu]")');
 assert.ok(childWin,'detached renderer window exists');
 childWin.webContents.sendInputEvent({type:'mouseDown',x:700,y:500,button:'left',clickCount:1});childWin.webContents.sendInputEvent({type:'mouseUp',x:700,y:500,button:'left',clickCount:1});
 await wait('!window.fixtureChild.document.querySelector("[data-deck-menu]")');
 fs.writeFileSync(${JSON.stringify(out)}+'/review-detached.png',(await childWin.webContents.capturePage()).toPNG());
 console.log('Native Review: real IPC, branch net counts, all-branches history, independent selected patches, folder grouping, main/detached outside clicks, black surface and narrow layout passed');
}).catch(error=>{console.error(error);process.exitCode=1;}).finally(()=>app.exit(process.exitCode||0));
`);
const child=spawn(require('electron'),[path.join(temp,'main.cjs')],{cwd:root,env:gitEnv,windowsHide:true,stdio:'inherit'});
const timer = setTimeout(() => child.kill('SIGKILL'), 45000);
try {
  const code = await new Promise((resolve, reject) => { child.once('error', reject); child.once('exit', resolve); });
  if (code !== 0) throw new Error('Native Review fixture exited with ' + (child.signalCode || code));
} finally { clearTimeout(timer); }
}
run().finally(() => {
  const target = path.resolve(temp);
  if (path.dirname(target) === path.resolve(os.tmpdir()) && path.basename(target).startsWith('variant-review-native-')) {
    fs.rmSync(target,{recursive:true,force:true,maxRetries:4,retryDelay:150});
  }
}).catch(error => { console.error(error); process.exitCode = 1; });
