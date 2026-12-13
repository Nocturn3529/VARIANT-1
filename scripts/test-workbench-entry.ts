import assert from "node:assert/strict";
import {dropBounds, dropEdge} from "../frontend/main-deck/src/workbench/dropGuide";
import {chatIsDetached, dockChat, ingestChatWindows} from "../frontend/main-deck/src/workbench/chatWindowStore";
import {allPaneIds,findGroupOfPane,group,split,isLayoutNode,insertAtGroup,movePane,restoreWorkbenchLayout} from "../frontend/main-deck/src/workbench/layoutModel";
import {allocateTracks, childTracks, COLLAPSED_TRACK, paneInGrid, paneSide, trackFor, type TrackContext} from "../frontend/main-deck/src/workbench/trackModel";
import {
  __resetWorkbenchForTests, applyWorkbenchPreset, closePane, getWorkbenchState,
  isWorkbenchPaneVisible, revealPane, revealPreviewPane, setWorkbenchCompact,
  planWorkbenchMove, selectPane, closeFocusedPane, reopenLastClosed, cycleFocusedGroup, activateFocusedSlot, reorderWorkbenchPane, moveWorkbenchPane,
  canCloseWorkbenchGroup,closeWorkbenchGroup,setWorkbenchSplitWeights,flushWorkbenchLayout,
  saveWorkbenchPreset,
  resetWorkbenchLayout,
  adoptWorkbenchOwner, revealInitialProjectPane, chatPaneId, hidePane,
} from "../frontend/main-deck/src/workbench/workbenchStore";
import {collapseHistory, navigateTo, revealHistory} from "../frontend/main-deck/src/state/appStore";
import {
  beginFileEdit, cancelFileEdit, forgetFileDocument, getFileDocument, isFileDocumentDirty,
  loadFileDocument, saveFileDocument, updateFileDraft,
} from "../frontend/main-deck/src/workbench/fileDocumentStore";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import {createEditorWriter, readFileSnapshot, workbenchFileOperations} from "../electron-workbench-files";
import {reviewPath} from "../frontend/main-deck/src/workbench/diffModel";
import {terminalShortcut, terminalShortcutLabel} from "../frontend/main-deck/src/workbench/terminalShortcuts";
import {renamePreviewPath, previewCloseCandidates, closeSiblingPreviews, closePreview, getPreviewState, openFilePreview, reopenPreview,openBrowser} from "../frontend/main-deck/src/workbench/previewStore";
import {noteDisplayedSession,ingestSessions,setSessionContext,deleteSession} from "../frontend/main-deck/src/state/sessionStore";
import {openChatView,getChatViews} from "../frontend/main-deck/src/workbench/chatViewStore";
import {getTerminalSnapshot,ingestTerminal,disposeTerminalRuntime,setTerminalContext,setTerminalConnection} from "../frontend/main-deck/src/context/terminalStore";
import {revealPaneForStep, syncPaneFromActivity} from "../frontend/main-deck/src/workbench/activityRouting";
import {ingestChatProjects} from "../frontend/main-deck/src/state/chatProjectStore";
import {getChatState, initialChatState, setChatState} from "../frontend/main-deck/src/chat/stateCore";
import {ingestActivityMessage} from "../frontend/main-deck/src/chat/turn";
import {parseTurnSteps} from "../frontend/main-deck/src/chat/messages";
import {getToastState} from "../frontend/main-deck/src/state/toastStore";

async function testEvidenceOrigin() {
  const chatId = "origin-A";
  const before = getChatState();
  setChatState({...initialChatState(), sessionId:chatId, turnActive:true});
  ingestChatProjects({type:"chat:session",session:{id:chatId,project:{root:"C:\\Original",name:"Original"}}});
  noteDisplayedSession("other-B");
  ingestActivityMessage({type:"tool:activity",session_id:chatId,event:"tool:start",tool:"apply_patch",call_id:"origin-call",
    status:"running",text:"*** Update File: src/nested/report.ts",args_preview:"",title:"",surface:"main"});
  const step = parseTurnSteps(getChatState().turnSteps)![0];
  ingestChatProjects({type:"chat:session",session:{id:chatId,project:{root:"C:\\Different",name:"Different"}}});
  await revealPaneForStep(step,chatId);
  const preview = getPreviewState().tabs.at(-1)!;
  assert.equal(preview.target.path,"C:\\Original\\src\\nested\\report.ts","including after project reassignment and transcript rehydration");
  assert.equal(preview.ownerChatId,chatId);
  closePreview(preview.id);

  const legacy = {...step,evidence:[{id:"readme",kind:"file" as const,label:"README.md",value:"README.md"}]};
  const api = window.variant1Deck;
  window.variant1Deck = {...api,pickFolder:async() => null};
  const count = getPreviewState().tabs.length;
  await revealPaneForStep(legacy,chatId);
  assert.equal(getPreviewState().tabs.length,count,"cancelling an unbound relative path opens no file");
  assert.match(getToastState().message,/project folder/);
  window.variant1Deck = {...api,pickFolder:async()=>"/original/project"};
  await revealPaneForStep(legacy,chatId);
  assert.equal(getPreviewState().tabs.at(-1)?.target.path,"/original/project/README.md");
  closePreview(getPreviewState().tabs.at(-1)!.id);
  window.variant1Deck = api;
  noteDisplayedSession(null);
  setChatState(before);
}

