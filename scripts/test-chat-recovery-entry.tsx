import assert from "node:assert/strict";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {__resetChatStoreForTests} from "../frontend/main-deck/src/chatStore";
import {ChatComposer} from "../frontend/main-deck/src/chat/ChatComposer";
import {ChatMessageList} from "../frontend/main-deck/src/chat/ChatMessageList";
import {ingestChat} from "../frontend/main-deck/src/chat/ingest";
import {parseChatWsMessage} from "../frontend/main-deck/src/protocol";
import {activateChatState, getChatState, getCachedChatState, initialChatState, setChatContext,
  setChatState, sharedTurnActive} from "../frontend/main-deck/src/chat/stateCore";
import {__resetTurnStoreForTests, turnController} from "../frontend/main-deck/src/state/turnStore";
import {__resetSessionStoreForTests, noteDisplayedSession, setSessionContext} from "../frontend/main-deck/src/state/sessionStore";
import {applySession} from "../frontend/main-deck/src/chat/session";
import {executionConnection, keepUnsentCopy, refreshExecutionStates, retryDeliveryCheck} from "../frontend/main-deck/src/chat/executionRecovery";
import {sendUserMessage, setChatDraft} from "../frontend/main-deck/src/chat/composer";
import {setChatConnection} from "../frontend/main-deck/src/chat/connection";
import {setGoalComposing} from "../frontend/main-deck/src/chat/goals";
import {resetTraceAnnotations} from "../frontend/main-deck/src/chat/annotations";
import {resetWireStatus} from "../frontend/main-deck/src/connectionUi";

const sent: Record<string, unknown>[] = [];
const notices: string[] = [];
const context = {send(row: Record<string, unknown>) {sent.push(row); return true;},
  notify(text: string) { notices.push(text); }, isOpen: () => true};
const route = {session_id: "A", client_id: "client", source: "chat", admission_id: "adm", run_id: "run"};
const incoming = (row: Record<string, unknown>) => ingestChat(parseChatWsMessage(row));
const lookup = (ticket: string) => sent.findLast(row => row.type === "chat:execution:get" && row.ticket_id === ticket)!;
const receipt = (ticket: string, status: string) => ({type: "chat:execution", session_id: "A",
  ticket_id: ticket, request_id: lookup(ticket).request_id, submission: {ticket_id: ticket, status}});

function reset() {
  executionConnection(false);
  resetWireStatus("chat");
  resetTraceAnnotations();
  __resetChatStoreForTests();
  __resetTurnStoreForTests();
  __resetSessionStoreForTests();
  sent.length = notices.length = 0;
  setChatContext(context);
  setSessionContext(context);
  setChatState({...initialChatState(), sessionId: "A", clientId: "client", connected: true});
  noteDisplayedSession("A");
  incoming({type: "hello", submission_origin: "attach_" + "a".repeat(32)});
}

function reconnect() {
  setChatConnection("offline");
  setChatConnection("connected");
  incoming({type: "hello", submission_origin: "attach_" + "b".repeat(32)});
}

async function withView(view: React.ReactNode, callback: (host: HTMLElement) => Promise<void>) {
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => root.render(view));
    await callback(host);
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}

