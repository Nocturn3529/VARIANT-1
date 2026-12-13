'use strict';
const fs=require('node:fs'),path=require('node:path'),os=require('node:os'),assert=require('node:assert/strict');
const root=path.resolve(__dirname,'..'),output=process.versions.electron ? process.env.VARIANT1_FIXTURE_EVIDENCE : require('./native-test-artifacts')('composer');
async function launch(){
  const {spawn}=require('node:child_process'),temporary=fs.mkdtempSync(path.join(os.tmpdir(),'variant1-composer-'));
  fs.mkdirSync(output,{recursive:true});
  await require('./native-browser-fixture')(temporary,'test-composer-native-entry.tsx');
  const electron = require('electron');
  const executable = process.platform === 'darwin' ? await require('./start-desktop').macDevelopmentExecutable(electron) : electron;
  const child=spawn(executable,[__filename,...process.argv.slice(2)],{cwd:root,windowsHide:true,stdio:['ignore','pipe','pipe'],env:{...process.env,VARIANT1_COMPOSER_TEST_DIR:temporary, VARIANT1_FIXTURE_EVIDENCE:output}});
  let log='';for(const stream of [child.stdout,child.stderr])stream.on('data',chunk=>{log+=chunk;process.stdout.write(chunk)});
  const timer=setTimeout(()=>child.kill(),60000);
  try{
    const code=await new Promise((resolve,reject)=>{child.once('error',reject);child.once('exit',resolve)});process.exitCode=code===0?0:1;
    if(code===0&&process.argv.includes('--record-motion'))require('node:child_process').execFileSync('ffmpeg',['-y','-hide_banner','-loglevel','error','-framerate','20','-i',path.join(temporary,'frames','frame-%04d.png'),'-vf','pad=ceil(iw/2)*2:ceil(ih/2)*2','-c:v','libx264','-crf','18','-pix_fmt','yuv420p','-movflags','+faststart',path.join(output,'control-motion.mp4')],{windowsHide:true,stdio:'inherit'});
  }
  finally{clearTimeout(timer);fs.writeFileSync(path.join(output,'native.log'),log);
    if(path.dirname(temporary)===path.resolve(os.tmpdir())&&path.basename(temporary).startsWith('variant1-composer-'))fs.rmSync(temporary,{recursive:true,force:true,maxRetries:5,retryDelay:150});}
}
async function native(){
  const {app,BrowserWindow,protocol}=require('electron'),boot=require('../electron-app-boot');
  const temporary=path.resolve(process.env.VARIANT1_COMPOSER_TEST_DIR||'');assert.equal(path.dirname(temporary),path.resolve(os.tmpdir()));assert.ok(path.basename(temporary).startsWith('variant1-composer-'));
  app.setPath('userData',path.join(temporary,'profile'));boot.applyGpuFlags(app);boot.registerVariant1Scheme(protocol);
  let win,passed=false;const checks=[],errors=[];
  const delay=ms=>new Promise(resolve=>setTimeout(resolve,ms));
  try{
    await app.whenReady();boot.registerVariant1Protocol(protocol,temporary);
    win=new BrowserWindow({...require('../electron-app-windows').windowFrame,show:false,width:1440,height:900,webPreferences:{preload:path.join(root,'deck-preload.js'),sandbox:true,contextIsolation:true,nodeIntegration:false,backgroundThrottling:false}});
    win.webContents.on('console-message',event=>{if(event.level==='error')errors.push(event.message)});
    win.webContents.on('render-process-gone',(_,details)=>errors.push(JSON.stringify(details)));
    const run=source=>win.webContents.executeJavaScript(source,true);
    async function until(source,label){for(let i=0;i<100;i++){if(await run(source))return;await delay(30);}throw new Error('Timeout: '+label)}
    const click=selector=>run(`document.querySelector(${JSON.stringify(selector)}).click()`);
    const check=async(source,label)=>{assert.equal(await run(source),true,label);checks.push(label)};
    const capture=async(name,crop=false)=>{
      await run('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))');await delay(60);
      let rect;
      if(crop)rect=await run(`(()=>{const r=document.querySelector('.composer-zone').getBoundingClientRect();return {x:Math.floor(r.x),y:Math.floor(r.y),width:Math.ceil(r.width),height:Math.ceil(r.height)}})()`);
      fs.writeFileSync(path.join(output,name+'.png'),(await win.webContents.capturePage(rect)).toPNG());
    };
    const within=`(()=>{const root=document.querySelector('#composer'),c=root.getBoundingClientRect();const actions=root.dataset.running==='true'?['.composer-delivery-choice','.composer-pause','.composer-delivery-send']:['#send-button'];return [...actions,'#attach-button','#composer-voice','#model-button','.composer__send-group','#context-meter-button'].every(selector=>{const e=document.querySelector(selector),r=e.getBoundingClientRect();return r.width>0&&r.left>=c.left&&r.right<=c.right+1&&r.bottom<=c.bottom+1})})()`;
    await win.loadURL('variant1://app/frontend/main-deck/index.html');win.show();win.focus();await until(`!!document.querySelector('#model-button')&&document.hasFocus()`,'mounted and focused');await delay(150);
    const footerFits = `(()=>{const f=document.querySelector('.section-footer').getBoundingClientRect();const items=[...document.querySelectorAll('.footer-cache,.footer-mutation,.footer-version')].map(e=>e.getBoundingClientRect());return f.height===24 && items.length===3 && items.every(r=>r.width>0&&r.top>=f.top&&r.bottom<=f.bottom+1) && items[0].left>f.width/2 && items[0].right<=items[1].left && items[1].right<=items[2].left && items[2].right<=f.right})()`;
    const alignedRail = `(()=>{const cap=document.querySelector('.titlebar__rail:not([hidden])'),panel=document.querySelector('.history-panel'),sash=document.querySelector('.workbench-sash--row');if(!cap||!panel||!sash)return false;const r=cap.getBoundingClientRect(),p=panel.getBoundingClientRect();return r.top===0 && Math.abs(r.bottom-p.top)<1 && Math.abs(r.right-sash.getBoundingClientRect().left)<1 && getComputedStyle(cap).boxShadow!=='none'})()`;
    await check(alignedRail,'the sidebar divider meets the header at the resize handle');
    const railWidth = await run("document.querySelector('.titlebar__rail').getBoundingClientRect().width");
    await run("document.querySelector('.workbench-sash--row').dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowRight',bubbles:true}))");
    await until("document.querySelector('.titlebar__rail').getBoundingClientRect().width !== "+railWidth,'sidebar resized');
    await check(alignedRail,'the header divider follows the resized sidebar');
    await run("document.querySelector('.workbench-sash--row').dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowLeft',bubbles:true}))");
    if (process.platform === 'darwin') {
      assert.deepEqual(win.getWindowButtonPosition(), {x:12,y:10});
      assert.equal(app.isPackaged, false);
      const {build} = require('../package.json');
      const contents = path.resolve(path.dirname(process.execPath), '..');
      require('node:child_process').execFileSync('/usr/bin/codesign', ['--verify', '--deep', '--strict', path.dirname(contents)]);
      const readPlist = key => require('node:child_process').execFileSync('/usr/bin/plutil',
        ['-extract', key, 'raw', '-o', '-', path.join(contents, 'Info.plist')], {encoding: 'utf8'}).trim();
      assert.equal(readPlist('CFBundleIdentifier'), build.appId + '.dev');
      const bundleIcon = path.join(contents, 'Resources', readPlist('CFBundleIconFile'));
      assert.deepEqual(fs.readFileSync(bundleIcon), fs.readFileSync(path.join(root, build.mac.icon)));
      assert.equal(require('../electron-app-icon').applyDockIcon({app, appRoot:root}), false);
      checks.push('macOS uses the branded development bundle and its canonical Dock artwork');
      await check(`(()=>{const r=document.querySelector('.history-panel .sessions-wordmark')?.getBoundingClientRect();return !document.querySelector('.window-actions') && r?.height===16 && r.top>=40})()`,'the larger wordmark has at least 16px of space below the native Mac buttons');
    } else {
      await check("document.querySelectorAll('.window-actions button').length===3",'custom window controls remain available');
    }
    await check(footerFits,'cache, Mutation, and the version fit inside the 24px footer');
    const fitsNotice = `(()=>{
      const box=document.querySelector('.chat-browser-status'), rail=box.parentElement;
      const n=box.getBoundingClientRect(), c=document.getElementById('composer').getBoundingClientRect();
      return rail.classList.contains('chat-notices') && !document.querySelector('.messages-frame .chat-notice')
        && n.left>=c.left-1 && n.right<=c.right+1 && n.bottom<=c.top && c.top-n.bottom<=10
        && rail.scrollWidth<=rail.clientWidth && box.scrollWidth<=box.clientWidth;
    })()`;
    await run('window.composerFixture.notice("login_required",1)');
    await until('!!document.querySelector(".chat-browser-status")','sign-in notice');await delay(220);
    await check(fitsNotice,'browser notice sits directly above the composer');
    await check(`document.querySelector('.chat-browser-status').offsetHeight<=36`,'short browser notice uses one compact row');
    await capture('notice-browser',true);
    const wideSize=win.getContentSize();
    win.setContentSize(465,610);
    await run('window.composerFixture.notice("connection_failed",2,"The connection ended before the selected browser profile finished opening. Check your browser settings and try again.")');
    await until(`!!document.querySelector('.chat-browser-status [aria-label="Show details"]')`,'narrow notice details');
    await delay(210);
    await check(fitsNotice,'narrow notice fits the chat column without covering the draft');
    await capture('notice-narrow',true);
    await click('.chat-browser-status [aria-label="Show details"]');
    await check(`document.querySelector('.chat-notice__copy').scrollWidth <= document.querySelector('.chat-notice__copy').clientWidth`,'long diagnostics can be expanded');
    await click('.chat-browser-status [aria-label="Collapse details"]');
    await run('window.composerFixture.notice("connection_failed",3,"Choose another profile or retry the connection.",true)');
    await until(`document.querySelectorAll('.chat-browser-status .browser-state-actions button').length===4`,'all browser recovery actions');
    await delay(150);
    await check(`${fitsNotice} && (()=>{
      const text=document.querySelector('.chat-browser-status .chat-notice__copy');
      return text.clientWidth >= text.querySelector('strong').offsetWidth;
    })()`,'browser recovery actions leave room for the full warning');
    await capture('notice-actions',true);
    win.setContentSize(360,550);await delay(220);
    await check(fitsNotice,'browser actions wrap within a very narrow chat');
    await click('[aria-label="Dismiss browser notice"]');
    await until('!document.querySelector(".chat-browser-status")','browser notice dismissed');
    win.setContentSize(...wideSize);await delay(180);
    await run('window.composerFixture.notice("ready",4);window.composerFixture.toast()');
    await until('!!document.querySelector("#toast.visible")','receipt visible');await delay(220);
    await check(`(()=>{
      const t=document.querySelector('#toast').getBoundingClientRect(), c=document.querySelector('#composer').getBoundingClientRect();
      return Math.abs(t.left+t.width/2-c.left-c.width/2)<2 && c.top-t.bottom>=4 && c.top-t.bottom<=12;
    })()`,'short receipts follow the composer in the chat column');
    await until('!document.querySelector("#toast.visible")','receipt faded');
    await run('window.composerFixture.interrupted()');
    await until(`!!document.querySelector('.chat-notices .chat-turn-error') && !!document.querySelector('.chat-notices .chat-recovery-banner')`,'task notices');
    await delay(200);
    await check(`(()=>{
      const rail=document.querySelector('.chat-notices'), rect=rail.getBoundingClientRect();
      return rail.scrollWidth<=rail.clientWidth && rect.height <= 82 && rect.bottom<=document.querySelector('#composer').getBoundingClientRect().top;
    })()`,'recovery and task errors share one bounded area');
    await capture('notice-recovery',true);
    await click('[aria-label="Dismiss task error"]');
    await click('[aria-label="Dismiss recovery notice"]');
    await until('!document.querySelector(".chat-notice")','all notices dismissed');
    await run('window.composerFixture.seed(false)');await delay(100);
    const pressKey = keyCode => {
      for (const type of ['keyDown','keyUp']) win.webContents.sendInputEvent({type,keyCode});
    };
    await run("document.querySelector('.footer-version').focus()");
    pressKey('Space');
    await until("!!document.querySelector('dialog.updates-overlay[open]')",'version opens Updates');
    await capture('footer-updates');
    pressKey('Escape');
    await until("!document.querySelector('dialog.updates-overlay')",'Updates closed');
    await check("document.activeElement===document.querySelector('.footer-version')",'closing Updates returns keyboard focus to the build version');
    await check(within,'all existing controls fit the wide composer');await capture('composer-wide');await capture('composer-detail',true);
    await check(`!document.querySelector('.composer__footer,.composer-hint,.composer-disclaimer')&&!document.querySelector('#composer-input').hasAttribute('aria-describedby')`,'marked helper text and disclaimer are removed without a dangling description');
    await check(`!!document.querySelector('.composer__send-group #context-meter-button')`,'context meter is in the delivery toolbar');
    await check("!document.querySelector('.composer-expand,.composer-mention,.composer-slash,.composer-divider')",'no standalone mention, command, separator or expand controls');
    await click('#attach-button');
    await until("!!document.querySelector('.composer-tools')",'composer tools open');
    await run("[...document.querySelectorAll('.composer-tools button')].find(button=>button.textContent.includes('Expand editor')).click()");
    await until("document.activeElement.id==='composer-input'",'editor focus');
    await check("document.querySelector('#composer').dataset.expanded==='true' && document.activeElement.id==='composer-input'",'expanded editor receives focus');
    pressKey('Escape');
    await until("document.querySelector('#composer').dataset.expanded==='false'",'Escape returns to the compact editor');
    await run('window.composerFixture.startToolTurn()');
    await until("document.querySelector('.footer-mutation')?.disabled",'a tool turn blocks mutation changes');
    await run('window.composerFixture.finishToolTurn()');
    await until("document.querySelector('.footer-mutation')?.disabled===false",'settlement rechecks the tool lock');
    await click('.footer-mutation');
    await check(`(()=>{const b=document.querySelector('.footer-mutation');return b.disabled && b.getAttribute('aria-pressed')==='false' && b.textContent.includes('Turning on')})()`,'Mutation keeps the confirmed state while the request is pending');
    await run('window.composerFixture.acknowledgeMutation()');
    await until("document.querySelector('.footer-mutation')?.getAttribute('aria-pressed')==='true'",'confirmed activation');
    await check(`(()=>{const b=document.querySelector('.footer-mutation'),s=getComputedStyle(b);return !b.disabled && b.textContent.includes('On') && !b.querySelector('.deck-switch__track') && s.boxShadow==='none' && !b.getAnimations({subtree:true}).some(a=>a instanceof CSSAnimation)})()`,'confirmed Mutation is a quiet text button');
    await click('#model-button');await until(`!!document.querySelector('[data-model-option]')`,'models loaded');
    await check(`document.activeElement?.getAttribute('aria-label')==='Search models'`,'model search receives keyboard focus');
    const capturePicker=async name=>{
      await delay(180);
      const rect=await run(`(()=>{const r=document.querySelector('#model-menu').getBoundingClientRect();return {x:Math.floor(r.x)-6,y:Math.floor(r.y)-6,width:Math.ceil(r.width)+12,height:Math.ceil(r.height)+12}})()`);
      fs.writeFileSync(path.join(output,name+'.png'),(await win.webContents.capturePage(rect)).toPNG());
    };
    await run('window.composerFixture.largeCatalog()');
    await until("document.querySelector('[data-model-option]')?.dataset.modelOption==='kimi-k3.1-pro'",'large provider catalog ready');
    await click('.model-picker__favorite');
    await click('.model-picker__options-trigger');
    const pickerFits=`(()=>{const p=document.querySelector('#model-menu'),r=p.getBoundingClientRect();return r.x>=0&&r.y>=0&&r.right<=innerWidth&&r.bottom<=innerHeight&&[p,...p.querySelectorAll('.model-picker__row,.model-picker__effort-menu,.model-picker__body')].every(e=>e.scrollWidth<=e.clientWidth+1)})()`;
    await check(pickerFits,'large picker and reasoning levels fit at desktop size');
    await check(`document.querySelector('.model-picker__effort-menu [aria-pressed=true]')?.textContent==='High'`,'OpenCode Go shows the confirmed effort');
    await capturePicker('catalog');
    const previous=win.getContentSize();
    win.setContentSize(435,610);await delay(210);
    await check(pickerFits,'provider filters and effort options fit a compact window');
    await check(`getComputedStyle(document.querySelector('.model-picker__compact')).display!=='none'`,'narrow catalog has a compact filter');
    await capturePicker('catalog-compact');
    win.setContentSize(...previous);await delay(180);
    await click('[aria-label="Refresh models"]');
    await until("!!document.querySelector('[data-model-option=reasoning-fixture]')",'small catalog refreshed');
    await run("document.querySelector('.model-picker__search input').focus()");
    await win.webContents.insertText('reasoning-fixture');
    await until(`document.querySelectorAll('[data-model-option]').length===1 && document.querySelector('[data-model-option]').textContent.includes('Reasoning model')`,'typing immediately filters models');
    await click('.model-picker__options-trigger');
    await check(`!!document.querySelector('.model-picker__effort-menu')`,'reasoning options open by explicit action');await capture('model-picker');
    await run(`document.querySelector('#model-menu').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}))`);
    await until(`!document.querySelector('#model-menu')`,'escape dismissal');
    await check(`document.activeElement?.id==='model-button'`,'Escape restores model trigger focus');
    await click('#model-button');await until(`document.querySelectorAll('[data-model-option]').length>1`,'models');
    await run(`document.querySelectorAll('[data-model-option]')[1].click()`);
    await until(`document.querySelector('#model-button').getAttribute('aria-busy')==='true'`,'setting pending');
    await check(`document.querySelector('[aria-label="Send message"]').disabled`,'Send waits for actual model acknowledgement');
    await check(`document.querySelector('.footer-mutation').disabled&&document.querySelector('.footer-mutation').title.includes('model change')`,'Mutation is disabled with an accurate reason while model settings apply');
    await run('window.composerFixture.acknowledge()');await until(`!document.querySelector('[aria-label="Send message"]').disabled`,'applied setting');
    await check(`document.querySelector('#model-button').textContent.includes('reasoning fixture')`,'confirmed route is shown');
    await run('void window.composerFixture.prepare()');await until(`!!document.querySelector('.composer-preparation')`,'attachment preparation');
    await check(`document.querySelector('[aria-label="Send message"]').disabled`,'Send cannot omit a file still being prepared');
    await until(`!!document.querySelector('.context-chip')&&!document.querySelector('.composer-preparation')`,'file ready');
    await capture('attachment-ready',true);
    await click('[aria-label="Send message"]');await until(`window.composerFixture.commands.some(c=>c.type==='chat')`,'send');
    await check(`window.composerFixture.commands.find(c=>c.type==='chat').attachments[0].text==='Native attachment content'`,'prepared file reaches the actual composer send');
    await run('window.composerFixture.seed(true)');await delay(100);
    const pulseRunning = "document.querySelector('.history-pulse')?.getAnimations({subtree:true}).some(a=>a.playState==='running')";
    await check(pulseRunning, 'working chat animates in history');
    await run('window.composerFixture.reduceMotion(true)');
    await until("!!document.querySelector('.history-pulse') && !"+pulseRunning,'a still indicator remains with reduced motion');
    await run('window.composerFixture.reduceMotion(false)');
    await until(pulseRunning,'working animation follows the motion preference');
    await click('#attach-button');
    await until("!!document.querySelector('.composer-tools')",'tools available during a turn');
    await check("document.querySelector('.composer-tools').textContent.includes('Open Peers')&&!document.querySelector('.composer-tools').textContent.includes('Attach files')",'peer inbox stays accessible during a turn without offering disabled attachments');
    pressKey('Escape');await until("!document.querySelector('.composer-tools')",'close tools');
    await check(within,'active delivery and model controls fit the composer');await capture('composer-working',true);
    win.setSize(850,680);await delay(180);await check(within,'all controls remain available in a narrow chat panel');await check(footerFits,'footer controls fit the narrower window');await capture('composer-narrow');
    await click('#context-meter-button');await until(`!!document.querySelector('#context-meter-menu')`,'context panel');
    await check(`(()=>{const r=document.querySelector('#context-meter-menu').getBoundingClientRect();return r.top>=7&&r.left>=7&&r.right<=innerWidth-7&&r.bottom<=innerHeight-7})()`,'context panel is bounded to the viewport');
    await check("document.querySelector('#context-meter-button').title.includes('Last model input') && document.querySelector('#context-meter-menu').textContent.includes('one model request')",'context describes usage for one model input');
    await check("(()=>{const panel=document.querySelector('#context-meter-menu');return panel.scrollHeight<=panel.clientHeight+1})()",'the full context breakdown and Refresh are visible together');
    await capture('context-narrow');
    await run(`document.querySelector('#context-meter-menu').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true,cancelable:true}))`);
    await until(`!document.querySelector('#context-meter-menu')`,'context closed');
    await check(`!!document.querySelector('[aria-label="Pause task"]')&&!document.querySelector('[aria-label="Stop response"]')`,'running exposes Pause, not Stop');
    await click('[aria-label="Pause task"]');
    await until(`document.querySelector('#composer-status')?.textContent.includes('Pausing after current step')`,'pause request accepted');
    await check(`!document.querySelector('[aria-label="Stop response"]')`,'pausing does not expose Stop before the boundary');
    await run('window.composerFixture.pauseAtBoundary()');
    await until(`!!document.querySelector('[aria-label="Resume task"]')&&!!document.querySelector('[aria-label="Stop response"]')`,'paused controls');
    await click('[aria-label="Stop response"]');await click('[aria-label="Stop response"]');
    await check(`window.composerFixture.commands.filter(c=>c.type==='cancel').length===1`,'repeated Stop clicks emit one cancellation request');
    await check(`document.querySelector('[aria-label="Stop response"]').disabled`,'Stop shows pending until task settlement');
    const originalSize=win.getContentSize();
    await click('[aria-label="Overview"]');
    for(const density of ["comfortable","compact"]){
      win.setContentSize(760,520);
      await run(`window.composerFixture.system("${density}")`);
      await until('document.querySelectorAll(".live-performance-metrics .deck-metric__value").length===16',"four System panels");
      await delay(180);
      await check(`(()=>{
        const grid=document.querySelector(".live-performance-grid");
        return grid.scrollHeight<=grid.clientHeight+1 && [...grid.querySelectorAll(".deck-metric__value")].every(node=>
          node.clientHeight>=parseFloat(getComputedStyle(node).lineHeight)-1 && node.scrollHeight<=node.clientHeight+1)
          && [...grid.querySelectorAll(".live-performance-chart")].every(svg=>svg.clientHeight>=100 && svg.clientWidth>=160);
      })()`,density+" System keeps the large graphs and all 16 values readable at 760 × 520");
      await capture("system-"+density);
    }
    await run('window.composerFixture.system("comfortable",2)');
    await until('document.querySelectorAll(".live-performance-panel").length===5',"extra GPU panel");
    await check(`(()=>{
      const grid=document.querySelector(".live-performance-grid");grid.scrollTop=grid.scrollHeight;
      return grid.scrollTop>0 && grid.lastElementChild.getBoundingClientRect().bottom<=grid.getBoundingClientRect().bottom+1;
    })()`,"additional GPUs remain reachable by scrolling");
    await click('[aria-label="Close overview"]');win.setContentSize(...originalSize);
    win.focus();await until('document.hasFocus()','motion study focus');
    await run('window.composerFixture.showMotionStudy()');await until(`!!document.querySelector('#motion-study .mic-glyph__wave')`,'motion study');
    win.focus();await until(`document.querySelector('#motion-study .composer-mic-glyph').dataset.motion==='on'`,'motion study active');await delay(100);
    await check(`document.querySelector('#motion-study .mic-glyph__wave').getAnimations({subtree:true}).some(a=>a.playState==='running')`,'recording state animates its decorative waveform');
    await run('window.composerFixture.reduceMotion(true)');await delay(100);
    await check(`document.querySelector('#motion-study').getAnimations({subtree:true}).every(a=>a.playState!=='running')`,'reduced motion stops the microphone animation');
    await run('window.composerFixture.reduceMotion(false)');await delay(100);
    win.hide();await until(`document.querySelector('#motion-study .composer-mic-glyph').dataset.motion==='off'`,'hidden motion suspended');
    await check(`document.querySelector('#motion-study').getAnimations({subtree:true}).every(a=>a.playState!=='running')`,'hidden windows do not keep the micro animations running');
    win.show();win.focus();await until(`document.querySelector('#motion-study .composer-mic-glyph').dataset.motion==='on'`,'visible motion resumed');
    if(process.argv.includes('--record-motion')){
      const frames=path.join(temporary,'frames');fs.mkdirSync(frames);
      const rect=await run(`(()=>{const r=document.querySelector('#motion-study').getBoundingClientRect();return {x:Math.floor(r.x),y:Math.floor(r.y),width:Math.ceil(r.width),height:Math.ceil(r.height)}})()`);
      const recordingStarted=Date.now();
      for(let frame=0;frame<40;frame++){
        fs.writeFileSync(path.join(frames,'frame-'+String(frame).padStart(4,'0')+'.png'),(await win.webContents.capturePage(rect)).toPNG());await delay(Math.max(0,recordingStarted+(frame+1)*50-Date.now()));
      }
    }
    assert.deepEqual(errors,[]);passed=true;console.log('Composer native acceptance passed: '+checks.length+' interaction/layout checks; no model, backend or microphone.');
  }catch(error){errors.push(error.stack);console.error(error);if(win&&!win.isDestroyed())fs.writeFileSync(path.join(output,'failure.png'),(await win.webContents.capturePage()).toPNG());}
  finally{fs.writeFileSync(path.join(output,'native-receipt.json'),JSON.stringify({passed,checks,errors,fixture:'actual Deck components with deterministic local protocol callbacks; no model/backend/microphone'},null,2));win?.destroy();app.exit(passed?0:1);}
}
(process.versions.electron?native():launch()).catch(error=>{console.error(error);process.exitCode=1});
