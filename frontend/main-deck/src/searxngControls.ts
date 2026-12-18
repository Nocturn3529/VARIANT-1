import type {WsCommand} from "./protocol";

export type Action = "check" | "start" | "stop";
export type Review = Readonly<{
  action: Action;
  base: string;
  id: string;
  runtime: string;
  image: string;
  container: string;
  expires: number;
}>;
export type Status = {busy: boolean; error?: string; review?: Review};
type Pending = {action: Action; request: string; sent: number; review?: Review; approved?: boolean};

export function localService(base: string) {
  const match = /^http:\/\/(?:127\.0\.0\.1|localhost|\[::1\])(?::([1-9][0-9]{0,4}))?$/.exec(base);
  return !!match && match[0] === base && Number(match[1] || 80) <= 65535;
}

const refresh = "Refresh the saved search settings and review the action again.";
const uncertain = "The service did not confirm the action. Check its status before trying again.";

export function createSearxngControls(
  base: string,
  send: (request: WsCommand) => boolean,
  display: (value: Status) => void,
  reload: () => void,
) {
  let pending: Pending | null = null;
  let current: Review | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function clear(error?: string) {
    clearTimeout(timer);
    pending = null;
    current = null;
    display({busy: false, error});
  }

  function transmit(next: Pending, payload: WsCommand) {
    pending = next;
    current = null;
    clearTimeout(timer);
    const failure = next.approved ? uncertain : refresh;
    timer = setTimeout(() => clear(failure), next.approved ? 240_000 : 20_000);
    display({busy: true});
    if (!send({...payload, expected_base_url: base, request_id: next.request})) clear(failure);
  }

  function review(action: Action) {
    if (pending || current || !localService(base)) return;
    transmit({action, request: crypto.randomUUID(), sent: performance.now()},
      {type: "searxng:status", review: action});
  }

  function decide(row: Review, approved: boolean) {
    if (pending || current !== row) return;
    if (row.expires <= performance.now()) return clear(refresh);
    const type = row.action === "check" ? "searxng:status" :
      row.action === "start" ? "searxng:start" : "searxng:stop";
    transmit({action: row.action, request: crypto.randomUUID(), sent: performance.now(), review: row, approved},
      {type, approved, review_id: row.id});
  }

  function ingest(message: Record<string, unknown> | null) {
    if (!message) {
      if (pending || current) clear(pending?.approved ? uncertain : undefined);
      return;
    }
    if (!pending || message.type !== "searxng:status" || message.request_id !== pending.request) return;
    const {action, sent, review: row, approved} = pending;
    if (message.ok !== true || message.action !== action || message.base_url !== base ||
        message.operation !== (row ? "decision" : "review")) return clear(approved ? uncertain : refresh);
    if (row) {
      if (message.review_id !== row.id || message.approved !== approved ||
          message.container_name !== row.container || message.docker_image !== row.image ||
          typeof message.ready !== "boolean" || typeof message.running !== "boolean" ||
          typeof message.owned !== "boolean") return clear(approved ? uncertain : refresh);
      clear();
      if (approved) reload();
      return;
    }
    const {review_id: id, expires_in_ms: ttl, runtime, docker_image: image, container_name: container} = message;
    if (typeof id !== "string" || !/^[0-9a-f]{64}$/.test(id) ||
        typeof ttl !== "number" || !Number.isSafeInteger(ttl) || ttl < 1 || ttl > 120_000 ||
        typeof runtime !== "string" || !["docker", "podman", ""].includes(runtime) ||
        typeof container !== "string" || !/^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$/.test(container) ||
        typeof image !== "string" || !/^[a-z0-9][a-zA-Z0-9._:/@-]{0,383}$/.test(image) ||
        !Array.isArray(message.allowed_actions) || !message.allowed_actions.includes(action) ||
        (action !== "check" && (!runtime || message.managed !== true || message.docker_available !== true)) ||
        (action === "stop" && (message.owned !== true || message.running !== true)) ||
        (action === "start" && (message.running !== false || message.ready !== false))) return clear(refresh);
    const remaining = sent + ttl - performance.now();
    if (remaining <= 0) return clear(refresh);
    clearTimeout(timer);
    pending = null;
    current = {action, base, id, runtime, image, container, expires: sent + ttl};
    timer = setTimeout(() => clear("Review expired. Choose the action again."), remaining);
    display({busy: false, review: current});
  }

  function dispose() {
    clearTimeout(timer);
    current = null;
    pending = null;
  }

  return {review, decide, ingest, dispose};
}
