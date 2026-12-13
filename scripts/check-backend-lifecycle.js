'use strict';

const assert = require('node:assert/strict');
const {spawn, execFile} = require('node:child_process');
const {promisify} = require('node:util');
const {EventEmitter} = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const exec = promisify(execFile);

module.exports = async function checkBackendLifecycle({tempDir, managerFor, writeRecord, listen, closeServer, healthServer, VERSION}) {
  // Deliberately healthy, same-version endpoints: health alone cannot tell
  // whether a legacy desktop's log reader and owner are still present.
  for (const kind of ['orphan', 'legacy-orphan', 'recycled', 'live', 'legacy-live', 'independent', 'unknown', 'legacy-unknown', 'legacy-empty', 'legacy-malformed', 'invalid']) {
    const file = path.join(tempDir, kind+'-owner.json');
    const protectedOwner = ['live','legacy-live','independent','unknown','legacy-unknown', 'legacy-empty', 'legacy-malformed', 'invalid'].includes(kind);
    const ui = kind === 'independent' ? null : kind === 'recycled' ? process.pid : 49201;
    const checks = [], shutdowns = [], signals = [];
    let instance = 'previous', running = true, launches = 0, sweeps = 0;
    const server = http.createServer((req,res) => {
      res.end(JSON.stringify({version: VERSION, status:'ok', instance_id:instance}));
    });
    const port = await listen(server);
    const previous = {port,version:VERSION,token:'fixture',instance_id:instance,pid:49202,
      ...(!kind.startsWith('legacy') && ui ? {ui_pid:ui} : {})};
    writeRecord(file, previous);
    const {manager} = managerFor(file, {deps:{
      createInstanceId: () => 'next',
      isProcessAlive: pid => pid === previous.pid ? running : pid === ui,
      runFile: async (_cmd,args) => {
        checks.push(args.at(-3));
        assert.equal(args.at(-5),'--check-backend-owner');
        if (kind.endsWith('unknown')) throw Error('fixture verification unavailable');
        if (kind === 'legacy-empty') return {stdout: ''};
        if (kind === 'legacy-malformed') return {stdout: '{}'};
        if (kind === 'invalid') return {stdout: '{"ui_pid":0,"ui_alive":false}'};
        return {stdout:JSON.stringify({ui_pid:ui,ui_alive:ui ? protectedOwner : null})};
      },
      requestGracefulShutdown: async record => {shutdowns.push(record.instance_id);running = false;return true;},
      waitForBackendExit: async () => !running,
      killProcessTree: pid => signals.push(pid),
      killVariant1EngineProcesses: () => {sweeps++;},
      spawnProcess: (_cmd,_args,options) => {
        assert.equal(running,false,'wait for the old backend before launching the next');
        instance = options.env.VARIANT1_BACKEND_INSTANCE_ID;
        launches++;
        const child = Object.assign(new EventEmitter(),{pid:49203});
        writeRecord(file,{...previous, instance_id:instance, pid:child.pid, ui_pid:process.pid});
        return child;
      },
    }});
    try {
      assert.equal(await manager.getInfo(),null,'renderer startup cannot expose another desktop');
      await manager.startBackend();
      assert.ok(checks.length);
      assert.equal(launches, protectedOwner ? 0 : 1);
      assert.deepEqual(shutdowns,protectedOwner ? [] : ['previous']);
      if (protectedOwner) {
        assert.equal(await manager.getInfo(),null);
        assert.equal(await manager.stopBackend(),true);
        assert.deepEqual(shutdowns,[]);
        assert.deepEqual(signals,[]);
        assert.equal(sweeps,0,'an unrelated owner also protects its engines');
        assert.equal(JSON.parse(fs.readFileSync(file)).instance_id,'previous');
      } else {
        assert.equal((await manager.getInfo()).pid,49203);
        await manager.stopBackend();
        assert.deepEqual(shutdowns,['previous','next']);
      }
    } finally {await closeServer(server);}
  }

  const raceFile = path.join(tempDir,'late-owner.json');
  const race = managerFor(raceFile,{deps:{
    isProcessAlive: () => true,
    runFile: async () => ({stdout:JSON.stringify({ui_pid:49321,ui_alive:true})}),
    killVariant1EngineProcesses: () => writeRecord(raceFile,{port:1234,pid:49322,ui_pid:49321,
      token:'race',version:VERSION,instance_id:'published-during-start'}),
    spawnProcess: () => {throw Error('a second backend must not launch');},
  }});
  await race.manager.startBackend();
  assert.equal(race.manager.getStatus().status,'failed');
  await race.manager.stopBackend();
  assert.deepEqual(race.killed,[]);
  assert.equal(JSON.parse(fs.readFileSync(raceFile)).instance_id,'published-during-start');

  if (process.platform === 'win32') return;
  // The real detached leader exits cleanly. A still-running helper inherits
  // its session and opts out of TERM. A separate fixture uses a different nonce.
  for (const matches of [true,false]) {
    const instanceId = 'remaining-child-'+matches;
    const file = path.join(tempDir,instanceId+'.json');
    const marker = file+'.alive';
    const server = healthServer(instanceId);
    const port = await listen(server);
    const groupChecks = [];
    const childCode = `
      const fs = require('node:fs');
      process.on('SIGTERM',()=>{});
      process.stdout.write(String(process.pid));
      const limit = Date.now()+12000;
      setInterval(()=>{if(Date.now()>limit || !fs.existsSync(${JSON.stringify(marker)})) process.exit(0);},25);`;
    const leaderCode = `
      const helper = require('node:child_process').spawn(process.execPath,['-e',${JSON.stringify(childCode)}],
        {env:{...process.env,VARIANT1_BACKEND_INSTANCE_ID:${JSON.stringify(matches ? instanceId : 'foreign')}}});
      helper.stdout.once('data',pid=>process.stdout.write(pid));`;
    fs.writeFileSync(marker,'owned fixture');
    let leader, helperPid;
    const {manager} = managerFor(file,{timings:{portFilePollMs:5,portFileTimeoutMs:5000,
      forceKillTimeoutMs:800,shutdownGraceMs:2000,shutdownPollMs:15},deps:{
      createInstanceId:()=>instanceId,
      killProcessTree:undefined,
      spawnProcess:(_cmd,_args,options)=>{
        leader=spawn(process.execPath,['-e',leaderCode],options);
        leader.stdout.once('data',data=>{
          helperPid=Number(data);
          writeRecord(file,{port,pid:leader.pid,version:VERSION,instance_id:instanceId,ui_pid:process.pid,token:'fixture'});
        });
        return leader;
      },
      requestGracefulShutdown:async()=>leader.kill('SIGTERM'),
      runFile:async (cmd,args,options)=>{
        groupChecks.push(args.slice(-4));
        return exec(cmd,args,{...options,timeout:5000});
      },
    }});
    const exists = () => {
      try {process.kill(helperPid,0);return true;} catch {return false;}
    };
    try {
      await manager.startBackend();
      assert.ok(helperPid > 1 && exists());
      assert.equal(await manager.stopBackend(),true);
      assert.equal(exists(),!matches,'only a member with matching launch identity may be signalled');
      assert.deepEqual(groupChecks,Array(matches ? 2 : 1).fill(['--check-backend-group',
        String(leader.pid),instanceId,String(process.pid)]),'check ownership again before escalation');
    } finally {
      fs.rmSync(marker,{force:true});
      if (leader && leader.exitCode == null && leader.signalCode == null) leader.kill();
      await closeServer(server);
      for(let n=0;n<100 && exists();n++) await new Promise(resolve=>setTimeout(resolve,20));
      assert.equal(exists(),false,'the isolated fixture cleans up its own unowned control process');
    }
  }
};
