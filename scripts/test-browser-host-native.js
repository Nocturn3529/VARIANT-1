'use strict';
// Model-free diagnostic of the canonical renderer host and actual Electron guests.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawn} = require('node:child_process');
const root = path.resolve(__dirname, '..');
const forcedScale = Number(process.argv.find(value=>/^--capture-scale=(?:1|1\.25|1\.5|2)$/.test(value))?.split('=')[1]) || 0;
const workbenchOnly = process.argv.includes('--workbench');
const controlsOnly = process.argv.includes('--controls');
const panelsOnly = process.argv.includes('--panels');
const popupsOnly = process.argv.includes('--popups');
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-browser-host-'));
const out = require('./native-test-artifacts')(forcedScale ? 'browser-host-'+String(forcedScale).replace('.', '-')+'x' : 'browser-host');
fs.mkdirSync(out, {recursive: true});
(async () => {
  await require('./native-browser-fixture')(temp);
  fs.writeFileSync(path.join(temp,'preload.cjs'), `const {contextBridge,ipcRenderer}=require('electron');
    const opened=[]; let gate,release,held=false;
    contextBridge.exposeInMainWorld('browserFixture',{
      lastExternal:()=>opened.at(-1), hold:()=>{held=false;gate=new Promise(r=>{release=r})},
      held:()=>held, release:()=>{release();gate=null},
      snapshot:name=>ipcRenderer.invoke('fixture:snapshot',name),
    });
    contextBridge.exposeInMainWorld('variant1Deck', {
    workbenchBrowser:command=>ipcRenderer.invoke('workbench:browser:view',command),
    onWorkbenchBrowserEvent:cb=>{const listener=(_,event)=>cb(event);ipcRenderer.on('workbench:browser:event',listener);return()=>ipcRenderer.removeListener('workbench:browser:event',listener)},
    supportsNativeWindows:true, captureWorkbenchPreview:async id=>{const result=await ipcRenderer.invoke('workbench:browser:capture',id);if(gate){held=true;await gate}return result}, controlNativeWindow:(id,action,size)=>ipcRenderer.invoke('workbench:window:control',id,action,size),
    onNativeWindowClosed:cb=>{const fn=(_,id)=>cb(id);ipcRenderer.on('workbench:window:closed',fn);return()=>ipcRenderer.removeListener('workbench:window:closed',fn)},
    readWorkbenchDirectory:async root=>({ok:true,entries:[{name:'README.md',path:root+'/README.md',directory:false},{name:'changed.ts',path:root+'/changed.ts',directory:false},{name:'src',path:root+'/src',directory:true}]}),
    readWorkbenchFile:async file=>({ok:true,text:'fixture text',editable:true,dataUrl:file.endsWith('.pdf')?'data:application/pdf;base64,JVBERi0xLjQK':''}),
    getWorkbenchReviewFiles:async root=>({ok:true,root,files:[{path:'changed.ts',status:' M',added:1,removed:1}]}),
    getWorkbenchReviewDiff:async()=>({ok:true,diff:'@@ -1 +1 @@\\n-const visible = false;\\n+const visible = true;\\n'}),
    getWorkbenchGitStatus:async()=>({ok:true,root:'C:/Example',files:[{path:'README.md',status:' M'},{path:'Variant/changed.ts',status:'A '}]}),
    openExternal:async url=>{opened.push(url);return {ok:true}},
    getWorkbenchRoot:async()=>({ok:false}),log:message=>console.log(message)
  });`);
  fs.writeFileSync(path.join(temp,'main.cjs'), `
    const {app,BrowserWindow,protocol,screen,ipcMain}=require('electron');
    const {inspectSrgbPng,browserMarker}=require(${JSON.stringify(path.join(__dirname,'native-screenshot-pixels.js'))});
    const fs=require('node:fs'), http=require('node:http'), assert=require('node:assert/strict');
    const boot=require(${JSON.stringify(path.join(root,'electron-app-boot.js'))});
    const {createNativePopoutManager}=require(${JSON.stringify(path.join(root,'electron-native-popouts.js'))});
    boot.applyGpuFlags(app); boot.registerVariant1Scheme(protocol);
    app.setPath('userData',__dirname+(process.argv.some(arg=>arg.startsWith('--panel-run='))?'/panels':'/profile'));
    const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
    const panelRun=process.argv.find(arg=>arg.startsWith('--panel-run='));
    const restore=panelRun==='--panel-run=restore', portFile=__dirname+'/panel-port';
    const logs=[], previousReceipts=[]; let win, server, cover;
    app.whenReady().then(async()=>{
      boot.registerVariant1Protocol(protocol,${JSON.stringify(temp)});
      const {controlsPage,checkBrowserControls}=require(${JSON.stringify(path.join(__dirname,'check-browser-controls-native.js'))});
      server=http.createServer((req,res)=>{res.setHeader('Content-Type','text/html');res.end(req.url.split('?')[0]==='/controls' ? controlsPage : '<!doctype html><html><head><title>'+req.url+'</title></head><body style="background:#111;color:white;font:24px monospace"><h1>Native browser '+req.url+'</h1><button id="probe">Local button</button><input aria-label="Local input"><a href="#linked">Linked section</a><div style="position:fixed;left:680px;top:350px;width:40px;height:40px;background:white"> </div></body></html>');});
      await new Promise(resolve=>server.listen(restore?Number(fs.readFileSync(portFile,'utf8')):0,'127.0.0.1',resolve));
      if(panelRun&&!restore)fs.writeFileSync(portFile,String(server.address().port));
      const base='http://127.0.0.1:'+server.address().port;
      const security=boot.createWindowSecurity({getDeckWindow:()=>win,getMonitorWindow:()=>null,log:message=>logs.push(message)});
      const {hardenGuestContents}=security;
      if(panelRun) {
        security.registerGuestWebviewPolicy();
        security.configurePermissionHandlers();
      }
      win=new BrowserWindow({show:false,width:1240,height:820,webPreferences:{preload:${JSON.stringify(path.join(temp,'preload.cjs'))},sandbox:true,contextIsolation:true,nodeIntegration:false,webviewTag:true,backgroundThrottling:false}});
      const manager=createNativePopoutManager({appRoot:${JSON.stringify(root)},getDeckWindow:()=>win,isTrustedIpcSender:event=>event.sender===win.webContents,hardenAppWindow:()=>{},log:message=>logs.push(message)});
      manager.attach(win);
      const views=require(${JSON.stringify(path.join(root,'electron-browser-views.js'))}).createBrowserViewManager({getDeckWindow:()=>win,getNativeWindow:manager.getWindow,isTrustedIpcSender:event=>event.sender===win.webContents,hardenGuestContents,log:message=>logs.push(message)});
      require(${JSON.stringify(path.join(root,'electron-browser-capture.js'))}).registerBrowserCapture({getDeckWindow:()=>win,isTrustedIpcSender:event=>event.sender===win.webContents,isNativeHost:manager.isHost,getRetainedGuest:views.getGuest,lendCaptureSurface:views.lendCaptureSurface,log:message=>logs.push(message)});
      win.webContents.on('console-message',event=>{logs.push(event.message);console.log(event.message)});
      win.webContents.on('render-process-gone',(_,detail)=>console.error('E01_RENDERER_GONE',detail));
      const evaluate=expression=>win.webContents.executeJavaScript(expression,true);
      ipcMain.handle('fixture:snapshot',async(event,name)=>{
        assert.equal(event.sender,win.webContents);
        assert.ok(['layout-quad','history-match','history-older'].includes(name));
        fs.writeFileSync(${JSON.stringify(out)}+'/'+name+'.png',(await win.webContents.capturePage()).toPNG());
      });
      const command=value=>{console.log('E01_COMMAND',value.action,value.tab_id);return evaluate('window.e01.command('+JSON.stringify(value)+')')};
      const check=(result,label)=>{assert.equal(result.ok,true,label+': '+JSON.stringify(result));return result};
      const paintMarkerGreen='document.querySelector("[style*=fixed]").style.background="#00ff00"';
      let frameNumber=0;
      const readable=async(result,expected=[255,255,255])=>{
        assert.ok(result.viewport.width>=800&&result.viewport.height>=480,JSON.stringify(result.viewport));
        const png=Buffer.from(result.image,'base64');
        fs.writeFileSync(${JSON.stringify(out)}+'/frame-'+(++frameNumber)+'.png',png);
        assert.equal(png.readUInt32BE(16),result.image_width);assert.equal(png.readUInt32BE(20),result.image_height);
        const scaleX=result.image_width/result.viewport.width,scaleY=result.image_height/result.viewport.height;
        assert.ok(Math.abs(scaleX-scaleY)<0.01,'raster and CSS viewport preserve aspect ratio');
        const marker=await inspectSrgbPng(win.webContents,png,browserMarker,result.viewport,expected);
        assert.ok(marker.matches,'expected page marker '+expected+' with dark surroundings at its CSS coordinates: '+JSON.stringify(marker));
        return marker.center;
      };
      await win.loadURL('variant1://app/frontend/main-deck/index.html');
      win.showInactive(); console.log('E01_LOADED');
      await pause(500);
      if(panelRun) {
        await require(${JSON.stringify(path.join(__dirname,'check-browser-panels-native.js'))})({restore,win,views,evaluate,command,base,pause});
        return;
      }
      async function workbenchChecks() {
        const saved=await evaluate('window.e01.checkWorkbench('+JSON.stringify(base)+')');
        previousReceipts.push(...await evaluate('window.e01.receipts()'));
        const loaded=new Promise(resolve=>win.webContents.once('did-finish-load',resolve));
        win.webContents.reload();await loaded;
        await evaluate('window.e01.selectChat("workbench-A")');
        const restored=check(await command({action:'read',tab_id:saved.id,owner_chat_id:'workbench-A'}),'reopened retained page');
        assert.equal(restored.url,saved.url,'reopening the Deck loads the last committed page');
        console.log('Workbench ownership: keyboard, capture, committed URL, file preview kinds and monorepo badges passed');
      }
      const popupChecks=()=>require(${JSON.stringify(path.join(__dirname,'check-browser-popups-native.js'))})({command,evaluate,base,check,readable,views,win,pause});
      if (${popupsOnly}) {await popupChecks();return;}
      if (${workbenchOnly}) {await workbenchChecks();return;}
      if (${controlsOnly}) {await checkBrowserControls({command,evaluate,base});return;}
      // The agent shows this tab on purpose; later steps handle it as the user would.
      check(await command({action:'new_page',tab_id:'native-a',url:base+'/one',visible:true}),'new page');
      if (await evaluate('devicePixelRatio') === 1.25) {
        const {checkFractionalCapture} = require(${JSON.stringify(path.join(__dirname,'check-browser-capture-edges-native.js'))});
        await checkFractionalCapture({command,evaluate,views,deck:win.webContents,base,readable});
      }
      check(await command({action:'read',tab_id:'native-a'}),'read first page');
      check(await command({action:'evaluate',tab_id:'native-a',expression:'window.cloneProbe = 0'}),'initialize clone diagnostic');
      const cloneFailure=await command({action:'evaluate',tab_id:'native-a',expression:'(window.cloneProbe++, () => document.title)'});
      assert.equal(cloneFailure.ok,false,'an uninvoked function cannot cross the Electron result bridge');
      assert.equal(cloneFailure.code,'EVALUATION_RESULT_UNSERIALIZABLE');
      assert.match(String(cloneFailure.error),/Invoke function expressions/);
      assert.match(String(cloneFailure.error),/effects may already have occurred/);
      const cloneRecovery=check(await command({action:'evaluate',tab_id:'native-a',expression:'(() => ({title:document.title, calls:window.cloneProbe}))()'}),'explicit invocation recovery');
      assert.equal(cloneRecovery.value.title,'/one');
      assert.equal(cloneRecovery.value.calls,1,'a clone failure must not replay JavaScript effects');
      if(process.platform==='win32') {
        cover=new BrowserWindow({show:false,frame:false,...win.getBounds(),backgroundColor:'#333333',webPreferences:{sandbox:true,contextIsolation:true,nodeIntegration:false}});
        await cover.loadURL('about:blank');cover.showInactive();await pause(200);
      }
      const active=check(await command({action:'screenshot',tab_id:'native-a'}),'active capture');
      await readable(active);
      if(cover){cover.destroy();cover=null;console.log('Windows covered-window guest capture passed');}
      fs.writeFileSync(${JSON.stringify(path.join(out,'native-active.png'))},Buffer.from(active.image,'base64'));
      check(await command({action:'new_page',tab_id:'native-b',url:base+'/two'}),'second page');
      assert.equal(await evaluate('window.e01.group("native-a")'),await evaluate('window.e01.group("native-b")'),'new host tabs share the browser group');
      // Opened in the background: the user's tab stays in front, yet the hidden page captures.
      assert.equal(await evaluate('window.e01.active("native-a")'),'preview:native-a','a background tab does not replace the shown one');
      const hidden=check(await command({action:'screenshot',tab_id:'native-b'}),'background tab capture');
      assert.ok(hidden.state.url.endsWith('/two'));assert.equal(hidden.viewport.background,true);await readable(hidden);
      const sized=check(await command({action:'set_viewport',tab_id:'native-b',width:1024,height:640}),'background viewport');
      assert.deepEqual([sized.viewport.width,sized.viewport.height],[1024,640]);
      const sizedShot=check(await command({action:'screenshot',tab_id:'native-b'}),'background sized capture');
      assert.deepEqual([sizedShot.viewport.width,sizedShot.viewport.height],[1024,640],'requested viewport dimensions are CSS pixels');
      await readable(sizedShot);
      if (${forcedScale}) {
        assert.equal(sizedShot.viewport.device_scale_factor,${forcedScale});
        assert.deepEqual([sizedShot.image_width,sizedShot.image_height],[1024*${forcedScale},640*${forcedScale}],'PNG retains the native raster at the forced device scale');
        check(await command({action:'evaluate',tab_id:'native-b',expression:paintMarkerGreen}),'change hidden marker at requested scale');
        const changedShot=check(await command({action:'screenshot',tab_id:'native-b'}),'changed hidden marker at requested scale');
        assert.deepEqual([changedShot.image_width,changedShot.image_height],[sizedShot.image_width,sizedShot.image_height]);
        await readable(changedShot,[0,255,0]);
        console.log('Native capture',sizedShot.image_width,sizedShot.image_height,'pixels at scale',sizedShot.viewport.device_scale_factor);
        return;
      }
      // Real input reaches the hidden tab while the agent works it.
      const bgButton=check(await command({action:'read',tab_id:'native-b'}),'background read').elements.find(row=>row.name==='Local button').ref;
      check(await command({action:'evaluate',tab_id:'native-b',expression:'(()=>{window.bgClicks=0;document.querySelector("button").addEventListener("click",()=>window.bgClicks++);return true})()'}),'count background clicks');
      check(await command({action:'click',tab_id:'native-b',target:bgButton}),'background click');
      assert.equal(check(await command({action:'evaluate',tab_id:'native-b',expression:'window.bgClicks'}),'background clicks').value,1,'a background tab takes real input');
      assert.equal(await evaluate('window.e01.isHidden("native-b")'),true);
      console.log('Background (never shown) tab capture passed');
      const inactive=check(await command({action:'screenshot',tab_id:'native-a'}),'inactive tab capture');
      assert.ok(inactive.state.url.endsWith('/one'));
      await readable(inactive);
      const viewport=check(await command({action:'set_viewport',tab_id:'native-a',width:1280,height:720}),'explicit viewport');
      assert.equal(viewport.viewport.width,1280);assert.equal(viewport.viewport.height,720);
      await readable(check(await command({action:'screenshot',tab_id:'native-a'}),'explicit-size capture'));
      assert.equal((await command({action:'set_viewport',tab_id:'native-a',width:182,height:597})).code,'INVALID_VIEWPORT');
      await evaluate('[...document.querySelectorAll("[data-browser-expand]")].find(button=>button.closest(".workbench-pane-layer.is-active")).click(); true');await pause(150);
      const expanded=check(await command({action:'screenshot',tab_id:'native-a'}),'expanded capture');await readable(expanded);
      assert.equal(expanded.diagnostics.guest_generation,viewport.diagnostics.guest_generation,'expanding keeps the existing browser guest');
      await evaluate('[...document.querySelectorAll("[data-browser-expand]")].find(button=>button.getAttribute("aria-pressed")==="true").click(); true');await pause(100);
      await evaluate('window.e01.hide("native-a")'); await pause(80);
      check(await command({action:'screenshot',tab_id:'native-a'}),'hidden pane capture');
      // Background work never re-reveals a pane the user hid; only an explicit show does.
      assert.equal(await evaluate('window.e01.isHidden("native-a")'),true,'capturing a hidden pane leaves it hidden');
      check(await command({action:'activate_page',tab_id:'native-a',visible:true}),'explicit show');
      assert.equal(await evaluate('window.e01.isHidden("native-a")'),false,'visible:true shows the tab');
      const beforeTransfer=check(await command({action:'evaluate',tab_id:'native-a',expression:'(()=>{window.retainedMarker={value:17};document.querySelector("input").value="unsent text";return window.retainedMarker.value})()'}),'seed retained state');
      const referenceBefore=check(await command({action:'read',tab_id:'native-a'}),'reference before transfer').elements.find(row=>row.name==='Local button').ref;
      const generationBefore=(await command({action:'state',tab_id:'native-a'})).diagnostics.guest_generation;
      const group=await evaluate('window.e01.detach("native-a")'); await pause(600);
      check(await command({action:'read',tab_id:'native-a'}),'detached guest read');
      const retainedState=check(await command({action:'evaluate',tab_id:'native-a',expression:'({marker:window.retainedMarker?.value,draft:document.querySelector("input").value})'}),'retained state');assert.deepEqual(retainedState.value,{marker:17,draft:'unsent text'});assert.equal(retainedState.diagnostics.guest_generation,generationBefore);
      check(await command({action:'click',tab_id:'native-a',target:referenceBefore}),'pre-detach reference still resolves');
      console.log('E09_NATIVE_GEOMETRY',JSON.stringify({windows:BrowserWindow.getAllWindows().map(w=>({bounds:w.getBounds(),content:w.getContentBounds()})),display:screen.getPrimaryDisplay().workArea}));
      console.log('E09_GUEST_GEOMETRY',JSON.stringify(await command({action:'evaluate',tab_id:'native-a',expression:'({width:innerWidth,height:innerHeight,dpr:devicePixelRatio,screenX,screenY})'})));
      const detached=check(await command({action:'screenshot',tab_id:'native-a'}),'detached capture');await readable(detached);assert.equal(detached.viewport.width,1280);
      check(await command({action:'set_viewport',tab_id:'native-a',width:1024,height:640}),'resize detached browser');
      const resized=check(await command({action:'screenshot',tab_id:'native-a'}),'resized detached capture');await readable(resized);assert.equal(resized.viewport.width,1024);
      check(await command({action:'set_viewport',tab_id:'native-a',mode:'auto'}),'automatic detached viewport');
      BrowserWindow.getAllWindows().find(window=>window!==win && !window.isDestroyed()).setSize(1500,1000);await pause(200);
      const auto=check(await command({action:'screenshot',tab_id:'native-a'}),'automatic viewport follows native window resize');assert.ok(auto.viewport.width>1200);await readable(auto);
      check(await command({action:'set_viewport',tab_id:'native-a',width:1280,height:720}),'restore detached viewport');
      await evaluate('window.e01.dock()'); await pause(300);
      const docked=check(await command({action:'screenshot',tab_id:'native-a'}),'docked capture');await readable(docked);assert.equal(docked.viewport.width,1280);
      assert.deepEqual((await command({action:'evaluate',tab_id:'native-a',expression:'({marker:window.retainedMarker?.value,draft:document.querySelector("input").value})'})).value,{marker:17,draft:'unsent text'},'docking preserves page runtime/input');
      // Exercise capture while attachment/layout changes are still settling.
      // Each capture is a read; retained page effects and identity must survive.
      for(let transfer=0;transfer<4;transfer++) {
        await evaluate('window.e01.detach("native-a")');
        const freshDetached=check(await command({action:'screenshot',tab_id:'native-a'}),'immediate detached capture '+transfer);
        await readable(freshDetached);
        assert.equal(freshDetached.diagnostics.guest_generation,generationBefore);
        await evaluate('window.e01.dock()');
        const freshDocked=check(await command({action:'screenshot',tab_id:'native-a'}),'immediate docked capture '+transfer);
        await readable(freshDocked);
        assert.equal(freshDocked.diagnostics.guest_generation,generationBefore);
        assert.deepEqual((await command({action:'evaluate',tab_id:'native-a',expression:'({marker:window.retainedMarker?.value,draft:document.querySelector("input").value})'})).value,{marker:17,draft:'unsent text'});
      }
      console.log('Immediate browser attachment/capture race: retained generation, page state and complete frames passed');
      check(await command({action:'navigate',tab_id:'native-a',url:base+'/changed'}),'navigation');
      const changed=check(await command({action:'read',tab_id:'native-a'}),'read after navigation');
      assert.ok(changed.text.includes('/changed'));
      check(await command({action:'screenshot',tab_id:'native-a'}),'capture after navigation');
      assert.ok((await evaluate('window.e01.stackWithFiles("native-a")')).includes('files'));
      await pause(250);
      const stacked=check(await command({action:'read',tab_id:'native-a'}),'browser tabbed with Files');
      assert.ok(stacked.url.endsWith('/changed'));
      await evaluate('[...document.querySelectorAll("button")].find(button=>button.getAttribute("aria-label")==="Pop out browser").click(); true'); await pause(450);
      check(await command({action:'screenshot',tab_id:'native-a'}),'shared native host from Files group');
      assert.equal(await evaluate('Boolean(document.querySelector(".chat-workspace"))'),true,'Chat stays in the main window');
      await evaluate('window.e01.dock()'); await pause(250);
      check(await command({action:'close_page',tab_id:'native-b'}),'close page');
      assert.equal((await command({action:'read',tab_id:'native-b'})).code,'TAB_NOT_FOUND');
      assert.ok(!logs.some(line=>/E01_CSP|Uncaught|Unhandled|ResizeObserver loop/.test(line)),logs.join('\\n'));

      await evaluate('window.e01.selectChat("owner-a")');
      check(await command({action:'new_page',owner_chat_id:'owner-a',tab_id:'owned-a',url:base+'/owner-a'}),'owned create A');
      check(await command({action:'evaluate',owner_chat_id:'owner-a',tab_id:'owned-a',expression:'window.__ownershipSentinel = 37'}),'set retained page state');
      await evaluate('window.e01.selectChat("owner-b")');
      check(await command({action:'new_page',owner_chat_id:'owner-b',tab_id:'owned-b',url:base+'/owner-b'}),'owned create B');
      const inventory=check(await command({action:'tabs',owner_chat_id:'owner-a'}),'owned inventory');
      assert.deepEqual(inventory.tabs.map(t=>t.id),['owned-a']);
      assert.equal((await command({action:'read',owner_chat_id:'owner-b',tab_id:'owned-a'})).code,'TAB_NOT_FOUND');
      check(await command({action:'read',owner_chat_id:'owner-a',tab_id:'owned-a'}),'background owned read');
      const retained=check(await command({action:'evaluate',owner_chat_id:'owner-a',tab_id:'owned-a',expression:'window.__ownershipSentinel'}),'retained background state');
      assert.equal(retained.value ?? retained.result,37,'chat switch preserves live page state');
      check(await command({action:'evaluate',owner_chat_id:'owner-a',tab_id:'owned-a',expression:paintMarkerGreen}),'change hidden document pixels');
      const background=check(await command({action:'screenshot',owner_chat_id:'owner-a',tab_id:'owned-a'}),'background owned capture');
      assert.equal(background.diagnostics.end.visibility,'hidden','diagnostics report native hidden presentation');
      fs.writeFileSync(${JSON.stringify(path.join(out,'background-capture.png'))},Buffer.from(background.image,'base64'));
      const hiddenPixel=await readable(background,[0,255,0]);
      console.log('Background frame sRGB pixel',hiddenPixel,background.viewport);
      assert.equal((await command({action:'screenshot',owner_chat_id:'owner-b',tab_id:'owned-a'})).code,'TAB_NOT_FOUND','capture preserves foreign-chat refusal');
      const selected=await evaluate('document.querySelector(".history-item.active")?.dataset.sessionId');
      assert.equal(selected,'owner-b','background operation cannot switch foreground chat');
      await evaluate('window.e01.selectChat("owner-a")');
      check(await command({action:'read',owner_chat_id:'owner-a',tab_id:'owned-a'}),'restored owned read');
      const closeGroup=await evaluate('window.e01.detach("owned-a")');await pause(450);
      const guestBeforeClose=await evaluate('window.variant1Deck.workbenchBrowser({action:"call",tabId:"owned-a",method:"executeJavaScript",args:["1"]})');
      await evaluate('window.e01.closeWindow('+JSON.stringify(closeGroup)+')');await pause(200);
      assert.equal((await command({action:'read',owner_chat_id:'owner-a',tab_id:'owned-a'})).code,'TAB_NOT_FOUND','window X closes the browser tab rather than docking it');
      assert.equal(views.getGuest(guestBeforeClose.state.guestId),null,'window close destroys the native guest');
      assert.equal(await evaluate('document.querySelectorAll("[data-retained-browser=owned-a]").length'),0);
      await evaluate('window.e01.showProjects()');await pause(150);
      fs.writeFileSync(${JSON.stringify(path.join(out,'chat-projects.png'))},(await win.webContents.capturePage()).toPNG());
      console.log('Chat ownership native: two owners, filtered inventory, foreign-target rejection, background read and unchanged foreground passed');
      console.log('E01 native: ready/active/inactive/hidden/detached/docked/navigated/closed guests passed');
      console.log('E09 native: shared tabs, readable page pixels, viewport requests, in-place expansion, and retained detached/docked sizing passed');
      await workbenchChecks();
      await checkBrowserControls({command,evaluate,base});
      await popupChecks();
    }).catch(error=>{logs.push(error.stack||String(error));console.error(error);process.exitCode=1;}).finally(async()=>{
      if(win&&!win.isDestroyed()) {try{const last=await win.webContents.executeJavaScript('window.e01.receipts()');fs.writeFileSync(${JSON.stringify(path.join(out,'receipts.json'))},JSON.stringify([...previousReceipts,...last],null,2))}catch{}}
      fs.writeFileSync(${JSON.stringify(path.join(out,'native.log'))},logs.join('\\n'));
      if(cover&&!cover.isDestroyed())cover.destroy();
      if (panelRun && !restore && !process.exitCode) {
        app.on('window-all-closed',()=>{});
        app.on('before-quit',boot.createBeforeQuitHandler({
          closeDeck:()=>boot.closeDeckBeforeQuit(win), setQuitting:()=>{}, stopBackend:async()=>true,
          unregisterShortcuts:()=>{}, quit:()=>app.quit(), log:console.log,
        }));
        app.quit();
        return;
      }
      if(server) server.close(); app.exit(process.exitCode||0);
    });
  `);
  const args=forcedScale ? ['--force-device-scale-factor='+forcedScale] : [];
  args.push(path.join(temp,'main.cjs'));
  let output='';
  const runs = panelsOnly ? ['setup','restore'] : workbenchOnly || controlsOnly || popupsOnly || forcedScale ? [''] : ['','setup','restore'];
  for (const run of runs) {
    const child=spawn(require('electron'),run ? [...args,'--panel-run='+run] : args,{cwd:root,windowsHide:true,stdio:['ignore','pipe','pipe']});
    child.stdout.on('data',chunk=>{output+=chunk;process.stdout.write(chunk)});
    child.stderr.on('data',chunk=>{output+=chunk;process.stderr.write(chunk)});
    const timer=setTimeout(()=>child.kill(),60000);
    const code=await new Promise(resolve=>child.once('exit',resolve)); clearTimeout(timer);
    if (code!==0) {process.exitCode=1;break;}
  }
  fs.writeFileSync(path.join(out,'electron.log'),output);
})().catch(error=>{console.error(error);process.exitCode=1;}).finally(()=>{
  if(path.dirname(temp)===path.resolve(os.tmpdir())&&path.basename(temp).startsWith('variant1-browser-host-')) fs.rmSync(temp,{recursive:true,force:true,maxRetries:4,retryDelay:150});
});