async function testCommandActivityKeepsTerminalClosed() {
  const chatId = "one-shot-command";
  __resetWorkbenchForTests(true);
  noteDisplayedSession(chatId);
  adoptWorkbenchOwner(chatId);
  const terminal = chatPaneId("terminal", chatId);
  assert.equal(isWorkbenchPaneVisible(terminal), false);
  for (const event of ["tool:start", "tool:activity", "tool:result"]) {
    syncPaneFromActivity({chatId, event, tool: "run_command"});
    assert.equal(isWorkbenchPaneVisible(terminal), false, `${event} for a one-shot command must keep the Terminal closed`);
  }
  await revealPaneForStep({id: "command", kind: "tool", tool: "run_command", label: "Run command", ts: 0}, chatId);
  assert.equal(isWorkbenchPaneVisible(terminal), true, "the explicit trace action still reveals the Terminal");
  noteDisplayedSession(null);
}

function testSizingAndCompactNavigation() {
  __resetWorkbenchForTests(true);
  adoptWorkbenchOwner("fresh");
  assert.equal(getWorkbenchState().hidden[chatPaneId("files", "fresh")], true, "fresh chats keep empty panels closed");
  assert.equal(revealInitialProjectPane("fresh"), true, "first selected project reveals its files");
  assert.equal(getWorkbenchState().hidden[chatPaneId("files", "fresh")], false);
  __resetWorkbenchForTests(true);
  adoptWorkbenchOwner("fresh");
  hidePane(chatPaneId("files", "fresh"));
  assert.equal(revealInitialProjectPane("fresh"), false, "explicit visibility wins over automatic project reveal");
  __resetWorkbenchForTests();
  adoptWorkbenchOwner("saved");
  assert.equal(revealInitialProjectPane("saved"), false, "restored layouts are preserved");
  __resetWorkbenchForTests();
  const state = getWorkbenchState();
  const context: TrackContext = {hidden: state.hidden, known: new Set(allPaneIds(state.layout)), compact: false, height: 720};
  assert.equal(state.layout.type, "split");
  if (state.layout.type !== "split") throw new Error("Expected default split");
  const tracks = childTracks(state.layout, "row", context);
  const initial = allocateTracks(tracks.map(item => item.track), 1278, tracks.map(item => state.layout.type === "split" ? state.layout.weights[item.index] : 1));
  const wide = allocateTracks(tracks.map(item => item.track), 1678, [1, 3.4, 1.25]);
  assert.equal(initial[0], wide[0], "widening the window must not widen the history rail");
  assert.equal(initial[2], wide[2], "widening the window must not widen the file rail");
  assert.equal(wide[1] - initial[1], 400, "the conversation absorbs additional space");

  const column = split("column", [group(["files"]), group(["terminal"], {minimized: true})]);
  const columnTracks = childTracks(column, "column", context);
  const heights = allocateTracks(columnTracks.map(item => item.track), 600, [1.6, 1]);
  assert.equal(heights[1], COLLAPSED_TRACK, "the minimized wrapper must be only a tab strip");
  assert.equal(heights[0] + heights[1], 600, "the neighbor receives the released height");
  const constrained = allocateTracks([360, 280, 280].map(min => ({min, max: Infinity, preferred: null})), 600, [1, 1, 1]);
  assert.deepEqual(constrained, [360, 280, 280], "constrained panes scroll rather than shrink below declared minima");

  const previewId = "preview:file:sample";
  context.known = new Set([...context.known, previewId]);
  const previewColumn = split("column", [group([previewId]), group(["terminal"], {minimized: true})]);
  assert.equal(trackFor(previewColumn, "row", context)?.preferred, null,
    "a minimized terminal cannot turn its flexible preview neighbor into a thin fixed column");

  setWorkbenchCompact(true);
  assert.equal(paneSide(getWorkbenchState().layout, "history"), "left");
  for (const preset of ["default", "focus", "terminal-deck", "quad"]) {
    applyWorkbenchPreset(preset);
    collapseHistory();
    revealHistory();
    const compact = getWorkbenchState();
    const compactContext = {...context, compact: true, hidden: compact.hidden};
    assert.equal(compact.overlayPaneId, "history");
    assert.equal(compact.hidden.history, false);
    assert.equal(paneInGrid("workspace", compactContext), true, "history toggles cannot remove Chat from the grid");
    assert.equal(paneInGrid("history", compactContext), false, "History is an overlay in compact mode");
    assert.equal(isWorkbenchPaneVisible("history"), true);
    revealPane("files");
    assert.equal(getWorkbenchState().overlayPaneId, "files", "only the requested side pane is revealed");
  }
  setWorkbenchCompact(false);
  assert.equal(getWorkbenchState().overlayPaneId, null);
}

