'use strict';

async function interact(request) {
  const {action, epoch, url} = request;
  const registry = Symbol.for('variant1.native.elements');
  const previous = globalThis[registry];
  const unchanged = () => location.href === url;
  if (!unchanged()) return 'stale';

  if (action === 'wait') {
    const until = performance.now() + request.timeout_ms;
    for (;;) {
      if (!unchanged()) return 'stale';
      let match;
      try { match = document.querySelector(request.selector); } catch { return 'invalid'; }
      const rect = match?.getBoundingClientRect();
      const shown = !!(rect?.width && rect.height && getComputedStyle(match).visibility === 'visible');
      const satisfied = {attached: !!match, detached: !match, visible: shown, hidden: !shown};
      if (satisfied[request.state]) return 'matched';
      const left = until - performance.now();
      if (left <= 0) return 'timeout';
      await new Promise(resolve => setTimeout(resolve, Math.min(left, 60)));
    }
  }

  const clip = (value, limit) => Array.from(String(value || '').slice(0, limit * 2)).slice(0, limit).join('');
  const compact = (value, limit = 500) => clip(value, limit).replace(/\s+/g, ' ').trim();
  const visible = (element) => {
    if (!element.isConnected || element.ownerDocument !== document ||
        element.closest('[inert],[hidden],[aria-hidden=true]')) return false;
    const rect = element.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return false;
    for (let node = element; node; node = node.parentElement) {
      const s = getComputedStyle(node);
      if (s.visibility !== 'visible' || s.display === 'none' || Number(s.opacity) === 0) return false;
    }
    return true;
  };
  const disabled = (el) => el.matches(':disabled') || !!el.closest('[aria-disabled=true]');
  const plain = (el) => el instanceof HTMLTextAreaElement || (el instanceof HTMLInputElement &&
    ['text', 'search', 'url', 'email', 'password', 'tel', 'number'].includes(el.type));
  const rich = (el) => el.isContentEditable && !el.parentElement?.isContentEditable;
  const editable = (el) => !disabled(el) && !el.readOnly && !el.closest('[aria-readonly=true]') &&
    (plain(el) || rich(el));
  const roleOf = (el, type) => {
    const role = compact(el.getAttribute('role'), 80);
    if (role) return role;
    if (el instanceof HTMLAnchorElement) return 'link';
    if (el instanceof HTMLSelectElement) return 'combobox';
    if (plain(el) || rich(el)) return 'textbox';
    if (['checkbox', 'radio'].includes(type)) return type;
    return el.matches('button, summary, input') ? 'button' : 'control';
  };
  const describe = (el) => {
    const type = el instanceof HTMLInputElement ? el.type : '';
    const name = compact(el.getAttribute('aria-label') || el.getAttribute('alt') ||
      el.getAttribute('title') || el.getAttribute('placeholder') || el.labels?.[0]?.innerText ||
      (plain(el) || el.isContentEditable ? '' : el.innerText));
    return {role: roleOf(el, type), name, input_type: type};
  };

  if (action === 'read') {
    const refs = new Map();
    const elements = [];
    let next = previous?.epoch === epoch ? previous.next : 0;
    const selector = 'a[href],button,input,textarea,select,summary,[role],[tabindex],[contenteditable],[onclick]';
    for (const el of document.querySelectorAll(selector)) {
      if (elements.length >= request.maxElements) break;
      if (!(el instanceof HTMLElement) || el.matches('input[type=file], input[type=hidden]') || !visible(el)) continue;
      const ref = 'b' + epoch + '-' + (++next);
      const meta = describe(el);
      const blocked = disabled(el);
      const actions = blocked ? [] : ['click', 'keys'];
      if (editable(el)) actions.push('fill');
      if (!blocked && el instanceof HTMLSelectElement) actions.push('select');
      refs.set(ref, {el, meta, actions, href: el.getAttribute('href')});
      elements.push({ref, ...meta, disabled: blocked, actions});
    }
    globalThis[registry] = {refs, epoch, next, url, document};
    return {
      url: location.href,
      title: clip(document.title, 512),
      text: clip(document.body?.innerText, request.maxChars),
      elements,
    };
  }

  if (previous?.epoch !== epoch || previous.url !== url || previous.document !== document) return 'stale';
  const target = previous.refs.get(request.ref);
  if (!target) return 'stale';
  const el = target.el;
  const current = () => unchanged() && el.isConnected && el.ownerDocument === document &&
    globalThis[registry] === previous && el.getAttribute('href') === target.href &&
    JSON.stringify(describe(el)) === JSON.stringify(target.meta);
  if (!current()) return 'stale';
  if (disabled(el) || !visible(el)) return 'unavailable';
  if (action === 'fill' && !editable(el)) return 'readonly';
  if (!target.actions.includes(action)) return 'unavailable';
  if (action === 'select') {
    if (!(el instanceof HTMLSelectElement) || (!el.multiple && request.values.length > 1)) return 'invalid';
    const options = Array.from(el.options);
    const requested = new Set(request.values);
    const byValue = new Map(), byLabel = new Map();
    for (const option of options) {
      for (const [map, key] of [[byValue, option.value], [byLabel, option.label]]) {
        if (requested.has(key)) map.set(key, map.has(key) ? null : option);
      }
    }
    const chosen = new Set();
    const encoder = new TextEncoder();
    let bytes = 0;
    for (const value of request.values) {
      const option = byValue.has(value) ? byValue.get(value) : byLabel.get(value);
      if (!option || option.matches(':disabled') || chosen.has(option)) return 'invalid';
      const size = encoder.encode(option.value).length;
      bytes += size;
      if (size > 4096 || bytes > 65536 || option.value.includes('\0')) return 'invalid';
      chosen.add(option);
    }
    const expected = options.filter(option => chosen.has(option));
    const values = expected.map(option => option.value);
    el.selectedIndex = -1;
    for (const option of chosen) option.selected = true;
    el.dispatchEvent(new Event('input', {bubbles: true, composed: true}));
    if (!current()) return 'unconfirmed';
    el.dispatchEvent(new Event('change', {bubbles: true}));
    await new Promise(resolve => setTimeout(resolve, 80));
    if (!current()) return 'unconfirmed';
    const selected = Array.from(el.selectedOptions);
    return selected.length === expected.length &&
      selected.every((option, i) => option === expected[i] && option.value === values[i])
        ? values : 'unconfirmed';
  }
  const dispatchInput = async (kind, dispatch) => {
    const navigation = globalThis.navigation;
    if (!navigation?.addEventListener) return dispatch();
    const link = kind === 'click' && el instanceof HTMLAnchorElement && el.hasAttribute('href') &&
      !el.hasAttribute('download') && (!el.target || el.target === '_self') ? el.href : null;
    let sent, transition, multiple = false, dispatching = true, resolve;
    const receipt = new Promise(done => { resolve = done; });
    const observe = event => {
      if (!sent && event.target === el && dispatching) sent = event;
    };
    const changed = event => {
      if (!sent || !event.isTrusted || event.destination.sameDocument !== false) return;
      if (!dispatching && (!link || sent.defaultPrevented || event.destination.url !== link ||
          (event.sourceElement != null && event.sourceElement !== el))) return;
      if (transition) multiple = true;
      transition = event;
      resolve();
    };
    window.addEventListener(kind, observe, true);
    navigation.addEventListener('navigate', changed, true);
    try {
      const result = dispatch();
      dispatching = false;
      if (result === 'applied' && sent && link && !sent.defaultPrevented && !transition) {
        await Promise.race([receipt, new Promise(done => setTimeout(done, 100))]);
      }
      if (result !== 'applied' || !transition) return result;
      if (multiple || transition.defaultPrevented || transition.signal.aborted ||
          transition.downloadRequest != null) return 'unconfirmed';
      return {dispatched: action, destination: transition.destination.url};
    } finally {
      navigation.removeEventListener('navigate', changed, true);
      window.removeEventListener(kind, observe, true);
    }
  };
  if (action === 'click') {
    el.scrollIntoView({block: 'nearest', inline: 'nearest', behavior: 'instant'});
    const rect = el.getBoundingClientRect();
    const top = document.elementFromPoint(
      (Math.max(rect.left, 0) + Math.min(rect.right, innerWidth)) / 2,
      (Math.max(rect.top, 0) + Math.min(rect.bottom, innerHeight)) / 2);
    if (!current()) return 'stale';
    if (disabled(el) || !top || !el.contains(top)) return 'unavailable';
    return dispatchInput('click', () => {
      el.click();
      return 'applied';
    });
  }

  el.focus({preventScroll: true});
  const focused = () => current() && document.activeElement === el && !disabled(el) && visible(el);
  if (!focused()) return 'unconfirmed';
  const selectAll = () => {
    if (plain(el)) {
      el.select();
    } else if (rich(el)) {
      const selection = window.getSelection();
      const range = document.createRange();
      range.selectNodeContents(el);
      selection.removeAllRanges();
      selection.addRange(range);
    }
  };
  const hasSelection = () => {
    const selection = window.getSelection();
    return !!selection?.rangeCount && el.contains(selection.anchorNode) && el.contains(selection.focusNode);
  };
  if (action === 'fill') {
    if (!editable(el)) return 'unconfirmed';
    const text = request.text.replace(/\r\n?/g, '\n');
    if (plain(el)) {
      const event = {bubbles: true, composed: true, inputType: 'insertReplacementText', data: text};
      if (!el.dispatchEvent(new InputEvent('beforeinput', {...event, cancelable: true})) ||
          !focused() || !editable(el)) return 'unconfirmed';
      el.value = text;
      el.dispatchEvent(new InputEvent('input', event));
      if (current()) el.dispatchEvent(new Event('change', {bubbles: true}));
    } else {
      selectAll();
      const selection = window.getSelection();
      if (!focused() || !hasSelection()) return 'unconfirmed';
      if (text || !selection.isCollapsed) document.execCommand(text ? 'insertText' : 'delete', false, text);
    }
    await new Promise(resolve => setTimeout(resolve, 80));
    if (!current() || !visible(el)) return 'unconfirmed';
    const value = plain(el) ? el.value : el.innerText;
    if (value === text || (!text && rich(el) && value === '\n' && !el.textContent)) return 'applied';
    return 'unconfirmed';
  }

  if (action !== 'keys') return 'unconfirmed';
  return dispatchInput('keydown', () => {
    const key = request.keys;
    const options = {...key, bubbles: true, composed: true, cancelable: true};
    const handled = !el.dispatchEvent(new KeyboardEvent('keydown', options));
    if (!handled && focused()) {
      if ((key.ctrlKey || key.metaKey) && !key.altKey && key.key.toLowerCase() === 'a') {
        selectAll();
      } else if (!key.ctrlKey && !key.metaKey && !key.altKey && editable(el)) {
        const insertion = key.key.length === 1;
        const line = key.key === 'Enter' && !(el instanceof HTMLInputElement);
        const command = insertion ? 'insertText' : line ? 'insertLineBreak' :
          key.key === 'Backspace' ? 'delete' : key.key === 'Delete' ? 'forwardDelete' : null;
        if (command) {
          if (rich(el) && !hasSelection()) return 'unconfirmed';
          if (!document.execCommand(command, false, insertion ? key.key : '')) return 'unconfirmed';
        }
      }
    }
    if (current()) el.dispatchEvent(new KeyboardEvent('keyup', options));
    return 'applied';
  });
}
