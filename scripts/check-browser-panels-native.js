'use strict';
const assert = require('node:assert/strict');

// Two separate Electron launches share only the disposable Deck profile and
// loopback origin. Keep two tabs detached at Quit and two in the main window.
module.exports = async function checkPanels({restore,win,views,evaluate,command,base,pause}) {
  const owner = 'chat-alice';
  const ids = ['one','two','three','four'];
  const send = async (action,tab_id,extra={}) => {
    const result = await command({action,tab_id,owner_chat_id:owner,...extra});
    assert.equal(result.ok,true,JSON.stringify(result));
    return result;
  };
  const state = async tabId => (await views.command({sender:win.webContents},{action:'state',tabId})).state;
  const wait = async (test,description) => {
    for (let i=0;i<125;i++) {
      const value = await test();
      if (value) return value;
      await pause(40);
    }
    assert.fail('Timed out waiting for '+description);
  };
  await evaluate('window.e01.panels()');
  if (restore) {
    const inventory = (await send('tabs')).tabs;
    assert.deepEqual(inventory.map(t=>t.id),ids);
    assert.deepEqual(inventory.filter(t=>t.active).map(t=>t.id),['four']);
    assert.equal(await evaluate('window.e01.rightPanelsHidden("chat-alice")'),false);
    for (const id of ids) {
      const page = await send('read',id);
      assert.equal(page.url,base+'/'+id);
      const guest = views.getGuest((await state(id)).guestId);
      assert.equal(guest.host,win);
      assert.equal(await guest.contents.executeJavaScript("localStorage.getItem('relaunch')"),null);
      assert.equal(await guest.contents.executeJavaScript("document.cookie.includes('fixture=yes')"),false);
    }
    assert.equal(await evaluate('document.querySelectorAll(".native-window-chrome").length'),0);
    console.log('Native restart passed: all four URLs restored docked, explicit close stayed closed, temporary site data cleared');
    return;
  }
  await evaluate('window.e01.filesAndReview()');
  const open = id => send('new_page',id,{url:base+'/'+id,run_id:'panel-fixture'});
  const opened = await open('one');
  const epoch = opened.target.document_epoch;
  assert.ok(Number.isSafeInteger(epoch) && epoch > 0);
  const observed = await send('read','one');
  const target = observed.elements.find(e => e.name === 'Local input').ref;
  assert.ok(target.startsWith('b'+epoch+'-'));
  const checkOwner = row => {
    assert.equal(row.owner_chat_id,owner);
    assert.equal(row.tab_id,'one');
    assert.equal(row.document_epoch,epoch);
  };
  checkOwner(opened.target);
  checkOwner(observed.state);
  checkOwner((await send('tabs')).tabs[0]);
  const fill = {action:'fill',tab_id:'one',owner_chat_id:owner,target,document_epoch:epoch,text:'Scoped 東京'};
  const refused = await command({...fill,owner_chat_id:'other'});
  assert.equal(refused.code,'TAB_NOT_FOUND');
  const stale = await command({...fill,document_epoch:epoch+1});
  assert.deepEqual([stale.code,stale.phase],['STALE_ELEMENT_REFERENCE','element']);
  const value = async () => views.getGuest((await state('one')).guestId).contents.executeJavaScript("document.querySelector('input').value");
  assert.equal(await value(),'');
  const completed = await command(fill);
  assert.ok(completed.ok);
  checkOwner(completed.state);
  assert.equal(await value(),fill.text);
  await evaluate('window.e01.reviewBeside("one")');
  await pause(220);
  const rects = await wait(async () => {
    const rects = await evaluate(`["owned:files:chat-alice","preview:one","owned:review:chat-alice"].map(id=>{
      const pane = document.querySelector('[data-pane-id="'+id+'"]');
      const box = pane?.getBoundingClientRect();
      const label = pane?.closest('.workbench-group')?.querySelector('.workbench-owner');
      return box?.width && label && {left:box.left,right:box.right,label:label.textContent};
    })`);
    return rects.every(Boolean) && rects;
  },'Files, Browser and Review together');
  for (const pane of rects) assert.match(pane.label,/New chat · alice · Shared/);
  await wait(()=>evaluate(`document.querySelector('[data-pane-id="owned:review:chat-alice"]')?.innerText.includes("visible = true")`),'review diff beside the browser');
  const [files,browser,review] = rects;
  assert.ok(files.right <= browser.left + 1 && browser.right <= review.left + 1,JSON.stringify(rects));
  if (process.platform === 'darwin') {
    const boundary = await wait(()=>win.getChildWindows().find(child=>views.focusedBrowser(child)?.host===win && child.isVisible()),'native clip');
    assert.equal(views.focusedBrowser(boundary).tabId,'one');
    const box = boundary.getContentBounds(), origin = win.getContentBounds();
    assert.ok(box.x-origin.x >= browser.left-1 && box.x-origin.x+box.width <= review.left+1,JSON.stringify({rects,box,origin}));
    assert.ok(box.width < 800);
    const contents = views.getGuest((await state('one')).guestId).contents;
    assert.equal(await contents.executeJavaScript('innerWidth'),800);
    assert.ok((await contents.capturePage()).getSize().width >= 800);
    console.log('Native macOS browser clipped to '+box.width+'px between Files and Review at full page size');
  }
  // A retained WebContentsView normally sits above every DOM element,
  // including a drop overlay. Yield it during a drag and keep the guest alive.
  const guestBefore = (await state('one')).guestId;
  await evaluate(`(() => {
    const source = document.querySelector('[data-pane-tab="owned:review:chat-alice"]');
    const target = document.querySelector('[data-pane-id="preview:one"]');
    const r = target.getBoundingClientRect();
    const dataTransfer = new DataTransfer();
    const drag = type => new DragEvent(type, {bubbles:true,cancelable:true,dataTransfer,
      clientX:r.left + r.width/2, clientY:r.top + r.height/2});
    source.dispatchEvent(drag('dragstart'));
    window.overBrowser = () => target.dispatchEvent(drag('dragover'));
    window.cancelDrag = () => source.dispatchEvent(drag('dragend'));
  })()`);
  await wait(async () => !(await state('one')).visible, 'browser yields the drag surface');
  await evaluate('window.overBrowser()');
  await wait(() => evaluate('!!document.querySelector(".workbench-drop--center")'), 'tab group preview above browser');
  await evaluate('window.cancelDrag()');
  await wait(async () => (await state('one')).visible, 'browser visible after cancellation');
  assert.equal((await state('one')).guestId,guestBefore);
  assert.equal(await evaluate('!!document.querySelector(".workbench-drop")'),false);
  for (const id of ids.slice(1)) await open(id);
  await open('closed');
  await send('close_page','closed');
  await send('activate_page','four',{visible:true});
  const group = await evaluate('window.e01.group("one")');
  const right = await evaluate('window.e01.move("three",'+JSON.stringify(group)+',"right")');
  assert.notEqual(right,group);
  await evaluate('window.e01.move("four",'+JSON.stringify(right)+',"center")');
  const guest = views.getGuest((await state('one')).guestId);
  await guest.contents.executeJavaScript("localStorage.setItem('relaunch','present'); document.cookie='fixture=yes; Max-Age=3600; Path=/'");
  await evaluate('window.e01.detach("two")');
  for (const id of ids) {
    const expectedDock = ids.indexOf(id) >= 2;
    await wait(async () => {
      const host = views.getGuest((await state(id)).guestId)?.host;
      return host && (host === win) === expectedDock;
    },'correct window for '+id);
  }
  checkOwner((await send('read','one')).state);
  checkOwner((await send('tabs')).tabs.find(t => t.id === 'one'));
  assert.equal(await value(),fill.text);
  const popped = views.getGuest((await state('two')).guestId).host;
  await evaluate('window.e01.detach("two")');
  assert.equal(views.getGuest((await state('two')).guestId).host, popped);
  assert.equal(await evaluate('document.querySelectorAll(\'[data-pane-tab="preview:two"]\').length'), 0);
  assert.equal(await popped.webContents.executeJavaScript('document.querySelectorAll(\'[data-pane-tab="preview:two"]\').length'), 1);
  const sameChat = views.getGuest((await state('two')).guestId).contents;
  // The legacy webview must reach exactly the same in-memory profile.
  const partition = (await state('two')).partition;
  const legacy = await evaluate(`new Promise((resolve,reject)=>{
    const item = document.createElement('webview');
    item.setAttribute('partition',${JSON.stringify(partition)});
    item.setAttribute('src',${JSON.stringify(base+'/legacy')});
    item.addEventListener('dom-ready',async()=>{
      try { resolve(await item.executeJavaScript("localStorage.getItem('relaunch')")); }
      catch (error) { reject(error); }
      finally { item.remove(); }
    },{once:true});
    document.body.appendChild(item);
  })`);
  assert.equal(legacy,'present');
  assert.equal(await sameChat.executeJavaScript("localStorage.getItem('relaunch')"),'present');
  assert.equal(await sameChat.executeJavaScript("document.cookie.includes('fixture=yes')"),true);
  await evaluate('window.e01.toggleRightPanels()');
  assert.equal(await evaluate('window.e01.rightPanelsHidden("chat-alice")'),true);
  console.log('Native Quit fixture ready with a hidden dock and a detached browser');
};
