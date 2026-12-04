const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../extension/background.js'), 'utf8').split('// Connect immediately when service worker wakes.')[0];
function bridge(command = async () => ({})) {
  const event = () => ({addListener() {}});
  const chrome = {
    debugger:{sendCommand:command,detach:async()=>{},getTargets:async()=>[],onEvent:event(),onDetach:event()},
    tabs:{onCreated:event(),onUpdated:event(),onRemoved:event()},
    alarms:{onAlarm:event()},runtime:{onInstalled:event(),onStartup:event(),onMessage:event()},
  };
  const context=vm.createContext({chrome,setTimeout,clearTimeout,console});
  vm.runInContext(source,context);
  return code=>vm.runInContext(code,context);
}
test('revocation drains in-flight input and rejects queued/new input',async()=>{
  const run=bridge();
  run('var release; var first=enqueueTabInput(1,()=>new Promise(resolve=>{release=resolve}));');
  await Promise.resolve();
  const queued=run('enqueueTabInput(1,()=>{throw new Error("queued input executed")})');
  const rejected=assert.rejects(queued,/取消/);
  let stopped=false;
  const stop=run('changeControlLease(false)').then(()=>{stopped=true});
  await Promise.resolve();assert.equal(stopped,false);
  assert.equal(run('controlRevocationConfirmed'), false);
  run('release()');await rejected;await stop;
  assert.equal(run('controlRevocationConfirmed'), true);
  await assert.rejects(run('sendDebuggerCommand(1,"Input.insertText",{text:"late"})'),/撤销/);
  await run('changeControlLease(true)');
  assert.equal(run('controlRevocationConfirmed'), false);
  await run('sendDebuggerCommand(1,"Input.insertText",{text:"fresh"})');
});
test('debugger timeout does not falsely confirm browser stopped',async()=>{
  let release;
  const run=bridge(()=>new Promise(resolve=>{release=resolve}));
  await assert.rejects(run('sendDebuggerCommand(1,"Runtime.evaluate",{},5)'),/timed out|timeout/i);
  let stopped=false;
  const stop=run('changeControlLease(false)').then(()=>{stopped=true});
  await new Promise(resolve=>setTimeout(resolve,10));assert.equal(stopped,false);
  release({});await stop;assert.equal(stopped,true);
});
test('setup operations participate in the handover barrier',async()=>{
  const run=bridge();
  run('var releaseSetup; handlePrepareTabGroup=()=>new Promise(resolve=>{releaseSetup=resolve}); sendJSON=()=>{};');
  const setup=run('handleRelayMessage(JSON.stringify({type:"prepare_tab_group",id:"p"}))');
  let stopped=false;const stop=run('changeControlLease(false)').then(()=>{stopped=true});
  await Promise.resolve();assert.equal(stopped,false);
  run('releaseSetup({found:true})');await setup;await stop;
});

test('popup only confirms takeover after the browser control lease is released', async () => {
  const elements = new Map();
  const getElementById = id => {
    if (!elements.has(id)) {
      elements.set(id, {
        disabled: false,
        textContent: '',
        addEventListener(type, listener) { this[type] = listener; },
      });
    }
    return elements.get(id);
  };
  const active = { connected: true, takeoverActive: true, controlAllowed: true, attachedTabs: 1 };
  const draining = { ...active, controlAllowed: false };
  const released = {
    ...draining, takeoverActive: false, controlRevocationConfirmed: true, attachedTabs: 0,
  };
  const statuses = [active, draining, released];
  let releaseDelay;
  const context = vm.createContext({
    document: { getElementById },
    chrome: { runtime: { sendMessage: async ({ type }) => {
      if (type === 'getStatus') return statuses.shift();
      if (type === 'humanTakeover') return { ok: true };
      throw new Error(type);
    } } },
    setTimeout: callback => { releaseDelay = callback; },
    setInterval() {},
  });
  const popup = fs.readFileSync(path.join(__dirname, '../extension/popup.js'), 'utf8');
  vm.runInContext(popup, context);
  await new Promise(resolve => setImmediate(resolve));
  const takeover = getElementById('takeover');
  assert.equal(takeover.disabled, false);
  const done = takeover.click();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(takeover.disabled, true);
  releaseDelay();
  await new Promise(resolve => setImmediate(resolve));
  assert.match(getElementById('hint').textContent, /正在停止/);
  releaseDelay();
  await done;
  assert.match(getElementById('hint').textContent, /已交给你/);
  assert.equal(takeover.disabled, true);
});


test('retrying handover checks tabs left attached by the previous cleanup', async () => {
  const run = bridge();
  run('var detachWorks = false; var attached = true; attachedTabs.add(37);');
  run('chrome.debugger.detach = async () => { if (!detachWorks) throw new Error("busy"); attached = false; };');
  run('chrome.debugger.getTargets = async () => [{ tabId: 37, attached }];');
  await assert.rejects(run('changeControlLease(false)'), /尚未释放/);
  assert.equal(run('attachedTabs.size'), 0);
  await assert.rejects(run('changeControlLease(false)'), /尚未释放/);
  assert.equal(run('controlRevocationConfirmed'), false);
  run('detachWorks = true;');
  await run('changeControlLease(false)');
  assert.equal(run('controlRevocationConfirmed'), true);
  assert.equal(run('unconfirmedDetachTabs.size'), 0);
});