async function testDraftLifetimeAndWrites() {
  const moved = openFilePreview("/repo/folder/document");
  await loadFileDocument(moved, "/repo/folder/document", async () => ({ok:true,text:"original",revision:"first",mtimeMs:1}));
  beginFileEdit(moved);
  updateFileDraft(moved, "draft");
  renamePreviewPath("/repo/folder", "/repo/renamed");
  assert.equal(openFilePreview("/repo/renamed/document"), moved);
  const reused = openFilePreview("/repo/folder/document");
  assert.notEqual(reused, moved);
  const destination = getPreviewState().tabs.find(tab => tab.id === moved)!.target.path!;
  assert.equal(await saveFileDocument(moved, destination, async (path, text, _mtime, revision) => {
    assert.deepEqual([path, text, revision], ["/repo/renamed/document", "draft", "first"]);
    return {ok:true};
  }), true);
  closePreview(moved); closePreview(reused);
  const sibling = openFilePreview("/repo/name.md");
  const spaced = openFilePreview("/repo/name.md ");
  const literal = openFilePreview(reviewPath("/repo\\", "guide\\intro.md"));
  assert.notEqual(spaced, sibling);
  assert.equal(getPreviewState().tabs.find(tab => tab.id === spaced)?.target.path, "/repo/name.md ");
  assert.equal(getPreviewState().tabs.find(tab => tab.id === literal)?.target.path, "/repo\\/guide\\intro.md");
  assert.equal(reviewPath("C:\\repo", "guide/intro.md"), "C:\\repo\\guide\\intro.md");
  for (const tab of [sibling, spaced, literal]) closePreview(tab);
  if (process.platform !== "win32") {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), "variant-review-save-"));
    try {
      await fs.mkdir(path.join(root, "guide"));
      const name = "guide\\intro.md";
      const nested = path.join(root, "guide", "intro.md");
      await fs.writeFile(nested, "nested");
      await fs.writeFile(path.join(root, name), "literal");
      const tab = openFilePreview(reviewPath(root, name));
      const target = getPreviewState().tabs.find(item => item.id === tab)!.target.path!;
      const snapshot = await readFileSnapshot(target);
      assert.equal(snapshot.bytes.toString(), "literal");
      assert.equal((await createEditorWriter(undefined, workbenchFileOperations(path.resolve(__dirname, "..")))(target, "edited", snapshot.stat.mtimeMs, snapshot.revision)).ok, true);
      assert.equal(await fs.readFile(path.join(root, name), "utf8"), "edited");
      assert.equal(await fs.readFile(nested, "utf8"), "nested");
      closePreview(tab);
    } finally {
      await fs.rm(root, {recursive: true, force: true});
    }
  }
  const id = openFilePreview("C:\\review-fixture\\draft.txt", "draft.txt");
  const read = async () => ({ok: true, text: "Disk version", mtimeMs: 10});
  await loadFileDocument(id, "sample", read);
  beginFileEdit(id);
  updateFileDraft(id, "Unsaved working draft");
  navigateTo("memory");
  navigateTo("chat");
  await loadFileDocument(id, "sample", read);
  assert.equal(getFileDocument(id)?.text, "Unsaved working draft");
  assert.equal(getFileDocument(id)?.editing, true);
  assert.equal(isFileDocumentDirty(id), true);

  await loadFileDocument(id, "sample", async () => ({ok: true, text: "External edit", mtimeMs: 20}));
  assert.equal(getFileDocument(id)?.text, "Unsaved working draft");
  assert.equal(getFileDocument(id)?.mtimeMs, 10, "the original version remains the write fence");
  assert.equal(getFileDocument(id)?.conflict, true);
  await saveFileDocument(id, "sample", async (_path, text, mtime) => {
    assert.equal(text, "Unsaved working draft"); assert.equal(mtime, 10);
    return {ok: false, error: "Disk unavailable"};
  });
  assert.equal(getFileDocument(id)?.editing, true);
  assert.equal(getFileDocument(id)?.saving, false);
  assert.equal(getFileDocument(id)?.error, "Disk unavailable");
  assert.equal(getFileDocument(id)?.text, "Unsaved working draft", "failed saves retain the retryable buffer");

  window.confirm = () => false;
  assert.equal(closePreview(id), false);
  revealPane(`preview:${id}`);
  closePane(`preview:${id}`);
  assert.ok(getPreviewState().tabs.some(tab => tab.id === id), "keyboard/middle-close must use the same dirty guard");
  revealPane(`preview:${id}`);
  const groupId=findGroupOfPane(getWorkbenchState().layout,`preview:${id}`)!.id;
  assert.equal(canCloseWorkbenchGroup(groupId),false,"detached-window close checks unsaved previews before closing");
  closeWorkbenchGroup(groupId);
  assert.ok(getPreviewState().tabs.some(tab=>tab.id===id),"cancelled group close preserves its unsaved tab");
  const clean = openFilePreview("C:\\review-fixture\\clean.txt", "clean.txt");
  const {others}=previewCloseCandidates(clean,[id,clean]);
  assert.equal(closeSiblingPreviews(clean,others), false, "bulk close cannot silently discard another tab's edit");
  assert.ok(getPreviewState().tabs.some(tab => tab.id === id));
  assert.ok(!window.localStorage.getItem("variant1.workbench.preview-tabs.v1")?.includes("Unsaved working draft"),
    "tab persistence must not write file buffers to localStorage");

  let settle!: (value: {ok: boolean; mtimeMs: number}) => void;
  const saving = saveFileDocument(id, "sample", (_path, _text, mtime) => {
    assert.equal(mtime, undefined, "explicit overwrite omits the version fence");
    return new Promise(resolve => { settle = resolve; });
  }, true);
  assert.equal(getFileDocument(id)?.saving, true);
  window.confirm = () => true;
  assert.equal(closePreview(id), false, "an in-flight save cannot lose its owner");
  settle({ok: true, mtimeMs: 21});
  assert.equal(await saving, true);
  assert.equal(isFileDocumentDirty(id), false);
  assert.equal(getFileDocument(id)?.editing, false);
  assert.equal(closePreview(id), true);
  assert.equal(getFileDocument(id), undefined, "closing releases the buffer");
  assert.equal(reopenPreview(id), id);
  assert.equal(getFileDocument(id), undefined, "reopening starts from disk, not a discarded draft");
  closePreview(id); closePreview(clean);
}