async function testInitialCopy() {
  reset();
  const image = {id: "a", kind: "image" as const, name: "a.jpg", mime: "image/jpeg", size: 3, data: "YWJj"};
  const reference = {tabId: "tab", title: "Example", url: "https://example.test"};
  const draft = "  Keep original spacing  ";
  setChatState({...getChatState(), draft, attachments: [image], references: [reference]});
  assert.ok(sendUserMessage(draft));
  const ticket = getChatState().initialSubmission!.id;
  reconnect();
  for (let index = 0; index < 3; index++) {
    if (index) retryDeliveryCheck("A", ticket);
    incoming(receipt(ticket, "unknown"));
    assert.equal(getChatState().initialSubmission?.checkFailed, true);
  }
  // A projection can be idle while delivery is still uncertain.
  turnController.end({status: "interrupted"});
  setChatState({...getChatState(), turnActive: false, streaming: false});
  for (let index = 0; index < 10; index++) activateChatState("idle-" + index);
  assert.equal(getCachedChatState("A")?.initialSubmission?.id, ticket);
  activateChatState("A");
  const newer = {...image, id: "b", name: "b.jpg"};
  setChatState({...getChatState(), draft: "Newer", attachments: [newer]});
  await withView(<ChatComposer/>, async host => {
    const warning = host.querySelector(".composer-delivery-recovery")!;
    assert.match(warning.textContent || "", /may duplicate work/);
    const button = Array.from(warning.querySelectorAll("button")).find(element => element.textContent === "Keep unsent copy");
    assert.ok(button);
    await act(async () => button.click());
    assert.equal(host.querySelector(".composer-delivery-recovery"), null);
    assert.equal(host.querySelector<HTMLTextAreaElement>("#composer-input")?.value, draft + "\n\nNewer");
  });
  assert.equal(getChatState().initialSubmission, undefined);
  assert.deepEqual(getChatState().attachments, [image, newer]);
  assert.deepEqual(getChatState().references, [reference]);
  assert.equal(sent.filter(row => row.type === "chat").length, 1);
  assert.ok(sendUserMessage(getChatState().draft), "an explicit user action can send again");

  reset();
  assert.ok(sendUserMessage(draft));
  const liveTicket = getChatState().initialSubmission!.id;
  reconnect();
  incoming(receipt(liveTicket, "unknown"));
  assert.equal(sharedTurnActive(), true);
  keepUnsentCopy("A", liveTicket);
  assert.equal(sharedTurnActive(), false);
  assert.equal(getChatState().draft, draft);
  assert.equal(sent.filter(row => row.type === "chat").length, 1);
  assert.ok(sendUserMessage(draft));
  assert.equal(sent.at(-1)?.ticket_id, liveTicket, "re-sending an unchanged copy reuses the original ticket");
  assert.notEqual(sent.at(-1)?.request_id, liveTicket);
}

async function testActiveCopies() {
  for (const delivery of ["steer", "follow_up"] as const) {
    reset();
    incoming({type: "start", ...route});
    const text = "  Original " + delivery + "  ";
    assert.ok(sendUserMessage(text, delivery));
    const ticket = getChatState().pendingActiveInputs[0].optimisticTurnId;
    assert.match(ticket, /^attach_[a-f0-9]{32}\.[a-f0-9-]{36}$/);
    setChatDraft("Newer draft");
    reconnect();
    const read = sent.find(row => row.type === "chat:execution:get" && row.run_id === "run")!;
    incoming({type: "chat:execution", session_id: "A", request_id: read.request_id, observed_run_id: "run",
      observed_admission_id: "adm", busy: false});
    applySession({id: "A", runtime: {busy: false, input_queue: {type: "chat:queue_snapshot",
      schema: "variant1.input-queue.v1", session_id: "A", revision: 1, items: []}}, messages: []});
    assert.equal(getChatState().inputQueue.snapshot?.items.length, 0);
    assert.equal(sharedTurnActive(), false);
    assert.equal(getChatState().pendingActiveInputs[0]?.text, text);
    const stale = receipt(ticket, "absent");
    for (const other of [{ticket_id: "wrong"}, {session_id: "B"}, {request_id: "stale"},
      {submission: {ticket_id: "wrong", status: "absent"}}]) incoming({...stale, ...other});
    assert.equal(getChatState().draft, "Newer draft");
    incoming(receipt(ticket, "unknown"));
    await withView(<ChatComposer/>, async host => {
      const warning = host.querySelector(".composer-delivery-recovery")!;
      assert.match(warning.textContent || "", new RegExp("Original " + delivery));
      const check = Array.from(warning.querySelectorAll("button")).find(element => element.textContent === "Check delivery")!;
      await act(async () => check.click());
      assert.notEqual(lookup(ticket).request_id, stale.request_id);
      await act(async () => incoming(stale));
      assert.equal(getChatState().draft, "Newer draft", "a late old read cannot settle a retry");
      await act(async () => incoming(receipt(ticket, "unknown")));
      keepUnsentCopy("wrong", ticket);
      assert.equal(getChatState().pendingActiveInputs.length, 1);
      await act(async () => keepUnsentCopy("A", ticket));
    });
    assert.equal(getChatState().draft, text + "\n\nNewer draft");
    assert.equal(getChatState().pendingActiveInputs.length, 0);
    assert.equal(sent.filter(row => row.type === "chat").length, 1);
  }

  for (const status of ["queued", "admitted", "settled", "absent", "rejected"]) {
    reset();
    incoming({type: "start", ...route});
    sendUserMessage("First");
    sendUserMessage("Second", "follow_up");
    const [first, second] = getChatState().pendingActiveInputs.map(input => input.optimisticTurnId);
    reconnect();
    incoming(receipt(first, status));
    assert.deepEqual(getChatState().pendingActiveInputs.map(input => input.optimisticTurnId), [second]);
    assert.equal(getChatState().draft, status === "absent" || status === "rejected" ? "First" : "");
    incoming(receipt(second, "unknown"));
    incoming({type: "done", ...route, text: "Done"});
    assert.ok(sendUserMessage("A later turn"));
    incoming({type: "chat:rejected", session_id: "A", ticket_id: getChatState().initialSubmission!.id});
    assert.equal(getChatState().pendingActiveInputs[0]?.optimisticTurnId, second);
    assert.equal(sent.filter(row => row.type === "chat").length, 3);
  }

  reset();
  incoming({type: "start", ...route});
  sendUserMessage("No receipt");
  const input = getChatState().pendingActiveInputs[0];
  setChatState({...getChatState(), pendingActiveInputs: [{...input, sentAt: Date.now() - 16000}]});
  refreshExecutionStates();
  const checking = getChatState().pendingActiveInputs[0];
  assert.equal(checking.readId, lookup(input.optimisticTurnId).request_id);
  setChatState({...getChatState(), pendingActiveInputs: [{...checking, readAt: Date.now() - 16000}]});
  refreshExecutionStates();
  assert.ok(getChatState().pendingActiveInputs[0].checkFailed, "a missing read reply must still offer manual recovery");
}

