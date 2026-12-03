export const macKeyboard = () => /Mac/i.test(globalThis.navigator?.platform || "");

export function primaryShortcut(event: Pick<KeyboardEvent, "ctrlKey" | "metaKey">): boolean {
  return macKeyboard() ? event.metaKey && !event.ctrlKey : event.ctrlKey || event.metaKey;
}