async function testReadRaces() {
  const id = "read-race";
  await loadFileDocument(id, "sample", async () => ({ok: true, text: "Original", mtimeMs: 1}));
  let resolveRead!: (value: {ok: boolean; text: string; mtimeMs: number}) => void;
  const pending = loadFileDocument(id, "sample", () => new Promise(resolve => { resolveRead = resolve; }));
  beginFileEdit(id); updateFileDraft(id, "Typed after read began");
  resolveRead({ok: true, text: "Read result", mtimeMs: 2});
  await pending;
  assert.equal(getFileDocument(id)?.text, "Typed after read began");
  await cancelFileEdit(id, "sample", async()=>({ok:false,error:"File unavailable"}));
  assert.equal(getFileDocument(id)?.text, "Typed after read began", "cancel does not show a stale original when reload fails");
  assert.equal(getFileDocument(id)?.conflict, true);
  assert.equal(getFileDocument(id)?.editing, true);
  assert.equal(getFileDocument(id)?.error, "File unavailable");
  const cancelling = cancelFileEdit(id,"sample",()=>new Promise(resolve=>{resolveRead=resolve;}));
  updateFileDraft(id,"Typed during reload");
  resolveRead({ok:true,text:"External edit",mtimeMs:3});
  await cancelling;
  assert.equal(getFileDocument(id)?.text,"Typed during reload");
  await cancelFileEdit(id,"sample",async()=>({ok:true,text:"Latest on disk",mtimeMs:4,revision:"version-four"}));
  assert.equal(getFileDocument(id)?.text, "Latest on disk");
  assert.equal(getFileDocument(id)?.original, "Latest on disk");
  assert.equal(getFileDocument(id)?.revision, "version-four");
  assert.equal(getFileDocument(id)?.editing,false);
  assert.equal(getFileDocument(id)?.conflict,false);
  assert.equal(isFileDocumentDirty(id),false);
  const stale = loadFileDocument(id, "sample", () => new Promise(resolve => { resolveRead = resolve; }));
  forgetFileDocument(id);
  await loadFileDocument(id, "sample", async () => ({ok: true, text: "Reopened", mtimeMs: 3}));
  resolveRead({ok: true, text: "Old tab result", mtimeMs: 2});
  await stale;
  assert.equal(getFileDocument(id)?.text, "Reopened", "a closed tab's late read cannot update its replacement");
  forgetFileDocument(id);
}

