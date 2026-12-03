
export type WireStatus = "connected" | "connecting" | "offline" | string;

export const OFFLINE_HOLD_MS = 2500;
const ONLINE_HOLD_MS = 200;

type Gate = {
  initialized: boolean;
  paintedOnline: boolean;
  pending: ReturnType<typeof setTimeout> | null;
  raw: WireStatus;
};

const gates = new Map<string, Gate>();

export function createReconnectRefresh(refresh: () => void): (status: WireStatus) => void {
  let connected = false;
  return status => {
    const next = status === "connected";
    const opened = next && !connected;
    connected = next;
    if (opened) refresh();
  };
}

function gateFor(id: string): Gate {
  let g = gates.get(id);
  if (!g) {
    g = {initialized: false, paintedOnline: false, pending: null, raw: "offline"};
    gates.set(id, g);
  }
  return g;
}

export function pushWireStatus(
  id: string,
  status: WireStatus,
  onStable: (online: boolean) => void,
): void {
  const g = gateFor(id);
  g.raw = status;
  const wantOnline = status === "connected";

  if (g.pending) {
    clearTimeout(g.pending);
    g.pending = null;
  }

  if (wantOnline) {
    if (g.paintedOnline) return;
    g.pending = setTimeout(() => {
      g.pending = null;
      if (g.raw !== "connected") return;
      g.initialized = true;
      g.paintedOnline = true;
      onStable(true);
    }, ONLINE_HOLD_MS);
    return;
  }

  if (!g.paintedOnline) {
    if (!g.initialized) {
      g.initialized = true;
      onStable(false);
    }
    return;
  }
  g.pending = setTimeout(() => {
    g.pending = null;
    if (g.raw === "connected") return;
    g.paintedOnline = false;
    onStable(false);
  }, OFFLINE_HOLD_MS);
}

export function resetWireStatus(id: string): void {
  const g = gates.get(id);
  if (!g) return;
  if (g.pending) clearTimeout(g.pending);
  gates.delete(id);
}