function testGoalIsolation() {
  for (const type of ["chat:queue_rejected", "chat:rejected"]) {
    reset();
    incoming({type: "start", ...route});
    sendUserMessage("Older steering instruction");
    const ticket = getChatState().pendingActiveInputs[0].optimisticTurnId;
    setGoalComposing(true);
    setChatDraft("Independent objective");
    const rejection = {type, session_id: "A", client_id: "client", request_id: ticket,
      ticket_id: ticket, error: "request_queue_full"};
    for (const unrelated of [{client_id: "other"}, {session_id: "B"}, {ticket_id: "other"}, {request_id: "other"}]) {
      incoming({...rejection, ...unrelated});
      assert.equal(getChatState().pendingActiveInputs.length, 1);
    }
    incoming(rejection);
    incoming(rejection);
    assert.equal(getChatState().pendingActiveInputs.length, 0);
    assert.equal(getChatState().draft, "Independent objective");
    assert.equal(sharedTurnActive(), true);
    assert.ok(sendUserMessage(getChatState().draft));
    const goal = sent.at(-1)!;
    assert.deepEqual(goal, {type: "goal:submit", session_id: "A", request_id: goal.request_id, objective: "Independent objective"});
    incoming({type: "goal:accepted", session_id: "A", operation: "submit", request_id: goal.request_id,
      result: {goal: {goal_id: "new", session_id: "A", request_id: goal.request_id, objective: goal.objective,
        status: "active", version: 1, token_budget: null, tokens_used: 0, time_used_s: 0, created_at: 1, updated_at: 1}}});
    assert.equal(getChatState().draft, "Older steering instruction");
  }
}

