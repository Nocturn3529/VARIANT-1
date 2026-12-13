import type {WorkbenchWebview} from "./browserBridge";
import {BrowserCommandError, browserDeadline, checkBrowserRequest} from "./browserLifecycle";

export const canFill = `element => !element.matches(':disabled,[aria-disabled="true"],[aria-readonly="true"]')
  && !element.readOnly && (
    element instanceof HTMLTextAreaElement ||
    (element instanceof HTMLInputElement && !['button','checkbox','file','hidden','image','radio','reset','submit'].includes(element.type)) ||
    (element.isContentEditable && !element.parentElement?.isContentEditable)
  )`;

const prepare = `
  const editable = ${canFill};
  if (!editable(element)) return false;
  element.focus();
  if (!element.isConnected || document.activeElement !== element || !editable(element)) return false;
  if (!element.isContentEditable) return 'field';
  document.getSelection().selectAllChildren(element);
  return 'editor';
`;

const ready = `
  if (document.activeElement !== element || !(${canFill})(element)) return false;
`;

const selectionIntact = `${ready}
  const selection = document.getSelection();
  if (!element.isContentEditable || selection.rangeCount !== 1) return false;
  const range = selection.getRangeAt(0);
  return element.contains(range.commonAncestorContainer) && range.toString() === element.textContent;
`;

function setField(value: string) {
  return `${ready}
    if (!(element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement)) return false;
    const field = element instanceof HTMLInputElement ? HTMLInputElement : HTMLTextAreaElement;
    const descriptor = Object.getOwnPropertyDescriptor(field['proto' + 'type'], 'value');
    descriptor.set.call(element, ${JSON.stringify(value)});
    element.dispatchEvent(new Event('input', {bubbles:true}));
    element.dispatchEvent(new Event('change', {bubbles:true}));
    return true;
  `;
}

function matches(value: string, editor: boolean) {
  if (!editor) return `return element.value === ${JSON.stringify(value)};`;
  return `
    if (!element.isContentEditable) return false;
    const actual = element.innerText.replaceAll('\\u00a0', ' ');
    const expected = ${JSON.stringify(value.replaceAll("\u00a0", " "))};
    if (actual === expected) return true;
    let last = element;
    while (last.lastChild) last = last.lastChild;
    return last.nodeName === 'BR' && actual === expected + '\\n';
  `;
}

export async function fillBrowserElement(
  guest: WorkbenchWebview, ref: string, text: string,
  executeElement: (ref: string, body: string) => Promise<unknown>, signal?: AbortSignal,
) {
  const refused = () => new BrowserCommandError("FILL_NOT_EDITABLE", "The target is unavailable for editing. Read the page and choose an editable field.", "fill");
  const mode = await executeElement(ref, prepare);
  if (mode !== "editor" && mode !== "field") throw refused();
  const editor = mode === "editor";
  const value = text.replace(/\r\n?/g, "\n");
  if (editor && (!guest.insertText || !await executeElement(ref, selectionIntact))) throw refused();
  checkBrowserRequest(signal);
  try {
    if (editor) {
      await browserDeadline(guest.insertText!(value), 5000, "fill", signal);
    } else if (!await executeElement(ref, setField(value))) {
      throw refused();
    }
    const verify = matches(value, editor);
    let matched = false;
    for (let i = 0; i < 4; i++) {
      await new Promise(resolve => setTimeout(resolve, 75));
      const accepted = await executeElement(ref, verify) === true;
      if (matched && accepted) return;
      matched = accepted;
    }
  } catch (error) {
    if (error instanceof BrowserCommandError && error.code === "FILL_NOT_EDITABLE") throw error;
  }
  throw new BrowserCommandError("FILL_UNCONFIRMED", "The edit may have occurred but could not be confirmed. Inspect the field before taking another action.", "fill");
}
