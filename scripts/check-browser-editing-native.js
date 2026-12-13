'use strict';
const assert = require('node:assert/strict');

module.exports = async function checkBrowserEditing({send, ok, js, read}) {
  await js('window.calls = 0; window.injected = false; 42');
  const special = 'escaped "quotes" \\ \n\u2028 ☃ </script> "); window.injected = true; //';
  const args = [null, 0, false, '', {text:special, nested:[null, false, 2]}, [special]];
  for (const arg of args) {
    const result = await ok('evaluate', {expression:'async value => { window.calls++; return {value}; }', arg});
    assert.deepEqual(result.value, {value:arg});
  }
  const clone = await send('evaluate', {expression:'value => { window.calls++; return () => value; }', arg:1});
  assert.equal(clone.code, 'EVALUATION_RESULT_UNSERIALIZABLE');
  const thrown = await send('evaluate', {expression:'value => { window.calls++; throw new Error("fixture"); }', arg:0});
  assert.equal(thrown.ok, false);
  assert.deepEqual(await js('({calls, injected})'), {calls:args.length+2, injected:false});
  assert.equal(await js('window.calls++; window.calls'), args.length+3, 'omitting arg preserves a script');

  await js('(' + installEditors.toString() + ')()');
  const fields = await read();
  const field = name => fields.find(row => row.name === name);
  const fill = (name, text) => send('fill', {target:field(name).ref, text});
  const accepted = async (name, text) => {
    assert.ok(field(name).actions.includes('fill'), name);
    const result = await fill(name, text);
    assert.equal(result.ok, true, result.error);
    if (text) assert.ok(!JSON.stringify(result).includes(text), 'no field contents in fill receipts');
  };
  const refused = async (name, code) => {
    const secret = 'Fixture input 987654';
    const result = await fill(name, secret);
    assert.equal(result.ok, false);
    assert.equal(result.code, code, result.error);
    assert.equal(result.phase, code === 'STALE_ELEMENT_REFERENCE' ? 'element' : 'fill');
    assert.ok(!JSON.stringify(result).includes(secret));
  };

  for (const text of ['First edit ✨', 'Replacement', '']) {
    await accepted('Controlled', text);
    assert.deepEqual(await js('[modelText, controlled.querySelector("[data-block] span").textContent]'), [text,text]);
  }
  assert.deepEqual(await js('editEvents'), Array(3).fill(['beforeinput','insertText',true,true]));
  await accepted('Simple', 'Line one\nLine two');
  assert.equal(await js('simple.innerText'), 'Line one\nLine two');
  await accepted('Simple', '');
  assert.equal(await js('simple.textContent'), '');
  await accepted('Plain', 'Replacement text');
  await accepted('Notes', 'First\nSecond');
  assert.deepEqual(await js('[plain.value, notes.value, fieldEvents]'), ['Replacement text','First\nSecond',['input','change']]);
  await accepted('Private', 'Local-only-value');
  assert.equal((await read()).find(row => row.name === 'Private').value, '');

  for (const name of ['Locked','Disabled','Button']) {
    assert.ok(!field(name).actions.includes('fill'));
    await refused(name, 'FILL_NOT_EDITABLE');
  }
  await refused('Redirect', 'FILL_NOT_EDITABLE');
  assert.equal(await js('plain.value'), 'Replacement text', 'focus transfer must not redirect insertion');
  await js('stale.replaceWith(stale.cloneNode(true)); true');
  await refused('Stale', 'STALE_ELEMENT_REFERENCE');
  await refused('Reverting', 'FILL_UNCONFIRMED');
  await refused('Removed', 'FILL_UNCONFIRMED');
  assert.deepEqual(await js('[reverting.textContent, edits, submissions, keyEvents]'), ['original',1,0,0]);

  for (const keys of ['Local fixture sentence 378', 'Local modifier 572+x']) {
    const result = await send('keys', {target:field('Plain').ref, keys});
    assert.equal(result.code, 'UNSUPPORTED_BROWSER_KEY');
    assert.equal(result.phase, 'keys');
    assert.ok(!JSON.stringify(result).includes(keys.split('+')[0]));
  }
  assert.equal(await js('keyEvents'), 0);
  console.log('Native browser editing passed: single evaluation, trusted edits, clear, controlled redraw, stale and redirected targets, no retries, submission or rejected-key echo.');
};

// Runs inside the disposable Electron guest. This editor redraws from its model and
// only accepts native beforeinput, so overwriting the DOM would lose the change.
function installEditors() {
  const form = document.createElement('form');
  form.innerHTML = '<style>[contenteditable]{min-height:20px;white-space:pre-wrap}</style>' +
    '<div id="controlled" contenteditable="true" aria-label="Controlled"><div data-block><span></span></div></div>' +
    '<div id="simple" contenteditable="plaintext-only" aria-label="Simple">seed</div>' +
    '<input id="plain" aria-label="Plain" value="seed"><textarea id="notes" aria-label="Notes"></textarea>' +
    '<input type="password" aria-label="Private"><input readonly aria-label="Locked">' +
    '<input disabled aria-label="Disabled"><button aria-label="Button">Submit</button>' +
    '<div id="redirect" contenteditable aria-label="Redirect"></div>' +
    '<div id="stale" contenteditable aria-label="Stale"></div>' +
    '<div id="reverting" contenteditable aria-label="Reverting">original</div>' +
    '<input id="removed" aria-label="Removed">';
  document.body.append(form);
  window.modelText = '';
  window.editEvents = [];
  window.fieldEvents = [];
  window.edits = window.submissions = window.keyEvents = 0;
  form.onsubmit = event => { event.preventDefault(); window.submissions++; };
  form.onkeydown = () => window.keyEvents++;
  const nativeValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
  Object.defineProperty(plain, 'value', {get:nativeValue.get, set:() => fieldEvents.push('own-setter')});
  for (const type of ['input','change']) plain.addEventListener(type, () => fieldEvents.push(type));
  for (const type of ['beforeinput','input','change']) controlled.addEventListener(type, event => {
    const span = controlled.querySelector('[data-block] span');
    editEvents.push([type,event.inputType,event.isTrusted,!!span]);
    if (type === 'beforeinput' && event.isTrusted && event.inputType === 'insertText') {
      event.preventDefault();
      window.modelText = event.data;
    }
    setTimeout(() => { if (span) span.textContent = modelText; }, 30);
  });
  redirect.onfocus = () => queueMicrotask(() => plain.focus());
  reverting.oninput = () => {
    window.edits++;
    setTimeout(() => { reverting.textContent = 'original'; }, 100);
  };
  removed.oninput = event => event.target.replaceWith(event.target.cloneNode(true));
  return true;
}
