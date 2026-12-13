'use strict';
// Exercise the actual native child, including a cross-origin redirect and reply.
// Only loopback pages in the fixture's disposable Electron profile are involved.
const assert = require('node:assert/strict');
const http = require('node:http');

module.exports = async function checkBrowserPopups({command,evaluate,base,check,readable,views,win,pause}) {
  const {BaseWindow} = require('electron');
  const owner = 'popup-owner';
  const send = async (action,tab_id,extra={}) => check(await command({action,owner_chat_id:owner,tab_id,...extra}), action);
  const open = (id,visible) => send('new_page',id,{url:base+'/one',visible,run_id:'test-popup'});
  const state = async tabId => (await views.command({sender:win.webContents},{action:'state',tabId})).state;
  const tabs = async () => (await send('tabs')).tabs;
  async function until(test,label) {
    const deadline = Date.now()+5000;
    while (Date.now() < deadline) {
      const result = await test();
      if (result) return result;
      await pause(40);
    }
    assert.fail('Timed out waiting for '+label);
  }
  await evaluate('window.e01.selectChat("popup-owner")');
  await open('opener',true);
  await until(async () => (await state('opener'))?.visible,'visible opener');
  await evaluate('window.e01.toggleRightPanels()');
  await until(async () => !(await state('opener'))?.visible,'user hide');
  await evaluate('window.e01.syncPaneFromActivity({chatId:"popup-owner",tool:"browser_navigate",event:"tool:start"})');
  await open('background',false);
  await open('requested',true);
  assert.ok(await evaluate('window.e01.rightPanelsHidden("popup-owner")'));
  assert.equal((await state('requested')).visible,false);
  assert.equal((await send('activate_page','opener',{visible:true})).shown,false);

  const {guestId} = await state('background');
  const container = () => BaseWindow.getAllWindows().find(host => host.contentView.children
    .some(clip => clip.children.some(view => view.webContents?.id === guestId)));
  const release = views.lendCaptureSurface(guestId);
  const host = container();
  assert.ok(host && host !== win, 'a hidden guest must never paint over the Deck');
  assert.equal(host.isVisible(),false);
  assert.equal(views.getGuest(guestId).host,win,'ownership stays with the Deck');
  await readable(await send('screenshot','background'));
  assert.equal(container(),host,'overlapping capture keeps the hidden surface');
  release();
  await until(() => host.isDestroyed() && container() === win,'release hidden surface');
  assert.equal((await state('background')).visible,false);
  const hiddenParent = views.getGuest(guestId).contents;
  assert.ok(await hiddenParent.executeJavaScript('!!window.open("/hidden-child","hidden-child")',true));
  const pending = await until(async () => (await tabs()).find(tab => tab.url === base+'/hidden-child'),'hidden child tab');
  await until(async () => (await state(pending.id))?.ready,'hidden child ready');
  const pendingChild = views.getGuest((await state(pending.id)).guestId);
  assert.equal(pendingChild.visible,false);
  assert.ok(await evaluate('window.e01.rightPanelsHidden("popup-owner")'));
  await send('close_page','background');
  await until(async () => pendingChild.contents.isDestroyed() && !(await tabs()).some(tab => tab.id === pending.id),
    'hidden opener cleanup');
  await evaluate('window.e01.toggleRightPanels()');
  await send('activate_page','opener',{visible:true});
  await until(async () => (await state('opener'))?.visible,'user reveal');
  const openerId = (await state('opener')).guestId;
  const parent = views.getGuest(openerId).contents;
  const server = http.createServer((req,res) => {
    if (req.url === '/start') return res.writeHead(302,{Location:'/reply'}).end();
    res.writeHead(200,{'Content-Type':'text/html'});
    res.end(`<!doctype html><title>Reply</title><script>
      window.opener?.postMessage("fixture-ready",${JSON.stringify(base)});
    </script>`);
  });
  await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
  try {
    const origin = 'http://127.0.0.1:'+server.address().port;
    const opened = await parent.executeJavaScript(`
      window.addEventListener("message", event => {
        if (event.origin === ${JSON.stringify(origin)} && event.source === window.child) window.reply = event.data;
      });
      window.child = window.open("about:blank","connection","width=440,height=620");
      if (window.child) window.child.location = ${JSON.stringify(origin+'/start')};
      !!window.child`,true);
    assert.ok(opened,'window.open returned a native child handle');
    await until(() => parent.executeJavaScript('window.reply === "fixture-ready"'),'cross-origin reply to original opener');
    const popup = await until(async () => (await tabs()).find(tab => tab.id.startsWith('popup:') && tab.url === origin+'/reply'),'popup tab');
    await until(async () => (await state(popup.id))?.visible,'visible popup');
    const child = views.getGuest((await state(popup.id)).guestId).contents;
    assert.equal(child.session,parent.session);
    const prefs = child.getLastWebPreferences();
    assert.ok(prefs.sandbox && prefs.contextIsolation && prefs.webSecurity && !prefs.nodeIntegration && !prefs.webviewTag);
    assert.ok(await child.executeJavaScript('!!window.opener && !window.require && !window.variant1Deck'));
    assert.equal(await evaluate('localStorage.getItem("variant1.workbench.preview-tabs.v1").includes('+JSON.stringify(popup.id)+')'),false);
    assert.equal((await command({action:'read',tab_id:popup.id,owner_chat_id:'another-chat'})).code,'TAB_NOT_FOUND');
    await child.executeJavaScript('window.close();true').catch(()=>{});
    await until(async () => child.isDestroyed() && !(await tabs()).some(tab => tab.id === popup.id)
      && (await state('opener'))?.visible,'closed child and restored opener');
    assert.equal((await state('opener')).guestId,openerId);
    assert.ok(await parent.executeJavaScript('window.child.closed && window.reply === "fixture-ready"'));

    await parent.executeJavaScript(`
      const link=document.createElement("a");
      link.href="/independent"; link.target="_blank"; link.rel="noopener"; link.click(); true`,true);
    const independent = await until(async () => (await tabs()).find(tab => tab.url === base+'/independent'),'independent link');
    assert.ok(independent.id.startsWith('url:'));
    await send('close_page','opener');
    await send('read',independent.id);
    await send('close_page',independent.id);
    await send('close_page','requested');
    console.log('Native browser hidden captures, popup redirect, cross-origin reply, close and independent links passed');
  } finally {
    server.close();
  }
};
