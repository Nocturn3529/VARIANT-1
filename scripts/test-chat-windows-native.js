'use strict';
// Isolated desktop UI + protocol fixture; no Python backend or model requests.
const fs=require('node:fs'),path=require('node:path'),os=require('node:os');
const {spawn}=require('node:child_process');
const root=path.resolve(__dirname,'..'),temp=fs.mkdtempSync(path.join(os.tmpdir(),'variant1-chat-windows-'));
const out = require('./native-test-artifacts')('chat-windows');
fs.writeFileSync(path.join(temp,'preload.cjs'),`const {contextBridge,ipcRenderer}=require('electron');contextBridge.exposeInMainWorld('variant1Deck',{
 tryChildPicker:()=>ipcRenderer.invoke('chat-window:pickFolder'),
 listChatWindows:()=>ipcRenderer.invoke('chat-window:list'),manageChatWindow:(id,action)=>ipcRenderer.invoke('chat-window:manage',id,action),
 onChatWindowsChanged:cb=>{const listener=(_e,value)=>cb(value);ipcRenderer.on('chat-window:changed',listener);return()=>ipcRenderer.removeListener('chat-window:changed',listener);},
 getBackendInfo:()=>ipcRenderer.invoke('test:backend'),openChatWindow:(id,title,draft)=>ipcRenderer.invoke('chat-window:open',id,title,draft),
 onReturnChatDraft:cb=>{const listener=(_e,id,input)=>cb(id,input);ipcRenderer.on('chat-window:return-draft',listener);return()=>ipcRenderer.removeListener('chat-window:return-draft',listener);},
 getAppInfo:()=>ipcRenderer.invoke('app:getInfo'),getUpdateState:()=>ipcRenderer.invoke('update:getState'),
 onNavigate:cb=>{const listener=(_e,view)=>cb(view);ipcRenderer.on('deck:navigate',listener);return()=>ipcRenderer.removeListener('deck:navigate',listener);}
});`);
fs.writeFileSync(path.join(temp,'main.cjs'),`
const {app,BrowserWindow,ipcMain,protocol}=require('electron');
const {WebSocketServer}=require(${JSON.stringify(require.resolve('ws'))});
const fs=require('node:fs'),assert=require('node:assert/strict');
const boot=require(${JSON.stringify(path.join(root,'electron-app-boot.js'))});
boot.applyGpuFlags(app);boot.registerVariant1Scheme(protocol);app.setPath('userData',${JSON.stringify(path.join(temp,'profile'))});
const pause=ms=>new Promise(r=>setTimeout(r,ms));let main,monitor,manager,server;const frames=[],sockets=[];
async function wait(win,expression){for(let i=0;i<400;i++){if(await win.webContents.executeJavaScript(expression))return;await pause(50);}throw new Error('Timed out: '+expression);}
app.whenReady().then(async()=>{
 app.on("browser-window-created",(_event,win)=>win.webContents.on("console-message",event=>console.log("CHAT_TEST_CONSOLE",event.message)));
 boot.registerVariant1Protocol(protocol,${JSON.stringify(root)});
 server=new WebSocketServer({port:0,host:'127.0.0.1'});await new Promise(r=>server.once('listening',r));
 const info={port:server.address().port,token:'isolated-test'};
 server.on('connection',(socket,request)=>{
  const url=new URL(request.url,'http://localhost'),role=url.searchParams.get('view_role'),pinned=url.searchParams.get('view_chat_id');
  sockets.push({socket,role,pinned});let sid=pinned||'main-a';
  const send=value=>socket.send(JSON.stringify(value));
  const session=()=>({id:sid,title:sid==='main-a'?'Main chat':'Detached chat',messages:[],runtime:{busy:false,mutation_toggle_available:true,kernel:{state:'idle',generation:1}}});
  socket.on('message',raw=>{const m=JSON.parse(String(raw));frames.push({role,...m});
   if(m.type==='kernel:inventory:get')send({type:'kernel:inventory:result',request_id:m.request_id,items:[{chat_id:sid,title:sid,state:'ready',generation:1,busy:true,current_cell:sid==='chat-b'?{label:'Working with data'}:null,queued_cells:sid==='chat-b'?2:0}]});
   if(m.type==='chat:sessions')send({type:'chat:sessions',active_id:'main-a',items:[{id:'main-a',title:'Main chat',project:{root:'C:/Example/Project',name:'Project'}},{id:'chat-b',title:'Detached chat'},{id:'chat-c',title:'Third chat'}]});
   if(m.type==='model:options')send({type:'model:options',session_id:m.id,request_id:m.request_id,providers:[{id:'local',name:'Local',mode:'local',models:['fixture']}]});
   if(m.type==='chat:context')send({type:'chat:context',session_id:m.id,status:'ready',cached_input_tokens:m.id==='chat-b'?460:0,cached_input_tokens_reported:true});
   if(m.type==='chat:runtime:mutation:set')send({type:'chat:runtime:mutation:set:done',id:m.id,request_id:m.request_id,enabled:m.enabled,effective_enabled:m.enabled,authority_revision:1});
   if(m.type==='chat:session:get')send({type:'chat:session',session:session()});
   if(m.type==='chat:session:switch'){sid=m.id;send({type:'chat:session',session:session(),navigation:{request_id:m.request_id,requested_id:sid,effective_id:sid,status:'switched'}});}
   if(m.type==='browser:host:register')send({type:'browser:host:registered'});
   if(m.type==='execution:get')send({type:'execution:snapshot',chat_id:sid,terminals:[],processes:[]});
  });
 });
 main=new BrowserWindow({show:false,width:1240,height:820,webPreferences:{preload:${JSON.stringify(path.join(temp,'preload.cjs'))},sandbox:true,contextIsolation:true,nodeIntegration:false}});
 let firstInfo=true;ipcMain.handle('test:backend',async()=>{if(firstInfo){firstInfo=false;await pause(14000);}return info;});
 const owners={getDeckWindow:()=>main,getMonitorWindow:()=>monitor};
 const {isTrustedIpcSender}=boot.createWindowSecurity(owners);
 let handoffs=0;
 manager=require(${JSON.stringify(path.join(root,'electron-chat-windows.js'))}).createChatWindows({appRoot:${JSON.stringify(root)},getDeckWindow:owners.getDeckWindow,
   openDeckWindow:view=>{assert.equal(view,'updates');handoffs++;main.webContents.send('deck:navigate',view);return main;},
   getBackendInfo:()=>info,isTrustedIpcSender,hardenAppWindow:()=>{},show:false});
 const available={status:'available',currentVersion:'0.1.1-preview.4',version:'0.1.1-preview.5',installMode:'in-app',platform:'win32',releaseName:'Fixture',releaseUrl:'',percent:0};
 const userData=app.getPath('userData');
 require(${JSON.stringify(path.join(root,'electron-deck-ipc.js'))}).registerDeckIpc({app:{isPackaged:true,getVersion:()=>available.currentVersion,getPath:()=>userData},appRoot:${JSON.stringify(root)},
   ...owners,isTrustedIpcSender,getDataDir:()=>userData,getLogDir:()=>userData,getPortFile:()=>'',updates:{getState:()=>available},getLogBuffer:()=>['fixture status']});
 monitor=new BrowserWindow({show:false,webPreferences:{preload:${JSON.stringify(path.join(root,'monitor-preload.js'))},sandbox:true,contextIsolation:true,nodeIntegration:false}});
 await monitor.loadURL('variant1://app/frontend/monitor.html');
 assert.deepEqual(await monitor.webContents.executeJavaScript('window.variant1Monitor.getLogHistory()'),['fixture status']);
 monitor.destroy();monitor=null;
 await main.loadURL('variant1://app/frontend/main-deck/index.html');
 main.showInactive();
 await wait(main,'!!document.querySelector(".startup-cover")');await pause(200);main.webContents.invalidate();await pause(80);
 fs.writeFileSync(${JSON.stringify(path.join(out,'startup.png'))},(await main.webContents.capturePage()).toPNG());
 const firstCells=await main.webContents.executeJavaScript('document.querySelector(".startup-cells").toDataURL()');
 await pause(12600);
 const fullCells=await main.webContents.executeJavaScript('document.querySelector(".startup-cells").toDataURL()');assert.notEqual(firstCells,fullCells,'colony grows during loading');
 fs.writeFileSync(${JSON.stringify(path.join(out,'startup-colony-full.png'))},(await main.webContents.capturePage()).toPNG());
 await wait(main,'!document.querySelector(".startup-cover")');
 console.log("CHAT_TEST_STARTUP_DONE");
 assert.equal(await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].filter(b=>['Flip panes','Detach Agent sessions panel'].includes(b.getAttribute('aria-label'))||b.id==='collapse-history'||b.classList.contains('section-footer__button--panel')).length")}),0);
 main.showInactive();await pause(150);
 const shapes=[];
 await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].find(b=>b.getAttribute('aria-label')==='Edit layout').click()")});
 await wait(main,'!!document.querySelector(".workbench-editbar select")');
 const shape=()=>main.webContents.executeJavaScript('[...document.querySelectorAll(".workbench-split,.workbench-group")].map(e=>e.matches(".workbench-split")?e.className:JSON.stringify([e.querySelector("[data-pane-id]")?.dataset.paneId,...Array.from(e.querySelectorAll("[data-pane-tab]"),t=>t.dataset.paneTab)])).join("|")');
 const applyLayout=()=>main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('.workbench-editbar button')].find(b=>b.textContent==='Apply layout').click()")});
 for(const preset of ['focus','default','terminal-deck','quad']){
  const before=await shape();
  await main.webContents.executeJavaScript('(()=>{const select=document.querySelector(".workbench-editbar select");select.value='+JSON.stringify(preset)+';select.dispatchEvent(new Event("change",{bubbles:true}));})()');await pause(80);
  assert.equal(await shape(),before,'choosing a preview leaves the workspace in place');
  assert.match(await main.webContents.executeJavaScript('document.querySelector(".layout-preview").innerText'),/Terminal/);
  await applyLayout();await pause(80);
  shapes.push(await shape());
  assert.equal(await main.webContents.executeJavaScript('document.querySelector("[data-pane-id=history]").closest(".workbench-group").querySelector("[role=tab]") === null'),true);
 }
 assert.equal(new Set(shapes).size,4,'each built-in preset changes the scoped layout');
 await main.webContents.executeJavaScript('(()=>{const select=document.querySelector(".workbench-editbar select");select.value="default";select.dispatchEvent(new Event("change",{bubbles:true}));})()');await pause(100);
 await applyLayout();await pause(100);
 const widthBefore=await main.webContents.executeJavaScript('document.querySelector(".workbench-review").getBoundingClientRect().width');
 await main.webContents.executeJavaScript('(()=>{const x=document.querySelector(".workbench-review").getBoundingClientRect().left;const sash=[...document.querySelectorAll(".workbench-sash--row")].filter(e=>e.getBoundingClientRect().left<x).sort((a,b)=>b.getBoundingClientRect().left-a.getBoundingClientRect().left)[0];sash.dispatchEvent(new KeyboardEvent("keydown",{key:"ArrowLeft",bubbles:true}));})()');await pause(100);
 const widthAfter=await main.webContents.executeJavaScript('document.querySelector(".workbench-review").getBoundingClientRect().width');
 console.log('REVIEW_WIDTHS',widthBefore,widthAfter,await main.webContents.executeJavaScript('[...document.querySelectorAll(".workbench-sash--row")].map(e=>({x:e.getBoundingClientRect().left,width:e.parentElement.getBoundingClientRect().width,value:e.getAttribute("aria-valuenow")}))'));
 assert.ok(widthAfter>widthBefore,'docked Review expands through its resize separator');
 await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].find(b=>b.getAttribute('aria-label')==='Hide right panel').click()")});await pause(80);
 assert.equal(await main.webContents.executeJavaScript('[...document.querySelectorAll(".workbench-review,.workbench-files,.workbench-terminal-pane")].filter(e=>e.getClientRects().length&&getComputedStyle(e).visibility!=="hidden").length'),0);
 await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].find(b=>b.getAttribute('aria-label')==='Show right panel').click()")});await pause(80);
 console.log('Native layouts: four scoped presets, docked Review growth, and complete auxiliary panel hiding passed');
 console.log("CHAT_TEST_READY");
 const mainSocket=sockets.find(connection=>!connection.pinned).socket;
 const painted = selector => '(()=>{const c=document.querySelector("'+selector+'"); return c && c.getContext("2d").getImageData(0,0,c.width,c.height).data.some(x=>x>0)})()';
 await wait(main,painted(".chat-garden .garden-mascot"));
 await wait(main,painted(".chat-garden .garden-scene"));
 assert.equal(await main.webContents.executeJavaScript('document.querySelector(".messages-scroll").scrollHeight===document.querySelector(".messages-scroll").clientHeight'),true);
 function turnFrame(socket,chatId,frame) {
  socket.send(JSON.stringify({source:'chat',session_id:chatId,admission_id:'admission-'+chatId,run_id:'run-'+chatId,...frame}));
 }
 turnFrame(mainSocket,'main-a',{type:'start'});
 turnFrame(mainSocket,'main-a',{type:'token',token:'Main chat stream'});
 await wait(main,'document.querySelector(".chat-turn--live")?.textContent.includes("Main chat stream")');
 assert.equal(await main.webContents.executeJavaScript('!!document.querySelector(".chat-garden")'),false,'the first message removes the garden');
 const response=await main.webContents.executeJavaScript('window.variant1Deck.openChatWindow("chat-b","Detached chat")');assert.equal(response.ok,true);

 await wait(main,'document.querySelector(".window-count")?.textContent==="1"');
 await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].find(b=>b.getAttribute('aria-label')==='Panels and windows').click()")});await pause(80);
 await wait(main,'document.querySelector(".command-palette")?.textContent.includes("Focus Detached chat")');
 fs.writeFileSync(${JSON.stringify(path.join(out,'windows-inventory.png'))},(await main.webContents.capturePage()).toPNG());
 await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].find(b=>b.getAttribute('aria-label')==='Close action palette').click()")});
 const child=manager.list()[0];await wait(child,'!!document.querySelector(".compact-chat #composer-input") && !document.querySelector(".startup-cover")');
 assert.equal(await child.webContents.executeJavaScript('document.querySelectorAll(".history-panel,.workbench,.titlebar-workbench-tools,.section-footer__nav").length'),0);
 assert.equal(frames.filter(f=>f.role==='detached_chat'&&f.type==='browser:host:register').length,0);
 assert.ok(sockets.some(s=>s.role==='detached_chat'&&s.pinned==='chat-b'));
 await wait(child,'!!document.querySelector(".section-footer .footer-mutation")');
 await wait(child,painted(".chat-garden .garden-mascot"));
 const dialog=require('electron').dialog, originalPicker=dialog.showOpenDialog;
 const picks=[];
 dialog.showOpenDialog=async(owner,options)=>{
   picks.push({owner,options});
   return {canceled:picks.length!==1,filePaths:['/example/project']};
 };
 try {
   assert.equal(await main.webContents.executeJavaScript('window.variant1Deck.tryChildPicker()'),null);
   assert.equal(picks.length,0,'the main window cannot open the detached picker');
   assert.equal(await child.webContents.executeJavaScript('window.variant1Deck.pickFolder()'),'/example/project');
   assert.equal(picks[0].owner,child);
   assert.deepEqual(picks[0].options.properties,['openDirectory']);
   assert.equal(await child.webContents.executeJavaScript('window.variant1Deck.pickFolder()'),null,'cancel discards even a returned path');
 } finally {dialog.showOpenDialog=originalPicker;}
 assert.equal(await child.webContents.executeJavaScript('!!document.querySelector(".window-actions")'), process.platform!=='darwin');
 const peer=sockets.find(s=>s.role==='detached_chat');peer.socket.send(JSON.stringify({type:'chat:session',session:{id:'foreign',title:'Wrong chat',messages:[]}}));await pause(100);
 assert.match(await child.webContents.executeJavaScript('document.querySelector(".titlebar__name").textContent'),/Detached chat/);
 turnFrame(peer.socket,'chat-b',{type:'start'});
 turnFrame(peer.socket,'chat-b',{type:'token',token:'Detached chat stream'});
 await wait(child,'document.querySelector(".chat-turn--live")?.textContent.includes("Detached chat stream")');
 peer.socket.send(JSON.stringify({type:'chat:session',session:{id:'chat-b',title:'Renamed while streaming',messages:[]}}));
 await wait(child,'document.querySelector(".titlebar__name")?.textContent==="Renamed while streaming"');
 await main.webContents.executeJavaScript('document.querySelector("[data-session-id=chat-c] .history-item__select").click()');
 await wait(main,'document.querySelector("[data-session-id=chat-c] .history-item__select")?.getAttribute("aria-current")==="true" && !document.querySelector(".chat-turn--live")');
 const escapeKey='document.body.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true,cancelable:true}))';
 assert.equal(await main.webContents.executeJavaScript(escapeKey),true,'the newly selected idle chat leaves Escape available');
 turnFrame(mainSocket,'main-a',{type:'done',text:'Main chat complete'});
 assert.equal(await child.webContents.executeJavaScript(escapeKey),false,'the active detached chat handles Escape');
 turnFrame(peer.socket,'chat-b',{type:'done',text:'Detached chat complete'});
 await wait(child,'!document.querySelector(".chat-turn--live") && document.querySelector(".chat-workspace")?.textContent.includes("Detached chat complete")');
 const cancellations=frames.filter(frame=>frame.type==='cancel');
 assert.deepEqual(cancellations.map(frame=>[frame.role,frame.session_id,frame.admission_id,frame.run_id]),[['detached_chat','chat-b','admission-chat-b','run-chat-b']]);
 assert.equal(await child.webContents.executeJavaScript(escapeKey),true,'the settled detached chat releases Escape');
 console.log('Native streaming: main header inventory, switching to an idle chat, detached title and scoped Escape passed');
 assert.equal(await child.webContents.executeJavaScript('typeof window.variant1Deck.installUpdate'), 'undefined');
 peer.socket.send(JSON.stringify({type:'inference:platform',targets:[],install_jobs:[],local_runtime:{supported:true,installed:false}}));
 peer.socket.send(JSON.stringify({type:'chat:context',session_id:'chat-b',route:'local',model:'fixture',model_configured:true}));
 await wait(child,'document.querySelector("#model-button")?.title.includes("fixture")');
 assert.equal(await child.webContents.executeJavaScript('!!document.querySelector(".composer-engine")'),false);
 await child.webContents.executeJavaScript('document.querySelector("#model-button").click()');
 await wait(child,'!!document.querySelector(".model-picker__provider[data-filter$=local]")');
 await child.webContents.executeJavaScript('document.querySelector(".model-picker__provider[data-filter$=local]").click()');
 await wait(child,'!!document.querySelector(".model-picker__engine")');
 await child.webContents.executeJavaScript('document.querySelector(".model-picker__engine").click()');
 await wait(child,'!!document.querySelector(".settings-rail")');
 await child.webContents.executeJavaScript('[...document.querySelectorAll(".settings-rail button")].find(b=>b.textContent.includes("About")).click()');
 await wait(child,'[...document.querySelectorAll("button")].some(b=>b.textContent==="Open updates")');
 await child.webContents.executeJavaScript('[...document.querySelectorAll("button")].find(b=>b.textContent==="Open updates").click()');
 await wait(main,'document.querySelector("dialog.updates-overlay[open]")?.textContent.includes("0.1.1-preview.5") && document.querySelector(".version-hero__channel")?.textContent==="Installed build"');
 assert.match(await main.webContents.executeJavaScript('document.querySelector(".updates-overlay").textContent'),/Download update/);
 assert.equal(handoffs,1);
 assert.equal(await child.webContents.executeJavaScript('!!document.querySelector(".updates-overlay")'),false);
 await main.webContents.executeJavaScript('document.querySelector(".updates-overlay__close").click()');
 await child.webContents.executeJavaScript('document.querySelector(".settings-overlay__close").click()');
 await child.webContents.executeJavaScript('document.querySelector("button.footer-version").click()');
 await wait(main,'document.querySelector("dialog.updates-overlay[open]")?.textContent.includes("0.1.1-preview.5")');
 assert.equal(handoffs,2);
 assert.equal(await child.webContents.executeJavaScript('!!document.querySelector(".updates-overlay")'),false);
 await main.webContents.executeJavaScript('document.querySelector(".updates-overlay__close").click()');
 console.log('About and the detached chat footer both open the installed build’s Updates dialog in the Deck');
 child.showInactive();child.webContents.invalidate();await pause(250);
 fs.writeFileSync(${JSON.stringify(path.join(out,'detached-chat.png'))},(await child.webContents.capturePage()).toPNG());

 main.setSize(1680,1000);
 await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].find(b=>b.getAttribute('aria-label')==='Hide right panel')?.click();[...document.querySelectorAll('.workbench-editbar button')].find(b=>b.textContent==='Done')?.click()")});await pause(100);
 const deck = code => main.webContents.executeJavaScript(code);
 const clickHistory = id => deck('document.querySelector('+JSON.stringify('[data-session-id="'+id+'"] .history-item__select')+').click()');
 const chooseChat = async (id,label) => {
   await deck('document.querySelector('+JSON.stringify('[data-session-id="'+id+'"] .history-item__menu')+').click()');
   await wait(main,'[...document.querySelectorAll("[role=menuitem]")].some(b=>b.textContent==='+JSON.stringify(label)+')');
   await deck('[...document.querySelectorAll("[role=menuitem]")].find(b=>b.textContent==='+JSON.stringify(label)+').click()');
 };
 // Detached and docked selections both focus the live view.
 const switchCount=()=>frames.filter(f=>f.type==='chat:session:switch' && f.role!=='detached_chat').length;
 const previous=switchCount();
 await clickHistory('chat-b');await pause(120);
 assert.equal(switchCount(),previous);
 assert.equal(manager.list().length,1);
 assert.equal(await deck('document.querySelectorAll("iframe.workbench-chat-frame").length'),0);
 await clickHistory('main-a');
 await wait(main,'document.querySelector("[data-session-id=main-a] .history-item__select")?.getAttribute("aria-current")==="true"');
 // Move the native window into the deck, then open a different chat below.

 for(const [id,label] of [['chat-b','Dock chat'],['chat-c','Open below']]) {
  await main.webContents.executeJavaScript('document.querySelector('+JSON.stringify('[data-session-id="'+id+'"] .history-item__menu')+').click()');await pause(30);
  assert.equal(await main.webContents.executeJavaScript('[...document.querySelectorAll("[role=menuitem]")].some(b=>b.textContent==="Open as tab")'),false);
  await main.webContents.executeJavaScript('[...document.querySelectorAll("[role=menuitem]")].find(b=>b.textContent==='+JSON.stringify(label)+').click()');
 }
 await wait(main,'document.querySelectorAll("iframe.workbench-chat-frame").length===2');
 await wait(main,'[...document.querySelectorAll("iframe.workbench-chat-frame")].every(f=>f.contentDocument.querySelector("#composer-input")&&!f.contentDocument.querySelector(".startup-cover"))');
 assert.equal(manager.list().length,0,'Dock chat waits until the detached window is gone');
 assert.equal(child.isDestroyed(),true);
 assert.equal(sockets.filter(s=>s.role==='detached_chat').length,3,'one attachment per detached/embedded chat view');
 const beforeFocus=switchCount();
 await clickHistory('chat-b');await pause(120);
 assert.equal(switchCount(),beforeFocus);
 assert.equal(await deck('document.querySelectorAll("iframe.workbench-chat-frame").length'),2);
 assert.equal(await deck('document.activeElement?.dataset.chatId'),'chat-b');
 assert.equal(frames.filter(f=>f.role==='detached_chat'&&f.type==='browser:host:register').length,0);
 const frameIds=await main.webContents.executeJavaScript('[...document.querySelectorAll("iframe.workbench-chat-frame")].map(f=>new URL(f.src).searchParams.get("detached_chat"))');
 assert.deepEqual(frameIds.sort(),['chat-b','chat-c']);
 for (const [id, cache] of [['chat-b','warm'],['chat-c','cold']]) {
   await main.webContents.executeJavaScript('(()=>{const frame=[...document.querySelectorAll(".workbench-chat-frame")].find(f=>new URL(f.src).searchParams.get("detached_chat")==='+JSON.stringify(id)+');const w=frame.contentWindow;w.document.getElementById("composer-input").dispatchEvent(new w.PointerEvent("pointerdown",{bubbles:true}));})()');
   await wait(main,'document.querySelector("[data-footer-chat]")?.dataset.footerChat==='+JSON.stringify(id)+' && document.querySelector(".footer-cache")?.dataset.cache==='+JSON.stringify(cache)+' && document.querySelectorAll(".footer-mutation:enabled").length===1');
   await main.webContents.executeJavaScript('document.querySelector(".footer-cache").click()');
   await wait(main,'document.querySelector(".session-runtime")?.textContent.includes('+JSON.stringify(id==='chat-b'?'Queued cells2':'Python kernelReady')+')');
   await wait(main,'(()=>{const p=document.querySelector(".session-runtime");if(!p||Number(getComputedStyle(p).opacity)<.99)return false;const r=p.getBoundingClientRect();return p.contains(document.elementFromPoint(r.left+r.width/2,r.top+r.height/2));})()');
   const runtimeBounds=await main.webContents.executeJavaScript('(()=>{const popup=document.querySelector(".session-runtime"),r=popup.getBoundingClientRect(),b=document.querySelector(".footer-cache").getBoundingClientRect();return {text:popup.textContent,bottom:r.bottom,top:b.top,width:r.width};})()');
   assert.ok(runtimeBounds.top-runtimeBounds.bottom>=0 && runtimeBounds.top-runtimeBounds.bottom<=12 && runtimeBounds.width<=320,JSON.stringify(runtimeBounds));
   assert.ok(runtimeBounds.text.includes('Tokens reused on last request'+(id==='chat-b'?'460':'0')));
   if(id==='chat-b')await main.webContents.executeJavaScript('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');
   if(id==='chat-b')fs.writeFileSync(${JSON.stringify(path.join(out,'chat-runtime-popover.png'))},(await main.webContents.capturePage()).toPNG());
   await main.webContents.executeJavaScript('document.dispatchEvent(new KeyboardEvent("keydown",{bubbles:true,key:"Escape"}))');
   await wait(main,'!document.querySelector(".session-runtime") && document.activeElement===document.querySelector(".footer-cache")');
   await main.webContents.executeJavaScript('document.querySelector(".footer-mutation").click()');
   await wait(main,'document.querySelector(".footer-mutation")?.getAttribute("aria-pressed")==="true"');
 }
 assert.deepEqual(frames.filter(f=>f.type==='chat:runtime:mutation:set').map(f=>[f.role,f.id]),[['detached_chat','chat-b'],['detached_chat','chat-c']]);
 console.log('The shared footer follows the focused chat and sends Mutation to its owning connection.');
 main.webContents.invalidate();await pause(150);
 fs.writeFileSync(${JSON.stringify(path.join(out,'three-chat-panes.png'))},(await main.webContents.capturePage()).toPNG());

 await main.webContents.executeJavaScript('(()=>{const views=[...document.querySelectorAll("iframe.workbench-chat-frame")];window.__preservedChatFrame=views.find(f=>new URL(f.src).searchParams.get("detached_chat")==="chat-b").contentWindow;for(const frame of views){const win=frame.contentWindow,input=win.document.getElementById("composer-input");Object.getOwnPropertyDescriptor(win.HTMLTextAreaElement.prototype,"value").set.call(input,"Draft for "+new URL(frame.src).searchParams.get("detached_chat"));input.dispatchEvent(new win.Event("input",{bubbles:true}));}})()');await pause(100);
 assert.equal(await main.webContents.executeJavaScript('document.getElementById("composer-input").value'),'','pane typing cannot change main draft');
 const moveChat = target => main.webContents.executeJavaScript('('+((pane) => {
   const group = document.querySelector('[data-pane-id="'+pane+'"]').closest(".workbench-group");
   const r = group.getBoundingClientRect();
   const data = new DataTransfer();
   data.setData("application/x-variant1-pane","chatview:chat-b");
   group.dispatchEvent(new DragEvent("drop",{bubbles:true,dataTransfer:data,clientX:r.left+r.width/2,clientY:r.top+r.height/2}));
 }).toString()+')('+JSON.stringify(target)+')');
 const layoutKey = 'variant1.workbench.layout.v1';
 const beforeDrop = await main.webContents.executeJavaScript('localStorage.getItem('+JSON.stringify(layoutKey)+')');
 await moveChat('history');
 assert.equal(await main.webContents.executeJavaScript('localStorage.getItem('+JSON.stringify(layoutKey)+')'),beforeDrop,'the Sessions rail rejects panel drops');
 await moveChat('chatview:chat-c');
 await wait(main,'document.querySelector("[data-footer-chat]")?.dataset.footerChat==="chat-b" && document.querySelector(".footer-cache")?.dataset.cache==="warm"');
 assert.notEqual(await main.webContents.executeJavaScript('localStorage.getItem('+JSON.stringify(layoutKey)+')'),beforeDrop,'a center drop moves the tile beside the other chat');
 assert.equal(await main.webContents.executeJavaScript('document.querySelectorAll(".workbench-chat-heading").length'),3);
 assert.equal(await main.webContents.executeJavaScript('[...document.querySelectorAll(".workbench-chat-heading")].some(h=>h.parentElement.querySelector("[role=tab]"))'),false);
 assert.equal(await main.webContents.executeJavaScript('[...document.querySelectorAll(".workbench-chat-frame")].every(f=>getComputedStyle(f).visibility==="visible")'),true);
 assert.equal(await main.webContents.executeJavaScript('window.__preservedChatFrame.document.getElementById("composer-input").value'),'Draft for chat-b');
 assert.equal(await main.webContents.executeJavaScript('window.__preservedChatFrame === [...document.querySelectorAll("iframe.workbench-chat-frame")].find(f=>new URL(f.src).searchParams.get("detached_chat")==="chat-b").contentWindow'),true,'moving a chat tile keeps its browsing context alive');
 main.setSize(1680,1000);
 await main.webContents.executeJavaScript(${JSON.stringify("[...document.querySelectorAll('button')].find(b=>b.getAttribute('aria-label')==='Hide right panel')?.click();[...document.querySelectorAll('.workbench-editbar button')].find(b=>b.textContent==='Done')?.click()")});
 main.webContents.invalidate();await pause(200);

 fs.writeFileSync(${JSON.stringify(path.join(out,'multiple-chats.png'))},(await main.webContents.capturePage()).toPNG());

 for(const id of ['chat-b','chat-c']) {
  await main.webContents.executeJavaScript('(()=>{const frame=[...document.querySelectorAll("iframe.workbench-chat-frame")].find(f=>new URL(f.src).searchParams.get("detached_chat")==='+JSON.stringify(id)+');const win=frame.contentWindow;win.document.getElementById("composer-input").dispatchEvent(new win.KeyboardEvent("keydown",{key:"Enter",bubbles:true}));})()');
 }
 await pause(150);
 assert.deepEqual(frames.filter(f=>f.type==='chat').map(f=>f.session_id).sort(),['chat-b','chat-c'],'each composer dispatches to its own canonical chat');
 console.log('Chat layout: native window inventory and two simultaneous pinned chat panes passed');
 const typeDraft=(view,text,tile='')=>view.webContents.executeJavaScript('('+((text,id)=>{
   const doc=id ? document.querySelector('iframe[data-chat-id="'+id+'"]').contentDocument : document;
   const w=doc.defaultView, input=doc.getElementById('composer-input');
   Object.getOwnPropertyDescriptor(w.HTMLTextAreaElement.prototype,'value').set.call(input,text);
   input.dispatchEvent(new w.Event('input',{bubbles:true}));
 }).toString()+')('+JSON.stringify(text)+','+JSON.stringify(tile)+')');
 await typeDraft(main,'tile draft','chat-b');
 await chooseChat('chat-b','Detach chat');
 await wait(main,'!document.querySelector("iframe[data-chat-id=chat-b]")');
 assert.equal(manager.list().length,1,'the detached chat has a single owner');
 const movedChild=manager.list()[0];
 await wait(movedChild,'!!document.querySelector("#composer-input") && !document.querySelector(".startup-cover")');
 await main.webContents.executeJavaScript('window.variant1Deck.openChatWindow("chat-b","Detached chat")');assert.equal(manager.list().length,1);
 assert.equal(manager.list()[0],movedChild);
 assert.equal(await movedChild.webContents.executeJavaScript('document.querySelector("#composer-input").value'),'tile draft','the moved chat keeps its composer');
 await typeDraft(movedChild,'returned draft');
 await movedChild.webContents.executeJavaScript('window.variant1Deck.close()');await pause(150);assert.equal(manager.list().length,0);assert.equal(main.isDestroyed(),false);
 assert.equal(frames.filter(f=>['chat:session:new','chat:stop','cancel'].includes(f.type) && f!==cancellations[0]).length,0,'opening/closing a view cannot submit or cancel work');
 await wait(main,'document.querySelector("iframe[data-chat-id=chat-b]")?.contentDocument?.querySelector("#composer-input")?.value==="returned draft"');
 assert.equal(await deck('document.querySelector("#composer-input").value'),'');
 await typeDraft(main,'main to native');
 await chooseChat('main-a','Detach chat');
 await wait(main,'!!document.querySelector(".workbench-chat-away") && !document.querySelector("#composer-input")');
 assert.equal(manager.list().length,1);
 const detachedMain=manager.list()[0];
 await wait(detachedMain,'document.querySelector("#composer-input")?.value==="main to native"');
 assert.ok(!JSON.stringify(await deck('window.variant1Deck.listChatWindows()')).includes('main to native'));
 await typeDraft(detachedMain,'back in main');
 await deck('document.querySelector(".workbench-chat-away button:last-child").click()');
 await wait(main,'!document.querySelector(".workbench-chat-away") && !!document.querySelector("#composer-input")');
 assert.equal(manager.list().length,0);
 assert.equal(await deck('document.querySelector("#composer-input").value'),'back in main');
 console.log('Main and tiled drafts survived a native round trip without creating a duplicate composer.');
 const legacyGroup = (id,panes,active) => ({type:'group',id,panes,active,tabStrip:'always'});
 const savedBoard = {type:'split',id:'old-vertical',orientation:'column',weights:[1,2],children:[
   legacyGroup('old-history',['history','chatview:chat-b'],'chatview:chat-b'),
   legacyGroup('old-tools',['workspace','owned:files:main-a','chatview:main-a','chatview:chat-c','owned:review:main-a'],'owned:review:main-a'),
 ]};
 await main.webContents.executeJavaScript('localStorage.setItem('+JSON.stringify(layoutKey)+','+JSON.stringify(JSON.stringify(savedBoard))+');localStorage.setItem("variant1.workbench.hidden.v1","{}")');
 const reloaded=new Promise(resolve=>main.webContents.once('did-finish-load',resolve));
 main.webContents.reload();await reloaded;
 await wait(main,'!document.querySelector(".startup-cover") && document.querySelectorAll(".workbench-chat-heading").length===3 && document.querySelectorAll("[data-group-id=old-tools] [role=tab]").length===2');
 const restoredBoard = await main.webContents.executeJavaScript('('+(() => {
   const rail=document.querySelector('[data-pane-id=history]').closest('.workbench-group').getBoundingClientRect();
   const board=document.querySelector('.workbench').getBoundingClientRect();
   return {railIsFixed:Math.abs(rail.left-board.left)<2 && Math.abs(rail.height-board.height)<2,
     chats:[...document.querySelectorAll('[data-chat-tile]')].map(e=>e.dataset.chatTile).sort(),
     tabIds:[...document.querySelectorAll('[data-pane-tab]')].map(e=>e.dataset.paneTab),
     selected:document.querySelector('[data-group-id=old-tools] [aria-selected=true]')?.closest('[data-pane-tab]')?.dataset.paneTab};
 }).toString()+')()');
 assert.equal(restoredBoard.railIsFixed,true);
 assert.deepEqual(restoredBoard.chats,['chatview:chat-b','chatview:chat-c','workspace']);
 assert.deepEqual(restoredBoard.tabIds,['owned:files:main-a','owned:review:main-a']);
 assert.equal(restoredBoard.selected,'owned:review:main-a');
 console.log('Saved tabbed layout reopened as three chat tiles, a fixed Sessions rail and the original active Review tab.');
 assert.equal(await deck('localStorage.getItem("variant1.workbench.layout.v1").includes("chatview:main-a")'),false,'restoring a primary chat alias removes the redundant tile');
 await require(${JSON.stringify(path.join(root,'scripts/native-dock-checks.js'))})({deck,main,pause,wait,manager,chooseChat,out:${JSON.stringify(out)}});
 fs.writeFileSync(${JSON.stringify(path.join(out,'chat-window-frames.json'))},JSON.stringify(frames,null,2));
 console.log('Native chat windows: startup cover, compact pinned view, no host takeover, foreign snapshot rejection, reuse and view-only close passed');
}).catch(e=>{console.error(e);process.exitCode=1;}).finally(()=>{if(manager)manager.closeAll();for(const {socket} of sockets)socket.terminate();if(server)server.close();app.exit(process.exitCode||0);});
`);
const child=spawn(require('electron'),[path.join(temp,'main.cjs')],{windowsHide:true,stdio:'inherit',cwd:root});
const timer=setTimeout(()=>child.kill(),60000);
child.once('exit',code=>{clearTimeout(timer);process.exitCode=code===0?0:1;const absolute=path.resolve(temp);if(path.dirname(absolute)===path.resolve(os.tmpdir())&&path.basename(absolute).startsWith('variant1-chat-windows-'))fs.rmSync(absolute,{recursive:true,force:true,maxRetries:4,retryDelay:150});});