function testTerminalShortcuts() {
  const keys={key:"`",code:"Backquote",ctrlKey:true,metaKey:false,shiftKey:false,altKey:false,isComposing:false};
  assert.equal(terminalShortcut(keys),"toggle");
  const shifted={...keys,shiftKey:true};
  assert.equal(terminalShortcut({...shifted,key:"~"}),"open");
  assert.equal(terminalShortcut({...shifted,key:"Dead"}),"open","physical key survives non-US layouts");
  assert.equal(terminalShortcutLabel("open"),"Ctrl+Shift+`");
  assert.equal(terminalShortcut({...shifted,key:"ArrowUp",code:"ArrowUp"}),"previous");
  assert.equal(terminalShortcut({...shifted,key:"ArrowDown",code:"ArrowDown"}),"next");
  assert.equal(terminalShortcut({...shifted,key:"W",code:"KeyW"}),"close");
  assert.equal(terminalShortcut({...shifted,metaKey:true}),undefined);
  assert.equal(terminalShortcut({...shifted,isComposing:true}),undefined);
}

async function testPreviewGroup() {
  const chatId="tab-order";
  __resetWorkbenchForTests(true);
  noteDisplayedSession(chatId);
  adoptWorkbenchOwner(chatId);
  const [a,b,c,other]=["a","b","c","other"].map(name=>{
    const id=openBrowser(`https://${name}.test/`,{newTab:true,ownerChatId:chatId});
    revealPreviewPane(id);
    return id;
  });
  const pane=(id:string)=>"preview:"+id;
  const current=()=>findGroupOfPane(getWorkbenchState().layout,pane(a))!;
  moveWorkbenchPane(pane(other),current().id,"right");
  assert.notEqual(current().id,findGroupOfPane(getWorkbenchState().layout,pane(other))!.id);
  reorderWorkbenchPane(current().id,pane(c),pane(a));
  const visible=current().panes.filter(id=>id.startsWith("preview:")).map(id=>id.slice(8));
  assert.deepEqual(visible,[c,a,b]);
  const candidates=previewCloseCandidates(a,visible);
  assert.deepEqual(candidates,{others:[c,b],right:[b]},"use the displayed order inside a single group");
  selectPane(current().id,pane(a));
  assert.equal(getPreviewState().selectedId,a);
  assert.equal(cycleFocusedGroup(1),pane(b));
  assert.equal(getPreviewState().selectedId,b);
  assert.equal(activateFocusedSlot(1),pane(c));
  assert.equal(getPreviewState().selectedId,c);
  assert.equal(openBrowser("https://selected.test/",{ownerChatId:chatId}),c,"navigation follows the selected slot");
  const before=getPreviewState().tabs.find(tab=>tab.id===c)!;
  hidePane(pane(c));
  for (const event of ["tool:start","tool:activity","tool:result"]) syncPaneFromActivity({chatId,event,tool:"browser_read"});
  assert.equal(isWorkbenchPaneVisible(pane(c)),false,"activity alone respects an individually hidden browser");
  await revealPaneForStep({id:"read",kind:"tool",tool:"browser_read",label:"Read",ts:0},chatId);
  assert.equal(isWorkbenchPaneVisible(pane(c)),true);
  assert.equal(getPreviewState().tabs.find(tab=>tab.id===c),before,"revealing a browser does not create a navigation intent");
  selectPane(current().id,pane(b));
  assert.equal(closeSiblingPreviews(a,candidates.right),true);
  assert.equal(getPreviewState().selectedId,a);
  assert.deepEqual(getPreviewState().tabs.filter(tab=>tab.ownerChatId===chatId).map(tab=>tab.id),[a,c,other]);
  for(const id of [a,c,other])closePreview(id);
  syncPaneFromActivity({chatId,event:"tool:start",tool:"browser_read"});
  assert.equal(getPreviewState().tabs.some(tab=>tab.ownerChatId===chatId),false,"a tool event cannot manufacture an empty browser tab");
  await revealPaneForStep({id:"manual",kind:"tool",tool:"browser_read",label:"Read",ts:0},chatId);
  const blank=getPreviewState().tabs.find(tab=>tab.ownerChatId===chatId)!;
  assert.equal(blank.target.url,"about:blank");
  syncPaneFromActivity({chatId,event:"tool:result",tool:"browser_read"});
  assert.equal(getPreviewState().tabs.find(tab=>tab.ownerChatId===chatId),blank);
  closePreview(blank.id);
  noteDisplayedSession(null);
}

