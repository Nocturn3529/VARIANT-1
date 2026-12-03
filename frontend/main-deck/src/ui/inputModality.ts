const NAVIGATION_KEYS = new Set(["Tab", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown"]);

export function installInputModality(doc: Document = document): () => void {
  const root = doc.documentElement;
  root.dataset.input = "pointer";
  const key = (event: KeyboardEvent) => {
    if (NAVIGATION_KEYS.has(event.key) && !event.ctrlKey && !event.metaKey && !event.altKey) root.dataset.input = "keyboard";
  };
  const pointer = () => { root.dataset.input = "pointer"; };
  doc.addEventListener("keydown", key, true);
  doc.addEventListener("pointerdown", pointer, true);
  return () => {
    doc.removeEventListener("keydown", key, true);
    doc.removeEventListener("pointerdown", pointer, true);
  };
}
