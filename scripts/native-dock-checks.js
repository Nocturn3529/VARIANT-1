'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');

// Drive the actual React drag handlers and measure after the nested split
// observers have run. Do not derive the expected bounds from layout code.
module.exports = async function checkDock({deck, main, pause, wait, manager, chooseChat, out}) {
  const capture = async name => fs.writeFileSync(path.join(out, name + '.png'), (await main.webContents.capturePage()).toPNG());
  const primary = 'workspace', b = 'chatview:chat-b', c = 'chatview:chat-c';
  const files = 'owned:files:main-a', review = 'owned:review:main-a';
  await deck('(' + (() => {
    const pick = (key, id) => document.querySelector('[data-' + key + '="' + CSS.escape(id) + '"]');
    const group = id => (pick('pane-id', id) || pick('pane-tab', id))?.closest('.workbench-group');
    const bounds = el => el && ['left', 'top', 'width', 'height'].map(key => el.getBoundingClientRect()[key]);
    window.startDrag = (source, target, x, y, tab) => {
      const from = source.startsWith('history:') ? pick('session-id', source.slice(8)) :
        pick('chat-tile', source) || pick('pane-tab', source);
      const to = tab ? pick('pane-tab', target) : group(target);
      if (!from || !to) throw Error('Missing drag source or target ' + source + ' -> ' + target);
      const r = to.getBoundingClientRect();
      const dataTransfer = new DataTransfer();
      const event = type => new DragEvent(type, {bubbles: true, cancelable: true, dataTransfer,
        clientX: r.left + r.width*x, clientY: r.top + r.height*y});
      from.dispatchEvent(event('dragstart'));
      window.hover = () => !to.dispatchEvent(event('dragover'));
      window.endDrag = drop => {
        if (drop) to.dispatchEvent(event('drop'));
        from.dispatchEvent(event('dragend'));
      };
    };
    window.preview = () => ({box: bounds(document.querySelector('.workbench-drop')),
      line: bounds(document.querySelector('.workbench-insertion'))});
    window.locate = id => bounds(group(id));
    window.toggleStrip = id => group(id).querySelector('.workbench-tabs__collapse').click();
    window.stripState = id => ({
      vertical: group(id).classList.contains('is-minimized--row'),
      minimized: group(id).classList.contains('is-minimized'),
      active: group(id).querySelector('[aria-selected="true"]')?.closest('[data-pane-tab]')?.dataset.paneTab,
      bounds: bounds(group(id).querySelector('.workbench-tabs__scroll')),
    });
    window.order = id => [...group(id).querySelectorAll('[data-pane-tab]')].map(t => t.dataset.paneTab);
  }).toString() + ')()');
  const call = (name, ...args) => deck(name + '(' + args.map(arg => JSON.stringify(arg)).join(',') + ')');
  const drag = async (source, target, x, y, {tab = false, reject = false, cancel = false, reorder = false, evidence = false} = {}) => {
    const pane = source === 'history:main-a' ? primary : source.replace(/^history:/, 'chatview:');
    const label = [source, target, x, y].join(' ');
    await call('startDrag', source, target, x, y, tab);
    await wait(main, '!!document.querySelector(".workbench.is-dragging")');
    const accepted = await deck('hover()');
    await pause(55);
    const guide = await deck('preview()');
    assert.equal(accepted, !reject, label + ' accepted');
    assert.equal(!!guide.box, !(reject || reorder), label + ' destination');
    assert.equal(!!guide.line, tab && !reject, label + ' tab insertion');
    if (guide.line) {
      const {vertical, bounds} = await call('stripState', target);
      const axis = vertical ? 1 : 0;
      assert.equal(guide.line[axis+2], 2, label + ' insertion marker orientation');
      assert.ok(guide.line[axis] >= bounds[axis] - .1 && guide.line[axis]+2 <= bounds[axis]+bounds[axis+2]+.1,
        label + ' insertion marker stays inside the strip');
    }
    if (evidence) await capture('dock-guide');
    await call('endDrag', !cancel);
    await pause(180);
    assert.deepEqual(await deck('preview()'), {box:null,line:null}, label + ' clears guides');
    if (guide.box && !cancel) {
      if (evidence) {
        await wait(main, '!!document.querySelector("iframe[data-chat-id=chat-c]")?.contentDocument?.querySelector("#composer-input")');
        await pause(500); // Allow the newly mounted tile to finish appearing in the capture.
        await capture('dock-landing');
      }
      const landed = await call('locate', pane);
      assert.ok(landed && landed.every((v, i) => Math.abs(v-guide.box[i]) < 1),
        label + ' preview ' + guide.box + ' actual ' + landed);
    }
  };
  await drag('history:main-a', primary, .7, .5, {reject:true});
  await drag('history:chat-b', b, .5, .5, {reject:true});
  await drag(files, 'history', .5, .5, {reject:true});
  await drag(review, files, .1, .5, {tab:true, reorder:true});
  assert.deepEqual(await call('order', files), [review, files]);
  await drag(review, files, .9, .5, {tab:true, reorder:true});
  assert.deepEqual(await call('order', files), [files, review]);
  await call('toggleStrip', files);
  await pause(180);
  const collapsed = await call('stripState', files);
  assert.ok(collapsed.minimized && collapsed.vertical, 'side panel collapses to a vertical strip');
  await drag(files, review, .5, .92, {tab:true, reorder:true});
  assert.deepEqual(await call('order', files), [review, files]);
  assert.deepEqual(await call('stripState', files), collapsed, 'moving an inactive tab preserves selection and collapsed size');
  await drag(files, review, .5, .1, {tab:true, reorder:true});
  await call('toggleStrip', files);
  await pause(180);
  await drag(review, files, .5, .95);
  assert.deepEqual(await call('order', review), [review]);
  await drag(review, files, .5, .5);
  assert.deepEqual(await call('order', files), [files, review]);
  await drag(files, review, .03, .5);
  await drag(files, review, .9, .5, {tab:true});
  assert.deepEqual(await call('order', review), [review, files]);
  // Confirm a hidden neighboring group keeps its space out of a transfer.
  await deck('document.querySelector("[aria-label=\'Hide right panel\']").click()');
  await chooseChat('chat-c', 'Detach chat');
  await wait(main, '!document.querySelector("iframe[data-chat-id=chat-c]")');
  assert.equal(manager.list().length, 1, 'only one detached view');
  await wait(manager.list()[0], '!!document.querySelector("#composer-input")');
  await drag('history:chat-c', primary, .96, .5, {evidence:true});
  assert.equal(manager.list().length, 0, 'a history drag docks the detached chat');
  assert.equal(await deck('document.querySelectorAll("iframe[data-chat-id=chat-c]").length'), 1);
  await deck('document.querySelector("[aria-label=\'Show right panel\']").click()');
  await pause(200);
  await drag(c, primary, .5, .04);
  await drag(c, primary, .5, .96);
  await drag('history:chat-c', primary, .04, .5);
  await drag(c, primary, .96, .5);
  await drag('history:main-a', b, .5, .04);
  await drag(primary, b, .96, .5);
  await drag(c, b, .5, .5, {cancel:true});
  // The history rail becomes a drawer and the track minima exceed the
  // remaining width. A guide must still align after the viewport scrolls.
  main.setSize(920,740);
  await pause(250);
  await drag(c, b, .5, .04);
  await drag(c, files, .95, .5);
  await drag(files, b, .5, .96);
  await drag(review, b, .96, .5);
  main.setSize(780,650);
  await pause(250);
  await drag(primary, c, .5, .94);
  await drag(primary, c, .05, .5);
  assert.equal(await deck('document.querySelectorAll(".workbench-chat-heading").length'), 3);
  assert.equal(await deck('document.querySelectorAll("iframe.workbench-chat-frame").length'), 2);
  console.log('Dock guides match measured splits, tab insertion, reorder, grouping and chat moves. Self drops and History rejected.');
};