function testDocking() {
  const rect = {left: 10, top: 30, width: 1200, height: 720};
  const zone = (x:number, y:number, stack = true) => dropEdge(rect, {clientX:10+1200*x,clientY:30+720*y}, stack);
  assert.deepEqual([zone(.04,.1),zone(.88,.5),zone(.95,.02),zone(.8,.98),zone(.5,.5)],
    ["left","right","top","bottom","center"],"the nearer edge wins in corners");
  assert.deepEqual([zone(.36,.5,false), zone(.5,.31,false), zone(.5,.5,false)], ["left","top","right"],
    "dragging chats uses the entire target for splits");
  const layout = split("row", [group(["history"]), group(["preview:hidden"]),
    group(["workspace"]), group(["owned:review:s"], {id:"popped"}),
    split("column", [group(["preview:one"], {id:"page"}),group(["terminal"], {id:"console",minimized:true})])]);
  const context: TrackContext = {height:720, hidden:{"preview:hidden":true}, compact:false,
    known:new Set(allPaneIds(layout)),nativeGroups:new Set(["popped"])};
  assert.equal(dropBounds(layout,"popped",context,rect),null);
  const preview = dropBounds(layout,"page",context,rect)!;
  assert.equal(preview.left + preview.width,rect.left + rect.width);
  assert.equal(preview.height,rect.height - COLLAPSED_TRACK - 1);
  assert.deepEqual(dropBounds(layout,"console",context,rect),{...preview,top:preview.top+preview.height+1,height:COLLAPSED_TRACK});
  __resetWorkbenchForTests();
  noteDisplayedSession("s");
  adoptWorkbenchOwner("s");
  const main = findGroupOfPane(getWorkbenchState().layout,"workspace")!;
  for (const edge of ["center","left","right","top","bottom"] as const) {
    assert.equal(planWorkbenchMove("chatview:s",main.id,edge),null,"the primary chat cannot split itself");
    moveWorkbenchPane("chatview:s",main.id,edge);
  }
  openChatView("s","Same title");
  assert.equal(getChatViews().some(row => row.id === "s"),false);
  openChatView("other","Same title");
  openChatView("other","Same title");
  assert.equal(allPaneIds(getWorkbenchState().layout).filter(id=>id==="chatview:other").length,1);
  assert.equal(getChatViews().filter(row=>row.id==="other").length,1);
  const second = findGroupOfPane(getWorkbenchState().layout,"chatview:other")!;
  moveWorkbenchPane("chatview:s",second.id,"bottom");
  assert.deepEqual(allPaneIds(getWorkbenchState().layout).filter(id=>id==="workspace" || id.startsWith("chatview:")).sort(),
    ["chatview:other","workspace"]);
  const native = {chat_id:"other",title:"Same title",focused:true};
  ingestChatWindows({revision:2,windows:[native]});
  assert.equal(isWorkbenchPaneVisible("chatview:other"),false);
  let docked = 0;
  dockChat("other",()=>{docked++;});
  ingestChatWindows({revision:1,windows:[]});
  assert.ok(chatIsDetached("other"));
  assert.equal(docked,0,"a stale close cannot make a duplicate tile");
  ingestChatWindows({revision:3,windows:[]});
  assert.equal(docked,1);
  assert.ok(isWorkbenchPaneVisible("chatview:other"));
  noteDisplayedSession("other");
  adoptWorkbenchOwner("other");
  assert.equal(findGroupOfPane(getWorkbenchState().layout,"chatview:other"),null);
  noteDisplayedSession(null);
  __resetWorkbenchForTests();
}

