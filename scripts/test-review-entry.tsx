import assert from "node:assert/strict";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {ReviewPanel} from "../frontend/main-deck/src/context/ReviewPanel";
import {DiffView} from "../frontend/main-deck/src/context/DiffView";
import {parseDiff} from "../frontend/main-deck/src/workbench/diffModel";
import {reviewTree} from "../frontend/main-deck/src/workbench/reviewTree";
import {syncPaneFromActivity} from "../frontend/main-deck/src/workbench/activityRouting";
import {noteDisplayedSession} from "../frontend/main-deck/src/state/sessionStore";
import {getPreviewState,closePreview,openFilePreview,openBrowser} from "../frontend/main-deck/src/workbench/previewStore";
import type {RuntimeApi} from "../frontend/main-deck/src/types";
import {PreviewPane} from "../frontend/main-deck/src/workbench/PreviewPane";

const patch = "diff --git a/sample.ts b/sample.ts\n--- a/sample.ts\n+++ b/sample.ts\n@@ -2,2 +2,3 @@\n old\n-removed\n+added\n+++ content, not a header\n\\ No newline at end of file\n";
const pause=()=>new Promise(resolve=>setTimeout(resolve,0));

export async function run() {
  const treeFiles=["backend/tests/same.ts","frontend/same.ts","README.md"].map(path=>({path,status:" M"}));
  assert.deepEqual(reviewTree(treeFiles,new Set()).map(row=>row.kind==="folder"?row.path:row.file.path),["backend","backend/tests","backend/tests/same.ts","frontend","frontend/same.ts","README.md"]);
  assert.equal(reviewTree(treeFiles,new Set(["backend"])).some(row=>row.kind==="file" && row.file.path==="backend/tests/same.ts"),false);
  assert.equal(reviewTree(treeFiles,new Set(["backend"]),"backend/tests").at(-1)?.kind,"file","search reveals matches inside collapsed folders");
  const parsed=parseDiff(patch);
  assert.equal(parsed.added,2);assert.equal(parsed.removed,1);
  assert.deepEqual(parsed.rows.filter(row=>row.type==="add").map(row=>row.newLine),[3,4]);
  assert.equal(parsed.rows.find(row=>row.type==="remove")?.oldLine,3);
  assert.equal(parseDiff(patch.replaceAll("\n","\r\n")).added,2);
  assert.equal(parseDiff("first\nsecond\n",true).rows.at(-1)?.newLine,2);
  assert.equal(parseDiff("@@ -0,0 +1 @@\n+one\n").rows.at(-1)?.newLine,1);
  assert.equal(parseDiff("diff --git a/old.ts b/new.ts\nsimilarity index 100%\nrename from old.ts\nrename to new.ts\n").added,0);
  assert.ok(parseDiff("x\n".repeat(8000),true).truncated);
  assert.ok(parseDiff("x".repeat(300000),true).truncated);
  const host=document.createElement("div");document.body.appendChild(host);const root=createRoot(host);
  let clipboard="";
  const diffRequests:Array<{file:string;scope:string;context?:number;commits?:string[]}>=[];
  const historyRequests:Array<{ref?:string;allBranches?:boolean}>=[];
  const priorApi=window.variant1Deck;
  const clipboardDescriptor=Object.getOwnPropertyDescriptor(window.navigator,"clipboard");
  Object.defineProperty(window.navigator,"clipboard",{configurable:true,value:{writeText:async(value:string)=>{clipboard=value;}}});
  HTMLElement.prototype.showPopover=()=>{};
  const fixtureFiles=[{path:"sample.ts",status:"MM",staged:true,added:2,removed:1}];
  window.variant1Deck={
    getWorkbenchGitStatus:async()=>({ok:true,root:"C:\\fixture",branch:"review",files:fixtureFiles}),
    getWorkbenchGitBranches:async()=>({ok:true,branches:[{ref:"refs/heads/other",name:"other",oid:"other-oid"}]}),
    getWorkbenchGitHistory:async(_root,options)=>{historyRequests.push(options);return {ok:true,resolvedOid:options.ref,commits:["a","b","c"].map((value,index)=>({oid:value.repeat(40),parents:[String.fromCharCode(value.charCodeAt(0)+1).repeat(40)],subject:`Fix review ${index+1}`,authorName:"Tester",committedAt:1,added:2,removed:1,statsComplete:true}))};},
    getWorkbenchReviewFiles:async()=>({ok:true,root:"C:\\fixture",files:fixtureFiles,aggregate:{added:2,removed:1,fileCount:1,binaryFiles:0,complete:true}}),
    getWorkbenchReviewDiff:async(_root,file,options)=>{diffRequests.push({file,scope:options.scope,context:options.context,commits:options.commits});return {ok:true,diff:patch,discardRevision:"fixture-revision",...(options.scope==='commit' && (options.commits?.length || 0)>1?{sections:options.commits!.map(oid=>({oid,diff:patch}))}:{})};},
    runWorkbenchGit:async()=>{throw new Error("Inspection must not mutate Git");},
  } as RuntimeApi;
  const button=(label:string)=>[...document.querySelectorAll<HTMLButtonElement>('button')].find(row=>row.textContent===label || row.getAttribute('aria-label')===label)!;
  try {
    await act(async()=>{root.render(<ReviewPanel directory={"C:\\fixture"} chatId="review-chat"/>);await pause();});
    assert.ok(host.querySelector('.workbench-diff__line.is-add'));
    assert.equal(host.querySelector('textarea'),null,'commit footer removed');
    assert.equal(host.querySelector('.workbench-review__files'),null,'changed files are hidden initially');
    assert.equal(diffRequests.at(-1)?.scope,'uncommitted');
    await act(async()=>button('Changed files').click());
    assert.ok(host.querySelector('.workbench-review__files'),'sidebar toggle reveals files');
    assert.equal(host.querySelector('.workbench-review__body')?.lastElementChild?.tagName,'ASIDE','files are on the right');
    const separator=host.querySelector<HTMLElement>('[aria-label="Resize changed files"]')!;
    await act(async()=>separator.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowLeft',bubbles:true})));
    assert.equal(host.querySelector<HTMLElement>('.workbench-review__files')!.style.flexBasis,'286px','keyboard expands the file sidebar');
    await act(async()=>separator.dispatchEvent(new KeyboardEvent('keydown',{key:'End',bubbles:true})));
    assert.equal(separator.getAttribute('aria-valuenow'),separator.getAttribute('aria-valuemax'),'sidebar expansion is capped');
    const hunk=host.querySelector<HTMLButtonElement>('.workbench-diff__hunk')!;
    await act(async()=>hunk.click());assert.equal(host.querySelector('.workbench-diff__line.is-add'),null);
    await act(async()=>hunk.click());
    await act(async()=>host.querySelector<HTMLButtonElement>('[aria-label="Open current file at line 4"]')!.click());
    assert.equal(getPreviewState().tabs.at(-1)?.target.line,4);
    await act(async()=>button('Actions for sample.ts').click());
    await act(async()=>button('Copy patch').click());
    assert.equal(clipboard,patch,'copy retains the patch outside visible rows');
    const originalDiff=window.variant1Deck!.getWorkbenchReviewDiff!;
    window.variant1Deck!.getWorkbenchReviewDiff=async(...args)=>args[2].copyPatch
      ? {ok:true,truncated:true,diff:'incomplete'} : originalDiff(...args);
    await act(async()=>button('Actions for sample.ts').click());
    await act(async()=>button('Copy patch').click());
    assert.equal(clipboard,patch,'an incomplete patch leaves the clipboard unchanged');
    assert.match(host.textContent || '',/complete patch could not be copied/);
    window.variant1Deck!.getWorkbenchReviewDiff=originalDiff;
    let revertCalls=0;
    let finishDiscard!: (value:{ok:boolean;error?:string;conflict?:boolean}) => void;
    window.variant1Deck!.runWorkbenchGit=(action,_root,args)=>{assert.equal(action,"revert");assert.deepEqual(args,{file:"sample.ts",discardRevision:"fixture-revision"});revertCalls+=1;return new Promise(resolve=>{finishDiscard=resolve;});};
    await act(async()=>button('Actions for sample.ts').click());
    assert.equal(button('Discard unstaged changes…'),undefined,'review mixed changes against the index before discard');
    await act(async()=>button('Review unstaged changes').click());
    assert.equal(diffRequests.at(-1)?.scope,'unstaged');
    await act(async()=>button('Actions for sample.ts').click());
    assert.equal(button('Unstage file'),undefined);
    await act(async()=>button('Discard unstaged changes…').click());
    const discardDialog=document.querySelector<HTMLDialogElement>('dialog.deck-confirm-dialog[open]');
    assert.ok(discardDialog,'discard opens confirmation dialog');
    const cancelBtn=[...discardDialog.querySelectorAll<HTMLButtonElement>('button')].find(row=>row.textContent==='Cancel')!;
    const closeBtn=discardDialog.querySelector<HTMLButtonElement>('[aria-label="Close"]')!;
    assert.equal(document.activeElement,cancelBtn,'destructive confirm dialog focuses Cancel first');
    closeBtn.focus();
    await act(async()=>{closeBtn.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true}));await pause();});
    assert.equal(revertCalls,0,'Enter on Close must not confirm discard');
    const confirmDiscardBtn=[...discardDialog.querySelectorAll<HTMLButtonElement>('button')].find(row=>row.textContent==='Discard')!;
    await act(async()=>{confirmDiscardBtn.click();await pause();});
    assert.equal(revertCalls,1,'Confirm invokes Git discard');
    let refreshed = false;
    const reviewPanel = host.querySelector<HTMLElement>('.workbench-review')!;
    Object.defineProperty(reviewPanel, 'getClientRects', {configurable:true,value:()=>[{}]});
    const readFiles = window.variant1Deck!.getWorkbenchReviewFiles!;
    window.variant1Deck!.getWorkbenchReviewFiles = async (...args) => { refreshed=true; return readFiles(...args); };
    await act(async()=>{window.dispatchEvent(new Event('focus')); await new Promise(resolve=>setTimeout(resolve,300));});
    assert.equal(refreshed,true,'the visible pane completed a refresh while Git was pending');
    refreshed=false;
    await act(async()=>finishDiscard({ok:false,conflict:true,error:'index.lock exists'}));
    assert.equal(refreshed,true,'a stale discard reloads the visible changes');
    assert.match(discardDialog.textContent || '',/index\.lock exists/,'rejected Git discard surfaces inline error in dialog');
    assert.doesNotMatch(discardDialog.textContent || '',/Discarded/,'rejected discard never claims Discarded');
    await act(async()=>cancelBtn.click());
    assert.equal(document.querySelector('dialog.deck-confirm-dialog[open]'),null,'Cancel closes dialog after failure');
    window.variant1Deck!.runWorkbenchGit=async()=>{throw new Error("Inspection must not mutate Git");};
    await act(async()=>host.querySelector<HTMLButtonElement>('.workbench-review__scope')!.click());
    await act(async()=>button('Staged').click());
    assert.equal(diffRequests.at(-1)?.scope,'staged');
    await act(async()=>button('Actions for sample.ts').click());
    assert.ok(button('Unstage file'));
    assert.equal(button('Stage file'),undefined);
    assert.equal(button('Discard unstaged changes…'),undefined);
    await act(async()=>button('Copy path').click());
    assert.equal(host.querySelector('[aria-label="Open current file at line 4"]'),null,'index coordinates cannot be presented as worktree coordinates');
    await act(async()=>host.querySelector<HTMLButtonElement>('.workbench-diff__expand')!.click());
    assert.equal(diffRequests.at(-1)?.context,53,'context expansion reads real unchanged lines');
    await act(async()=>host.querySelector<HTMLButtonElement>('.workbench-review__scope')!.click());
    await act(async()=>document.querySelector<HTMLButtonElement>('[data-commit-oid]')!.click());
    assert.equal(diffRequests.at(-1)?.scope,'commit');
    await act(async()=>document.querySelectorAll<HTMLButtonElement>('[data-commit-oid]')[2].click());
    assert.deepEqual(diffRequests.at(-1)?.commits,['a'.repeat(40),'c'.repeat(40)],'nonadjacent selections retain exact IDs');
    assert.equal(host.querySelectorAll('.workbench-review__commit-section').length,2,'separate patches keep commit boundaries visible');
    await act(async()=>document.querySelectorAll<HTMLButtonElement>('[data-commit-oid]')[0].dispatchEvent(new MouseEvent('click',{bubbles:true,shiftKey:true})));
    assert.deepEqual(diffRequests.at(-1)?.commits,['a'.repeat(40),'b'.repeat(40),'c'.repeat(40)],'shift selection chooses a complete range');
    assert.equal(host.querySelector('[aria-label="Open current file at line 4"]'),null,'historical line numbers cannot open wrong current source');
    await act(async()=>button('Review options').click());
    await act(async()=>button('Collapse all files').click());
    assert.equal(host.querySelector('.workbench-diff'),null);
    await act(async()=>button('Review options').click());
    await act(async()=>button('Expand all files').click());
    assert.ok(host.querySelector('.workbench-diff'));
    await act(async()=>host.querySelector<HTMLButtonElement>('.workbench-review__branch')!.click());
    await act(async()=>button('other').click());
    assert.equal(diffRequests.at(-1)?.scope,'branch','branch selection loads committed delta rather than resetting to live .gitignore');
    assert.equal(historyRequests.at(-1)?.ref,'refs/heads/other');
    assert.match(host.querySelector('.workbench-review__scope')!.textContent!,/All commits.*\+2/,'scope header shows aggregate changes');
    await act(async()=>host.querySelector<HTMLButtonElement>('.workbench-review__branch')!.click());
    await act(async()=>button('All branches').click());
    assert.equal(historyRequests.at(-1)?.allBranches,true);
    assert.match(host.textContent!,/Select commits to review/,'global history does not pretend to be one branch diff');
    await act(async()=>document.dispatchEvent(new MouseEvent('pointerdown',{bubbles:true,clientX:800,clientY:500})));
    assert.equal(document.querySelector('[data-deck-menu]'),null,'outside empty space dismisses the menu');
    window.variant1Deck!.getWorkbenchGitBranches=async()=>({ok:true,branches:[{ref:'refs/heads/newly-created',name:'newly-created',oid:'d'.repeat(40)}]});
    await act(async()=>host.querySelector<HTMLButtonElement>('.workbench-review__branch')!.click());
    assert.ok(button('newly-created'),'opening branch menu refreshes the catalog without remounting Review');
    await act(async()=>document.dispatchEvent(new MouseEvent('pointerdown',{bubbles:true,clientX:800,clientY:500})));
    await act(async()=>root.render(<DiffView text={"Binary files a/photo.png and b/photo.png differ\n"} binary/>));
    assert.match(host.textContent!,/Binary file changed/);
    await act(async()=>root.render(<DiffView text={"line\n".repeat(8000)} fullContents/>));
    assert.match(host.textContent!,/preview truncated/);
    assert.ok(host.querySelectorAll('[role="listitem"]').length<40,'large text has bounded DOM');
    await act(async()=>root.render(<DiffView text={"@@ -0,0 +1 @@\n+<img src=x onerror=alert(1)>\n"}/>));
    assert.equal(host.querySelector('img'),null,'patch contents remain inert text');
    await act(async()=>root.render(<DiffView text={"@@ -0,0 +1 @@\n+const value = 1;\n"} language="ts"/>));
    assert.ok(host.querySelector('.token-keyword'),'changed code reuses the safe tokenizer');
    let resolveOld:((value:Record<string,unknown>)=>void)|undefined;
    let resolveOldBranches:((value:Record<string,unknown>)=>void)|undefined;
    const api=window.variant1Deck!;
    api.getWorkbenchGitBranches=async(directory)=>directory==='C:\\old-project' ? new Promise(resolve=>{resolveOldBranches=resolve;}) : {ok:true,branches:[{ref:'refs/heads/new-project-branch',name:'new-project-branch',oid:'e'.repeat(40)}]};
    api.getWorkbenchReviewFiles=async(directory)=>directory==='C:\\old-project'
      ? new Promise(resolve=>{resolveOld=resolve;})
      : {ok:true,root:directory,files:[{path:'current.ts',status:' M'}]};
    await act(async()=>{root.render(<ReviewPanel directory={"C:\\old-project"}/>);await pause();});
    await act(async()=>{root.render(<ReviewPanel directory={"C:\\new-project"}/>);await pause();});
    await act(async()=>{resolveOld!({ok:true,root:'C:\\old-project',files:[{path:'stale.ts',status:' M'}]});await pause();});
    await act(async()=>{resolveOldBranches!({ok:true,branches:[{ref:'refs/heads/stale-project-branch',name:'stale-project-branch',oid:'f'.repeat(40)}]});await pause();});
    assert.match(host.textContent!,/current\.ts/);assert.doesNotMatch(host.textContent!,/stale\.ts/,'a prior project cannot overwrite the selected repository');
    await act(async()=>host.querySelector<HTMLButtonElement>('.workbench-review__branch')!.click());
    assert.ok(button('new-project-branch'));assert.equal(button('stale-project-branch'),undefined,'late catalog responses cannot replace the new project branches');
    const tab=getPreviewState().tabs.at(-1)!;
    const sourceApi={readWorkbenchFile:async()=>({ok:true,text:Array.from({length:8000},(_,index)=>`Line ${index+1}`).join("\n"),editable:true,mtimeMs:1})} as RuntimeApi;
    await act(async()=>{root.render(<PreviewPane tabId={tab.id} api={sourceApi}/>);await pause();});
    assert.equal(host.querySelector('.workbench-file-preview__selected-line code')?.textContent,'Line 4','the related preview selects the requested source line');
    assert.ok(host.querySelectorAll('[data-line]').length<40,'line navigation keeps a large source preview virtualized');
    const largeText="const a = 12; // example row\n".repeat(10_000);
    const largeApi={readWorkbenchFile:async()=>({ok:true,text:largeText,editable:true,mtimeMs:1})} as RuntimeApi;
    for (const line of [undefined,8500]) {
      const start=performance.now();
      await act(async()=>{
        const id=openFilePreview("/fixture/large.js","large.js","review-chat",line);
        root.render(<PreviewPane tabId={id} api={largeApi}/>);
        await pause();
      });
      assert.equal(host.querySelector(`[data-line="${line || 1}"] code`)?.textContent,"const a = 12; // example row");
      assert.equal(!!host.querySelector(".workbench-file-preview__selected-line"),!!line);
      assert.ok(host.querySelectorAll("*").length<200,"ordinary and linked large files keep a bounded number of mounted elements");
      console.log(`Large source line ${line || 1} rendered in ${Math.round(performance.now()-start)} ms (JSDOM)`);
    }
    noteDisplayedSession("review-chat");
    let browserId="";
    await act(async()=>{
      browserId=openBrowser("https://form.test/",{newTab:true,ownerChatId:"review-chat"});
      root.render(<PreviewPane tabId={browserId} api={null}/>);
    });
    const guest=host.querySelector("webview")!;
    const field=document.createElement("input");
    field.value="Unsaved form text";
    guest.appendChild(field);
    Object.assign(guest,{getWebContentsId:()=>1,loadURL:async()=>{field.value="";}});
    await act(async()=>{
      for (const event of ["tool:start","tool:activity","tool:result"]) syncPaneFromActivity({chatId:"review-chat",event,tool:"browser_read"});
    });
    assert.equal(host.querySelector("webview"),guest);
    assert.equal(field.value,"Unsaved form text","showing browser activity does not reload the guest");
    noteDisplayedSession(null);
    console.log('Review: unified parsing/gutters, hunk disclosure, bounded DOM, exact line navigation, copy, staged selection and scope/branch disclosure, real context expansion and footer removal passed');
  } finally {
    await act(async()=>root.unmount());host.remove();window.variant1Deck=priorApi;
    if(clipboardDescriptor)Object.defineProperty(window.navigator,'clipboard',clipboardDescriptor);else delete (window.navigator as unknown as Record<string,unknown>).clipboard;
    for(const tab of getPreviewState().tabs)closePreview(tab.id);
  }
}