function testTraceEvidence() {
  reset();
  incoming({type: "start", ...route});
  const liveCall = {type: "tool:activity", ...route, tool: "ipython", call_id: "cell"};
  incoming({...liveCall, event: "tool:start", status: "running"});
  incoming({type: "activity", ...route, event: "task:done", status: "ok"});
  incoming({...liveCall, event: "tool:start", status: "running"});
  assert.equal(getChatState().turnSteps[0].status, "interrupted", "a duplicate start cannot count as a result");
  incoming({...liveCall, event: "tool:result", status: "error", text: "Observed failure"});
  incoming({type: "done", ...route, text: "Done", status: "ok"});
  assert.equal(getChatState().messages.at(-1)?.steps?.[0].status, "error");

  for (const terminal of ["done", "task:done", "run:settled"]) {
    reset();
    incoming({type: "start", ...route});
    const call = {type: "tool:activity", ...route, tool: "ipython", call_id: "cell"};
    incoming({...call, event: "tool:start", text: "Original detail", status: "running"});
    if (terminal === "task:done") incoming({type: "activity", ...route, event: "task:done", status: "ok"});
    if (terminal === "run:settled") {
      incoming({type: "run:settled", ...route, status: "ok", receipt: {}});
      applySession({id: "A", runtime: {busy: false}, messages: [{role: "assistant", run_id: "run", text: "Done"}]});
    } else incoming({type: "done", ...route, text: "Done", status: "ok", durable: true});
    const step = () => getChatState().messages.at(-1)?.steps?.[0];
    assert.equal(step()?.status, "interrupted");
    assert.equal(step()?.rawStatus, "result_unobserved");
    const result = {...call, event: "tool:result", status: "ok", text: "Observed", duration_ms: 12};
    for (const unrelated of [{admission_id: "old"}, {session_id: "other"}, {run_id: "old"}, {call_id: "old"}]) {
      incoming({...result, ...unrelated});
      assert.equal(step()?.status, "interrupted");
    }
    incoming(result);
    assert.equal(step()?.status, "ok");
    assert.equal(step()?.detail, "Original detail");
    assert.equal(step()?.resultPreview, "Observed");
    assert.equal(sharedTurnActive(), false);
    const writes = () => sent.filter(row => row.type === "chat:session:annotate");
    assert.equal((writes().at(-1)?.steps as {status: string}[])[0].status, "ok");
    const count = writes().length;
    incoming({...result, status: "error", text: "Duplicate"});
    assert.equal(step()?.status, "ok");
    assert.equal(writes().length, count);
  }
}

function testPauseFailures() {
  reset();
  incoming({type: "start", ...route});
  const failed = {status: "failed", error: "Synthetic pause failure"};
  incoming({type: "cancelling", ...route, accepted: true, goal_pause: failed});
  assert.ok(getChatState().stopPending, "the accepted turn stop still takes effect");
  assert.match(notices.at(-1)!, /Could not pause the Goal.*Synthetic pause failure/);
  incoming({type: "cancelling", ...route, accepted: false, goal_pause: failed});
  assert.match(notices.at(-1)!, /Stop was not accepted.*Could not pause the Goal/);
  assert.equal(getChatState().stopPending, false);
  incoming({type: "chat:runtime:action:done", action: "stop_cell", id: "B", outcome: {goal_pause: failed}});
  assert.match(notices.at(-1)!, /Could not pause the Goal in B/);
  const count = notices.length;
  incoming({type: "cancelling", ...route, accepted: true, goal_pause: {status: "paused"}});
  incoming({type: "chat:runtime:action:done", action: "stop_cell", id: "A", outcome: {goal_pause: {status: "inactive"}}});
  assert.equal(notices.length, count);
}

async function testAnnouncements() {
  reset();
  setChatState({...getChatState(), messages: [{role: "assistant", text: "Old reply", runId: "run"}]});
  incoming({type: "start", ...route});
  await withView(<ChatMessageList/>, async host => {
    await act(async () => incoming({type: "run:settled", ...route, status: "ok", receipt: {}}));
    assert.equal(host.querySelector(".chat-completion-announcement")?.textContent?.trim(), "");
  });
  for (const populated of [false, true]) {
    reset();
    incoming({type: "start", ...route});
    incoming({type: "token", ...route, token: "Private partial"});
    await withView(<ChatMessageList/>, async host => {
      const announcement = () => host.querySelector(".chat-completion-announcement")?.textContent?.trim();
      await act(async () => {
        activateChatState("B");
        setChatState({...getChatState(), messages: populated ? [{role: "assistant", runId: "run", text: "Older reply"}] : []});
      });
      assert.equal(announcement(), "");
      await act(async () => {activateChatState("A"); setChatState(getChatState());});
      assert.equal(announcement(), "");
      await act(async () => incoming({type: "done", ...route, text: "Final reply"}));
      assert.equal(announcement(), "VARIANT-1 replied: Final reply");
      await act(async () => {activateChatState("B"); setChatState(getChatState());});
      assert.equal(announcement(), "");
    });
  }
}

export async function runChatRecovery() {
  try {
    await testInitialCopy();
    await testActiveCopies();
    testGoalIsolation();
    testTraceEvidence();
    testPauseFailures();
    await testAnnouncements();
    console.log("Chat delivery copies, Goal isolation, tool evidence, pause warnings and scoped announcements passed");
  } finally {
    reset();
  }
}