export async function run() {
  testDocking();
  testTerminalShortcuts();
  await testPreviewGroup();
  __resetWorkbenchForTests();
  noteDisplayedSession("close-A");
  const aFile = openFilePreview("shared.txt", undefined, "close-A");
  revealPreviewPane(aFile);
  const aGroup = findGroupOfPane(getWorkbenchState().layout,"preview:"+aFile)!;
  noteDisplayedSession("close-B");
  assert.equal(closeFocusedPane(aGroup.id),null, "a stale main group cannot close another chat's preview");
  const bFile = openFilePreview("shared.txt", undefined, "close-B");
  revealPreviewPane(bFile);
  closePane("preview:"+bFile);
  noteDisplayedSession("close-A");
  assert.equal(reopenLastClosed(),null, "B's recently closed preview cannot reopen from A");
  closePane("preview:"+aFile);
  noteDisplayedSession("close-B");
  assert.equal(reopenLastClosed(),"preview:"+bFile);
  assert.ok(!getPreviewState().tabs.some(t=>t.id===aFile));
  noteDisplayedSession("close-A");
  assert.equal(reopenLastClosed(),"preview:"+aFile);
  closePreview(aFile);closePreview(bFile);
  noteDisplayedSession(null);
  await testEvidenceOrigin();
  await testCommandActivityKeepsTerminalClosed();
  testSizingAndCompactNavigation();
  await testDraftLifetimeAndWrites();
  await testReadRaces();
  let writes = 0;
  const write = async () => { writes++; return {ok: true}; };
  await loadFileDocument("binary", "sample.db", async () => ({ok: true, binary: true, text: "", mtimeMs: 10}));
  beginFileEdit("binary"); updateFileDraft("binary", "replacement");
  assert.equal(getFileDocument("binary")?.kind, "binary");
  assert.equal(getFileDocument("binary")?.editing, false);
  assert.equal(await saveFileDocument("binary", "sample.db", write, true), false);
  assert.equal(writes, 0, "binary reads cannot call the text writer, including forced saves");
  await loadFileDocument("empty", "empty.txt", async () => ({ok: true, binary: false, text: "", mtimeMs: 10}));
  beginFileEdit("empty"); updateFileDraft("empty", "A real empty text file");
  assert.equal(await saveFileDocument("empty", "empty.txt", write), true);
  assert.equal(writes, 1);
  beginFileEdit("empty"); updateFileDraft("empty", "Keep this draft");
  await loadFileDocument("empty", "empty.txt", async () => ({ok: true, binary: true, text: "", mtimeMs: 11}));
  assert.equal(getFileDocument("empty")?.text, "Keep this draft");
  assert.equal(await saveFileDocument("empty", "empty.txt", write, true), false);
  assert.equal(writes, 1, "replacement with binary bytes revokes text save eligibility");
  forgetFileDocument("binary"); forgetFileDocument("empty");
  __resetWorkbenchForTests();
  const layout=getWorkbenchState().layout;
  if(layout.type!=="split")throw new Error("Expected a resizeable root");
  const originalSet=window.localStorage.setItem;let layoutWrites=0;
  window.localStorage.setItem=(key,value)=>{layoutWrites++;originalSet(key,value);};
  for(let i=0;i<100;i++)setWorkbenchSplitWeights(layout.id,[1,3,1+i/100],undefined,true);
  assert.equal(layoutWrites,0,"drag updates must not synchronously write storage for every movement");
  flushWorkbenchLayout();assert.equal(layoutWrites,3,"settled resize persists the three layout records once");
  window.localStorage.setItem=originalSet;
  noteDisplayedSession("preset-A");applyWorkbenchPreset("default");revealPane("files");
  const saved=await saveWorkbenchPreset("Reusable layout");assert.ok(saved);
  const presets=JSON.parse(window.localStorage.getItem("variant1.workbench.presets.v1")!);
  assert.ok(!JSON.stringify(presets[saved!]).includes("owned:"),"new presets contain resource kinds, not chat ownership");
  noteDisplayedSession("preset-B");assert.equal(applyWorkbenchPreset(saved!),true);
  assert.ok(allPaneIds(getWorkbenchState().layout).includes("owned:files:preset-B"));
  assert.ok(!allPaneIds(getWorkbenchState().layout).some(id=>id.includes("preset-A")));
  assert.equal(getWorkbenchState().hidden["owned:files:preset-B"],false);
  const browser=openBrowser("https://example.com",{ownerChatId:"preset-B"});revealPane(`preview:${browser}`);
  openChatView("view-C","C","right");
  const legacy=split("row",[group(["workspace"],{id:"legacy-chat"}),group(["owned:files:preset-A"],{id:"legacy-files"}),group([`preview:${browser}`,"chatview:view-C"],{id:"legacy-previews"})]);
  window.localStorage.setItem("variant1.workbench.presets.v1",JSON.stringify({legacy:{name:"Legacy",layout:legacy,hidden:{"owned:files:preset-A":false,"right:preset-A":true},windows:[]}}));
  assert.equal(applyWorkbenchPreset("legacy"),true);
  const ids=allPaneIds(getWorkbenchState().layout);
  assert.equal(ids.length,new Set(ids).size,"legacy live tabs are never inserted twice");
  assert.ok(ids.includes(`preview:${browser}`));assert.ok(ids.includes("chatview:view-C"));
  assert.equal(getWorkbenchState().hidden["right:preset-B"],true);
  resetWorkbenchLayout();
  const resetIds=allPaneIds(getWorkbenchState().layout);
  for(const kind of ["files","review","terminal"])assert.ok(resetIds.includes(`owned:${kind}:preset-B`),"reset keeps every resource assigned to the selected chat");
  assert.ok(!resetIds.some(id=>["files","review","terminal"].includes(id)),"reset does not leave orphan unowned resources");
  assert.ok(resetIds.includes(`preview:${browser}`) && resetIds.includes("chatview:view-C"),"reset preserves live browser and chat views");
  assert.deepEqual(getWorkbenchState().hidden,{files:true,review:true,terminal:true});
  assert.equal(isLayoutNode(split("row",[group(["duplicate"]),group(["duplicate"])])),false);
  const mixed = split("column", [
    group(["history", "chatview:one", "files", "terminal"], {id: "legacy-tools", active: "terminal"}),
    group(["chatview:two", "workspace"], {id: "legacy-main", active: "workspace", minimized: true, tabStrip: "always"}),
  ]);
  const restored = restoreWorkbenchLayout(mixed);
  assert.ok(isLayoutNode(restored));
  assert.ok(restored.type === "split" && restored.orientation === "row");
  const rail = findGroupOfPane(restored, "history")!;
  assert.deepEqual(restored.children[0], rail);
  assert.deepEqual(rail.panes, ["history"]);
  const tools = findGroupOfPane(restored, "files")!;
  assert.deepEqual(tools.panes, ["files", "terminal"]);
  assert.equal(tools.active, "terminal");
  assert.equal(tools.id, "legacy-tools");
  const main = findGroupOfPane(restored, "workspace")!;
  assert.equal(main.id, "legacy-main");
  for (const id of ["workspace", "chatview:one", "chatview:two"]) {
    const tile = findGroupOfPane(restored, id)!;
    assert.deepEqual(tile.panes, [id]);
    assert.ok(!tile.minimized && !tile.tabStrip);
  }
  assert.deepEqual(restoreWorkbenchLayout(restored), restored);
  const sized = {...restored, sizes: {[rail.id]: 257}};
  assert.deepEqual(restoreWorkbenchLayout(sized), sized);
  for (const position of ["left", "right", "top", "bottom", "center"] as const) {
    assert.equal(movePane(restored, "terminal", {groupId: rail.id, position}), restored);
    assert.equal(movePane(restored, "history", {groupId: main.id, position}), restored);
  }
  for (const [id, groupId] of [["chatview:two", tools.id], ["terminal", main.id], ["chatview:two", main.id]]) {
    const moved = movePane(restored, id, {groupId, position: "center"});
    assert.deepEqual(findGroupOfPane(moved, id)?.panes, [id]);
    assert.deepEqual(allPaneIds(moved).sort(), allPaneIds(restored).sort());
  }
  let combined = restored;
  for (const tool of ["review", "preview:browser"]) combined = movePane(combined, tool, {groupId: tools.id, position: "center"});
  assert.deepEqual(findGroupOfPane(combined, "files")?.panes, ["files", "terminal", "review", "preview:browser"]);
  const unique=split("row",[group(["one"],{id:"one"}),group(["two"],{id:"two"})]);
  assert.equal(allPaneIds(insertAtGroup(unique,"two","one","center")!).filter(id=>id==="one").length,1);
  const chatGroup=findGroupOfPane(getWorkbenchState().layout,"chatview:view-C")!;
  closeWorkbenchGroup(chatGroup.id,true);
  assert.ok(!allPaneIds(getWorkbenchState().layout).includes("chatview:view-C"),"group close unmounts the persistent iframe");
  assert.ok(!getChatViews().some(row=>row.id==="view-C"),"closed chat descriptors are removed");

  const survivor=openBrowser("https://example.org",{ownerChatId:"survivor"});
  openChatView("preset-B","Deleted chat","right");revealPane("terminal");
  setTerminalContext({send:()=>true,notify(){}});setTerminalConnection("connected");
  ingestTerminal({type:"execution:snapshot",chat_id:"preset-B",terminals:[{id:"deleted-terminal",state:"running"}],processes:[]});
  ingestTerminal({type:"terminal:accepted",chat_id:"preset-B",operation:"read",result:{entity:{id:"deleted-terminal",kind:"terminal"},frames:[{text:"retained output"}],next_cursor:1}});
  assert.equal(getTerminalSnapshot("preset-B").output,"retained output");
  let deletionRequest: unknown;
  setSessionContext({send:command=>{deletionRequest=command.request_id;return true;},notify(){}});
  assert.equal(deleteSession("preset-B"),true);
  assert.ok(getPreviewState().tabs.some(tab=>tab.id===browser),"delete dispatch does not close surfaces before success");
  ingestSessions({type:"chat:session:deleted",session_id:"preset-B",request_id:deletionRequest});
  ingestSessions({type:"chat:session:deleted",session_id:"preset-B"});
  assert.ok(!getPreviewState().tabs.some(tab=>tab.ownerChatId==="preset-B"));
  assert.ok(getPreviewState().tabs.some(tab=>tab.id===survivor));
  assert.equal(reopenPreview(browser),null,"deleted browser cannot return from reopen history");
  assert.ok(!allPaneIds(getWorkbenchState().layout).some(id=>id.includes("preset-B") || id===`preview:${browser}`));
  assert.equal(getTerminalSnapshot("preset-B").output,"");
  ingestTerminal({type:"execution:snapshot",chat_id:"preset-B",terminals:[{id:"late-terminal",state:"running"}]});
  assert.equal(getTerminalSnapshot("preset-B").terminals.length,0,"late events cannot recreate deleted runtimes");
  disposeTerminalRuntime();
  console.log("workbench behavior: fixed/minimized tracks, compact pane identity, draft lifetime, guarded close, write failures, and read races passed");
}
