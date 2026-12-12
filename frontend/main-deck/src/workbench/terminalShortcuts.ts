const shortcuts = [
  {action:"toggle", key:"`", shift:false},
  {action:"open", key:"`", shift:true},
  {action:"next", key:"ArrowDown", shift:true},
  {action:"previous", key:"ArrowUp", shift:true},
  {action:"close", key:"w", shift:true},
] as const;
type EventKeys = Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "shiftKey" | "altKey" | "metaKey" | "isComposing">;

// These shortcuts use Control on macOS too. Shift changes the printable
// character on the backquote key, so prefer its physical key code.
export function terminalShortcut(event: EventKeys) {
  if (!event.ctrlKey || event.metaKey || event.altKey || event.isComposing) return;
  const key = event.code === "Backquote" || event.key === "~" ? "`"
    : event.key.length === 1 ? event.key.toLowerCase() : event.key;
  return shortcuts.find(item => item.shift === event.shiftKey && item.key === key)?.action;
}

export function terminalShortcutLabel(action: typeof shortcuts[number]["action"]): string {
  const item = shortcuts.find(row => row.action === action)!;
  return ["Ctrl", ...(item.shift ? ["Shift"] : []), item.key].join("+");
}
