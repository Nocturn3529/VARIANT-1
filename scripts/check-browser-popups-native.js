'use strict';
// Exercise the actual native child, including a cross-origin redirect and reply.
// Only loopback pages in the fixture's disposable Electron profile are involved.
const assert = require('node:assert/strict');
const http = require('node:http');

module.exports = async function checkBrowserPopups({command,evaluate,base,check,readable,views,win,pause}) {
  const {BaseWindow} = require('electron');
  const owner = 'popup-owner';
  const send = async (action,tab_id,extra={}) => check(await command({action,owner_chat_id:owner,tab_id,...extra}), action);
  const open = (id,visible) => send('new_page',id,{url:base+'/'+id,visible,run_id:'test-popup'});
  const toggle = () => evaluate('window.e01.toggleRightPanels()');
  const hidden = () => evaluate('window.e01.rightPanelsHidden("popup-owner")');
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
  await toggle();
  await until(async () => !(await state('opener'))?.visible,'user hide');
  await evaluate('window.e01.syncPaneFromActivity({chatId:"popup-owner",tool:"browser_navigate",event:"tool:start"})');
  assert.ok(await hidden(),'progress alone does not reveal anything');
  // Hold a first navigation until the user has hidden the freshly revealed panel.
  let respond;
  const slow = http.createServer((req,res) => { respond = () => res.end('<title>Delayed</title>'); });
  await new Promise(resolve => slow.listen(0,'127.0.0.1',resolve));
  try {
    const scratch = await send('new_page','startup',{internal:true,url:'about:blank',run_id:'startup'});
    assert.equal(scratch.shown,false);
    assert.ok(await hidden());
    const navigation = send('navigate','startup',{url:'http://127.0.0.1:'+slow.address().port+'/slow',run_id:'startup'});
    await until(async () => respond && (await state('startup'))?.visible,'first navigation reveals before response');
    await toggle();
    await until(async () => !(await state('startup'))?.visible,'hide during navigation');
    respond();
    await navigation;
    assert.ok(await hidden(),'late navigation response must not undo a manual hide');
    assert.deepEqual((await send('cleanup_run',undefined,{run_id:'startup'})).closed,[]);
    await send('close_page','startup');
  } finally {
    slow.closeAllConnections();
    slow.close();
  }
  assert.equal((await open('background',false)).shown,true);
  await until(async () => (await state('background'))?.visible,'new agent page despite previous hide');
  await toggle();
  assert.equal((await open('requested')).shown,true);
  await until(async () => (await state('requested'))?.visible,'new requested page after second hide');
  const identities = async () => Promise.all(['background','requested'].map(async id => (await state(id)).guestId));
  const original = await identities();
  await send('evaluate','requested',{expression:'document.querySelector("input").value="draft"'});
  await toggle();
  await until(async () => !(await state('requested'))?.visible,'hide both tabs');
  await toggle();
  await until(async () => (await state('requested'))?.visible,'manual show restores the selected tab');
  assert.deepEqual(await identities(),original,'toggling preserves the live guests');
  assert.equal(await evaluate('document.querySelectorAll("[data-agent-tab=shown]").length'),3);
  assert.deepEqual((await send('cleanup_run',undefined,{run_id:'test-popup'})).closed,[]);
  assert.deepEqual((await tabs()).map(t=>[t.id,t.kept]),[['opener','shown'],['background','shown'],['requested','shown']]);
  assert.deepEqual(await identities(),original,'cleanup also preserves both shown guests');
  assert.equal((await send('evaluate','requested',{expression:'document.querySelector("input").value'})).value,'draft');
  await toggle();
  await until(async () => !(await state('requested'))?.visible,'hide after opening');
  await send('read','requested');
  assert.equal((await open('requested',true)).shown,false,'a duplicate tab id is not a new opening');
  assert.ok(await hidden());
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
  assert.ok(await hidden());
  await send('close_page','background');
  await until(async () => pendingChild.contents.isDestroyed() && !(await tabs()).some(tab => tab.id === pending.id),
    'hidden opener cleanup');
  await toggle();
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
    console.log('Native browser reveal, slow navigation hide, tab retention, hidden captures, popup redirect, cross-origin reply, close and independent links passed');
  } finally {
    server.close();
  }

  // A detached browser still belongs to its chat. New agent tabs should join it
  // without showing the main window's other panels or replacing the old guests.
  const group = id => evaluate('window.e01.group('+JSON.stringify(id)+')');
  const guestHost = async id => views.getGuest((await state(id)).guestId)?.host;
  await open('video',true);
  await open('login',true);
  const firstGuest = (await state('video')).guestId;
  const detached = await evaluate('window.e01.detach("login")');
  const popout = await until(async () => {
    const host = await guestHost('login');
    return host && host !== win && (await state('login')).visible && host;
  },'detached browser window');
  await toggle();
  assert.equal(await hidden(),true);
  for (const id of ['third','fourth']) {
    const opened = await open(id,id === 'fourth');
    assert.equal(await group(id),detached,'new tabs join the same detached browser');
    assert.equal(opened.shown,true);
    assert.equal(await hidden(),true,'the docked side stays hidden');
    await until(async () => (await state(id)).visible && (await guestHost(id)) === popout, 'new page in the original popout');
  }
  await send('read','video');
  assert.equal((await state('video')).guestId,firstGuest);
  assert.equal((await state('fourth')).visible,true,'a read leaves the selected tab alone');
  assert.equal((await send('activate_page','login',{visible:true})).shown,true);
  await until(async () => (await state('login')).visible,'detached tab activation');
  const placeholder = await send('new_page','silent',{internal:true,run_id:'test-popup'});
  assert.equal(placeholder.shown,false);
  assert.equal((await state('login')).visible,true);
  await send('navigate','silent',{url:base+'/visible',run_id:'test-popup'});
  await until(async () => (await state('silent')).visible && (await guestHost('silent')) === popout,'first real navigation');
  assert.equal(await hidden(),true);
  const other = await command({action:'new_page',tab_id:'foreign',owner_chat_id:'other',url:base+'/foreign'});
  assert.equal(other.shown,false);
  assert.notEqual(await group('foreign'),detached);
  for (const tab_id of [undefined,'foreign','closed']) {
    assert.equal((await command({action:'downloads',owner_chat_id:owner,tab_id})).code,'TAB_NOT_FOUND');
  }
  assert.equal(await evaluate('window.e01.displayedChat()'),owner);
  assert.deepEqual((await send('cleanup_run',undefined,{run_id:'test-popup'})).closed,[]);
  assert.equal((await tabs()).filter(tab => tab.kept === 'shown').length,5);
  const guest = async id => views.getGuest((await state(id)).guestId).contents;
  const video = await guest('video');
  assert.equal(video.session.isPersistent(),false);
  await video.executeJavaScript("localStorage.setItem('fixture','chat A')");
  assert.equal(await (await guest('login')).executeJavaScript("localStorage.getItem('fixture')"),'chat A');
  assert.equal(await (await guest('foreign')).executeJavaScript("localStorage.getItem('fixture')"),null);

  await evaluate('window.e01.selectChat("other")');
  check(await command({action:'activate_page',owner_chat_id:'other',tab_id:'foreign',visible:true}),'foreground B');
  await until(async () => (await state('foreign')).visible, 'B in main window');
  assert.deepEqual((await tabs()).filter(t=>t.active).map(t=>t.id),['silent']);
  const added = await open('fifth',false);
  assert.equal(added.shown,true);
  assert.equal(added.target.owner_chat_id,owner);
  assert.equal(added.target.storage_scope,'chat_until_quit');
  assert.equal(added.target.opened_run_id,'test-popup');
  await until(async () => (await guestHost('fifth')) === popout && (await tabs()).some(t=>t.id === 'fifth' && t.active && t.shown),'new tab in background chat popout');
  assert.equal(await evaluate('window.e01.displayedChat()'),'other');
  assert.equal(await evaluate('window.e01.closeInMain('+JSON.stringify(detached)+')'),null);
  assert.equal((await state('foreign')).visible,true);
  assert.equal((await command({action:'tabs',owner_chat_id:'other'})).tabs.find(t=>t.id==='foreign').active,true);
  const later = await send('mark_page','fifth',{mark:'handoff',run_id:'later'});
  assert.equal(later.target.opened_run_id,'test-popup');
  assert.deepEqual((await send('cleanup_run',undefined,{run_id:'later'})).closed,[]);
  await evaluate('window.e01.selectChat("popup-owner")');
  await evaluate('window.e01.dock()');
  await until(() => popout.isDestroyed(),'return to the Deck');
  assert.equal((await open('docked',true)).shown,true);
  await until(async () => (await guestHost('docked')) === win && (await state('docked')).visible,'new page after docking');
  for (const {id} of await tabs()) await send('close_page',id);
  await command({action:'close_page',tab_id:'foreign',owner_chat_id:'other'});
  console.log('Native detached browser passed: new foreground, background and implicit tabs, same chat, cleanup and return to dock.');
};
