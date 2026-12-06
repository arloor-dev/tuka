const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../extension/background.js'), 'utf8').split('// Connect immediately when service worker wakes.')[0];
function bridge(command = async () => ({})) {
  const event = () => ({
    addListener(listener) { this.listener = listener; },
    fire(...args) { return this.listener(...args); },
  });
  const chrome = {
    debugger:{sendCommand:command,detach:async()=>{},getTargets:async()=>[],onEvent:event(),onDetach:event()},
    tabs:{get:async()=>({}),onCreated:event(),onUpdated:event(),onRemoved:event()},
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
  run('release()');await rejected;await stop;
  await assert.rejects(run('sendDebuggerCommand(1,"Input.insertText",{text:"late"})'),/撤销/);
  await run('changeControlLease(true)');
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

test('retrying handover checks tabs left attached by the previous cleanup', async () => {
  const run = bridge();
  run('var detachWorks = false; var attached = true; attachedTabs.add(37);');
  run('chrome.debugger.detach = async () => { if (!detachWorks) throw new Error("busy"); attached = false; };');
  run('chrome.debugger.getTargets = async () => [{ tabId: 37, attached }];');
  await assert.rejects(run('changeControlLease(false)'), /尚未释放/);
  assert.equal(run('attachedTabs.size'), 0);
  await assert.rejects(run('changeControlLease(false)'), /尚未释放/);
  run('detachWorks = true;');
  await run('changeControlLease(false)');
  assert.equal(run('unconfirmedDetachTabs.size'), 0);
});

for (const returnTabs of [true, false]) {
  test(`Target.createTarget opens an unfocused window when there is no current window (returns tabs: ${returnTabs})`, async () => {
    const run = bridge();
    const chrome = run('chrome');
    const url = 'https://example.com/';
    const tab = { id: 37, windowId: 12, url };
    const calls = [];
    chrome.tabs.create = async options => {
      calls.push(['tabs.create', { ...options }]);
      throw new Error('No current window');
    };
    chrome.windows = {
      async create(options) {
        calls.push(['windows.create', { ...options }]);
        return returnTabs ? { id: 12, tabs: [tab] } : { id: 12 };
      },
    };
    chrome.tabs.query = async options => {
      calls.push(['tabs.query', { ...options }]);
      return [tab];
    };

    const result = await run(`handleBrowserLevelCommand('Target.createTarget', { url: ${JSON.stringify(url)} })`);
    assert.equal(result.targetId, 'tab-37');
    const expectedCalls = [
      ['tabs.create', { url, active: false }],
      ['windows.create', { url, focused: false }],
    ];
    if (!returnTabs) expectedCalls.push(['tabs.query', { windowId: 12 }]);
    assert.deepEqual(calls, expectedCalls);
  });
}

const overlaySource = fs.readFileSync(path.join(__dirname, '../extension/cursor-overlay.js'), 'utf8');

function overlayPage() {
  const listeners = new Map();
  const timers = new Map();
  let timerSeq = 0;
  let clock = 0;
  let onHandover;
  class Element {
    children = [];
    attributes = new Map();
    listeners = new Map();
    classes = new Set();
    classList = {
      add: name => this.classes.add(name),
      remove: name => this.classes.delete(name),
      toggle: (name, enabled) => enabled ? this.classes.add(name) : this.classes.delete(name),
    };
    style = {
      setProperty: (name, value) => { this.style[name] = value; },
      removeProperty: name => { delete this.style[name]; },
    };
    setAttribute(name, value) { this.attributes.set(name, value); }
    getAttribute(name) { return this.attributes.get(name) ?? null; }
    hasAttribute(name) { return this.attributes.has(name); }
    removeAttribute(name) { this.attributes.delete(name); }
    addEventListener(type, callback) { this.listeners.set(type, callback); }
    appendChild(child) { this.children.push(child); child.parent = this; }
    remove() {
      this.parent.children = this.parent.children.filter(child => child !== this);
      this.parent = null;
    }
    attachShadow({ mode }) {
      assert.equal(mode, 'closed');
      this.shadow = new Element();
      return this.shadow;
    }
    animate() { return { playState: 'running', cancel() {} }; }
  }
  const documentElement = new Element();
  const document = {
    documentElement,
    createElement: () => new Element(),
    querySelectorAll: () => [],
  };
  const window = {
    addEventListener(type, callback, options) {
      if (type !== 'pagehide') {
        assert.equal(options.capture, true);
        assert.equal(options.passive, false);
      }
      listeners.set(type, callback);
    },
    removeEventListener(type, callback, options) {
      assert.equal(listeners.get(type), callback);
      if (type !== 'pagehide') assert.equal(options.capture, true);
      listeners.delete(type);
    },
  };
  const context = vm.createContext({
    document,
    window,
    setTimeout(callback, delay) {
      timers.set(++timerSeq, { callback, at: clock + delay });
      return timerSeq;
    },
    clearTimeout: id => timers.delete(id),
    setInterval: () => 0,
    clearInterval() {},
    __tukaRequestHandover: payload => onHandover(payload),
  });
  assert.equal(vm.runInContext(overlaySource, context), true);
  const host = documentElement.children.find(el => el.hasAttribute('data-tuka-cursor-overlay'));
  const root = host.shadow.children[1];
  const capsule = root.children.find(el => el.className === 'tuka-handover');
  const button = capsule.children.find(el => el.className === 'tuka-handover-button');
  return {
    overlay: context.__tukaCursor, host, root, capsule, button, listeners,
    onHandover(callback) { onHandover = callback; },
    advance(ms) {
      clock += ms;
      for (const [id, {callback, at}] of timers) {
        if (at <= clock) {
          timers.delete(id);
          callback();
        }
      }
    },
    fire(type, { isTrusted = true, fromButton = false } = {}) {
      const result = { prevented: false, stopped: false, immediate: false };
      const event = {
        isTrusted,
        composedPath: () => fromButton ? [host, documentElement, document, window] : [document, window],
        preventDefault() { result.prevented = true; },
        stopPropagation() { result.stopped = true; },
        stopImmediatePropagation() { result.immediate = true; },
      };
      listeners.get(type)?.(event);
      if (!result.stopped && fromButton) button.listeners.get(type)?.(event);
      return result;
    },
  };
}

test('real browser control blocks trusted input and destroy removes all capture listeners', () => {
  const page = overlayPage();
  page.overlay.setInputShield(true);
  assert.equal(page.capsule.hidden, false);
  assert.match(page.host.style.cssText, /pointer-events: none/);
  assert.equal(page.host.inert, undefined);
  const types = [
    'pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu',
    'wheel', 'touchstart', 'touchmove', 'touchend', 'keydown', 'keypress', 'keyup', 'beforeinput', 'input',
  ];
  for (const type of types) {
    assert.deepEqual(page.fire(type), { prevented: true, stopped: true, immediate: true }, type);
    assert.equal(page.fire(type, { isTrusted: false }).prevented, false, type);
  }
  page.overlay.destroy(true);
  assert.equal(page.listeners.size, 0);
  assert.equal(page.host.parent, null);
  assert.equal(page.fire('click').prevented, false);
});

test('input bypass is reversible and expires automatically', () => {
  const page = overlayPage();
  page.overlay.setInputShield(true);
  page.overlay.setInputBypass(true);
  assert.equal(page.fire('wheel').prevented, false);
  page.overlay.setInputBypass(false);
  assert.equal(page.fire('wheel').prevented, true);
  page.overlay.setInputBypass(true);
  page.advance(1499);
  assert.equal(page.fire('keydown').prevented, false);
  page.advance(1);
  assert.equal(page.fire('keydown').prevented, true);
});

test('trusted handover click unblocks input before notifying the extension', () => {
  const page = overlayPage();
  page.overlay.setInputShield(true);
  let requests = 0;
  page.onHandover(payload => {
    requests++;
    assert.equal(payload, 'takeover');
    assert.equal(page.fire('click').prevented, false);
    assert.equal(page.button.textContent, '正在接管…');
    assert.equal(page.button.disabled, true);
  });
  page.fire('click', { isTrusted: false, fromButton: true });
  assert.equal(requests, 0);
  assert.equal(page.fire('pointerdown', { fromButton: true }).prevented, false);
  assert.equal(page.fire('click', { fromButton: true }).prevented, false);
  assert.equal(requests, 1);
});

test('preview is visual only and cursor preference is independent of handover and screenshots', () => {
  const page = overlayPage();
  assert.equal(page.overlay.runDemo(), true);
  assert.equal(page.capsule.hidden, true);
  assert.equal(page.fire('click').prevented, false);

  page.overlay.setInputShield(true);
  page.overlay.setCursorVisible(false);
  assert.equal(page.root.classes.has('is-cursor-hidden'), true);
  assert.equal(page.host.style.display, undefined);
  assert.equal(page.capsule.hidden, false);
  assert.equal(page.fire('click').prevented, true);

  page.overlay.setScreenshotHidden(true);
  assert.equal(page.host.style.display, 'none');
  assert.equal(page.fire('keyup').prevented, true);
  page.overlay.setScreenshotHidden(false);
  assert.equal(page.host.style.display, undefined);
  assert.equal(page.capsule.hidden, false);
});

test('background installs the binding in the isolated world even with cursor disabled', async () => {
  const commands = [];
  const run = bridge(async (_target, method, params) => {
    commands.push({ method, params });
    if (method === 'Page.getFrameTree') return { frameTree: { frame: { id: 'main' } } };
    if (method === 'Page.createIsolatedWorld') return { executionContextId: 44 };
    return {};
  });
  run('cachedOverlayScript = "true"; virtualCursorEnabled = false; attachedTabs.add(1); activeTakeoverTabId = 1; demoAttachedTabs.add(2);');
  await run('setTakeoverActiveLocked(true)');
  assert.deepEqual(commands.map(c => c.method), [
    'Page.getFrameTree', 'Page.createIsolatedWorld', 'Runtime.addBinding', 'Runtime.evaluate', 'Runtime.evaluate',
  ]);
  assert.equal(commands[1].params.worldName, 'tuka-virtual-cursor');
  assert.equal(commands[2].params.executionContextId, 44);
  assert.equal(commands[2].params.name, '__tukaRequestHandover');
  assert.match(commands[4].params.expression, /setCursorVisible\(false\).*setInputShield\(true\)/);
  await run('changeControlLease(false)');
  commands.length = 0;
  assert.equal(await run('callOverlay(2, "runDemo", [], { allowWhenDisabled: true })'), true);
  assert.ok(!commands.some(c => c.method === 'Runtime.addBinding'));
  assert.ok(commands.some(c => c.params.expression?.includes('setInputShield(false)')));
});

test('queued CDP input and screenshots restore the overlay on success and failure', async () => {
  const calls = [];
  const run = bridge(async (_target, method, { expression, type }) => {
    if (expression) {
      const [, action, value] = expression.match(/\["(setInputBypass|setScreenshotHidden)"\]\((true|false)\)/);
      calls.push(`${action}:${value}`);
    } else {
      calls.push(method);
      if (type === 'keyDown' || method === 'Page.captureScreenshot') throw new Error('dispatch failed');
    }
    return {};
  });
  run(`
    attachedTabs.add(1);
    activeTakeoverTabId = 1;
    sessionToTab.set("s", 1);
    takeoverActive = true;
    virtualCursorEnabled = false;
    Object.assign(getTabOverlayState(1), { injected: true, contextId: 44 });
  `);
  const results = await Promise.allSettled([
    run('handleSessionCommand("s", "Input.dispatchMouseEvent", { type: "mouseReleased" })'),
    run('handleSessionCommand("s", "Input.dispatchTouchEvent", { type: "touchStart" })'),
    run('handleSessionCommand("s", "Input.dispatchKeyEvent", { type: "keyDown" })'),
    run('handleSessionCommand("s", "Input.insertText", { text: "text" })'),
    run('handleSessionCommand("s", "Page.captureScreenshot", {})'),
  ]);
  assert.deepEqual(results.map(x => x.status), ['fulfilled', 'fulfilled', 'rejected', 'fulfilled', 'rejected']);
  assert.deepEqual(calls, [
    ...['Input.dispatchMouseEvent', 'Input.dispatchTouchEvent', 'Input.dispatchKeyEvent', 'Input.insertText']
      .flatMap(method => ['setInputBypass:true', method, 'setInputBypass:false']),
    'setScreenshotHidden:true', 'Page.captureScreenshot', 'setScreenshotHidden:false',
  ]);
});

test('binding event stops the CDP generation and reports handover only after detach', async () => {
  const run = bridge();
  run(`
    var detach;
    var sent = [];
    sendJSON = message => sent.push(message);
    chrome.debugger.detach = () => new Promise(resolve => { detach = resolve; });
    attachedTabs.add(1);
    activeTakeoverTabId = 1;
    tabToSessions.set(1, new Set(["s"]));
    takeoverActive = true;
    Object.assign(getTabOverlayState(1), { injected: true, contextId: 44, handoverContextId: 44 });
  `);
  await run('changeControlLease(true, "current-lease")');
  const binding = (executionContextId, name = '__tukaRequestHandover') =>
    run(`chrome.debugger.onEvent.fire({ tabId: 1 }, "Runtime.bindingCalled", ${JSON.stringify({
      name, executionContextId, payload: 'takeover',
    })})`);
  binding(44, 'playwright_binding');
  assert.equal(run('sent[0].params.name'), 'playwright_binding');
  run('sent.length = 0');
  binding(45);
  assert.equal(run('controlAllowed'), true);
  binding(44);
  assert.equal(run('controlAllowed'), false);
  await assert.rejects(run('sendDebuggerCommand(1, "Input.insertText")'), /撤销/);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(run('sent.length'), 0);
  run('detach()');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(run('sent.length'), 1);
  assert.equal(run('sent[0].type'), 'human_takeover');
  assert.equal(run('sent[0].id'), 'current-lease');
  assert.equal(run('attachedTabs.size'), 0);
  await run('changeControlLease(true, "next-lease")');
  assert.equal(run('controlAllowed'), true);
});

test('input shield and overlay stay scoped to the single active agent tab', async () => {
  const attached = [];
  const commands = [];
  let contextSeq = 100;
  const run = bridge(async (target, method, params) => {
    commands.push({ tabId: target.tabId, method, params });
    if (method === 'Page.getFrameTree') return { frameTree: { frame: { id: `frame-${target.tabId}` } } };
    if (method === 'Page.createIsolatedWorld') return { executionContextId: ++contextSeq };
    return {};
  });
  const chrome = run('chrome');
  chrome.debugger.attach = async (target) => { attached.push(target.tabId); };
  chrome.tabs.get = async (tabId) => ({ id: tabId, url: `https://tab${tabId}.example/`, title: `Tab ${tabId}` });
  run('cachedOverlayScript = "true"; sendJSON = () => {};');

  // Attach three tabs like agent-browser connect does; none should attach debugger or inject overlay yet.
  const s1 = (await run('handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-1" })')).sessionId;
  const s2 = (await run('handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-2" })')).sessionId;
  const s3 = (await run('handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-3" })')).sessionId;
  assert.deepEqual(attached, []);
  assert.equal(run('activeTakeoverTabId'), null);

  await run('setTakeoverActiveLocked(true)');
  assert.equal(commands.length, 0);

  // Startup probe commands on an unrelated user tab (tab 1) must not attach debugger or shield it.
  const probeRes = await run(`handleSessionCommand(${JSON.stringify(s1)}, "Runtime.evaluate", { expression: "1", returnByValue: true })`);
  assert.equal(probeRes.result.value, 1);
  await run(`handleSessionCommand(${JSON.stringify(s1)}, "Page.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s1)}, "Runtime.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s1)}, "Network.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s1)}, "Runtime.runIfWaitingForDebugger", {})`);
  assert.deepEqual(attached, []);
  assert.equal(run('activeTakeoverTabId'), null);
  assert.equal(run('isPageHandoverActive(1)'), false);
  assert.equal(commands.length, 0);

  // Real page operation on tab 3 activates overlay + input shield ONLY on tab 3.
  await run(`handleSessionCommand(${JSON.stringify(s3)}, "Page.getFrameTree", {})`);
  await run('tabOverlayInjectPending.get(3)');
  assert.deepEqual(attached, [3]);
  assert.equal(run('activeTakeoverTabId'), 3);
  assert.equal(run('isPageHandoverActive(1)'), false);
  assert.equal(run('isPageHandoverActive(2)'), false);
  assert.equal(run('isPageHandoverActive(3)'), true);
  assert.ok(commands.some(c => c.tabId === 3 && c.params?.expression?.includes('setInputShield(true)')));
  assert.ok(!commands.some(c => c.tabId !== 3 && c.method === 'Page.createIsolatedWorld'));

  // Navigation completion on unrelated tab 1 must never inject overlay.
  const beforeTab1Update = commands.length;
  run('chrome.tabs.onUpdated.fire(1, { status: "complete" }, { id: 1, url: "https://tab1.example/" })');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(commands.length, beforeTab1Update);

  // Switching agent work to tab 2 immediately destroys tab 3's overlay/shield and moves it to tab 2.
  commands.length = 0;
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "Page.bringToFront", {})`);
  await run('tabOverlayInjectPending.get(2)');
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(attached, [3, 2]);
  assert.equal(run('activeTakeoverTabId'), 2);
  assert.equal(run('isPageHandoverActive(3)'), false);
  assert.equal(run('isPageHandoverActive(2)'), true);
  assert.ok(commands.some(c => c.tabId === 3 && c.params?.expression?.includes('destroy(true)')));
  assert.ok(commands.some(c => c.tabId === 2 && c.params?.expression?.includes('setInputShield(true)')));

  // Ending takeover removes the shield from the active tab and leaves other tabs untouched.
  commands.length = 0;
  await run('setTakeoverActiveLocked(false)');
  assert.ok(commands.some(c => c.tabId === 2 && c.params?.expression?.includes('destroy(false)')));
  assert.equal(run('isPageHandoverActive(2)'), false);
});

test('pre-takeover operation remembers the active tab for subsequent takeover_state=true', async () => {
  const commands = [];
  const run = bridge(async (target, method, params) => {
    commands.push({ tabId: target.tabId, method, params });
    if (method === 'Page.getFrameTree') return { frameTree: { frame: { id: `frame-${target.tabId}` } } };
    if (method === 'Page.createIsolatedWorld') return { executionContextId: 77 };
    return {};
  });
  const chrome = run('chrome');
  chrome.debugger.attach = async () => {};
  chrome.tabs.get = async (tabId) => ({ id: tabId, url: `https://tab${tabId}.example/` });
  run('cachedOverlayScript = "true"; sendJSON = () => {};');

  const s1 = (await run('handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-1" })')).sessionId;
  const s4 = (await run('handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-4" })')).sessionId;
  await run(`handleSessionCommand(${JSON.stringify(s1)}, "Runtime.evaluate", { expression: "1", returnByValue: true })`);
  await run(`handleSessionCommand(${JSON.stringify(s1)}, "Page.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s4)}, "Page.getFrameTree", {})`);
  assert.equal(run('activeTakeoverTabId'), 4);

  commands.length = 0;
  await run('setTakeoverActiveLocked(true)');
  assert.ok(commands.some(c => c.tabId === 4 && c.params?.expression?.includes('setInputShield(true)')));
  assert.ok(!commands.some(c => c.tabId === 1));
});

test('Target.getTargets snapshot avoids tabs.get RPCs during burst Target.attachToTarget and replays deferred enables on demand', async () => {
  const attached = [];
  const sentCommands = [];
  let tabsGetCalls = 0;
  const run = bridge(async (target, method, params) => {
    sentCommands.push({ tabId: target.tabId, method, params });
    if (method === 'WebMCP.enable') throw new Error('unsupported domain');
    return {};
  });
  const chrome = run('chrome');
  const allTabs = Array.from({ length: 50 }, (_, i) => ({
    id: i + 1,
    url: `https://page${i + 1}.example/`,
    title: `Page ${i + 1}`,
  }));
  chrome.tabs.query = async () => allTabs;
  chrome.tabs.get = async (tabId) => {
    tabsGetCalls++;
    return { id: tabId, url: `https://page${tabId}.example/`, title: `Page ${tabId}` };
  };
  chrome.debugger.attach = async (target) => { attached.push(target.tabId); };
  run('sendJSON = () => {};');

  const { targetInfos } = await run('handleBrowserLevelCommand("Target.getTargets", {})');
  assert.equal(targetInfos.length, 50);

  // Attach all 50 tabs in burst: should reuse snapshot with 0 chrome.tabs.get calls and 0 debugger attaches.
  const sessions = [];
  for (let i = 1; i <= 50; i++) {
    const res = await run(`handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-${i}" })`);
    sessions.push(res.sessionId);
  }
  assert.equal(tabsGetCalls, 0);
  assert.deepEqual(attached, []);

  // Buffer enables + cancel one via disable on tab 2 without attaching debugger.
  const s2 = sessions[1];
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "Page.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "Runtime.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "WebMCP.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "CSS.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "CSS.disable", {})`);
  assert.deepEqual(attached, []);
  assert.equal(sentCommands.length, 0);

  // First real operation attaches tab 2 and replays remaining deferred enables before executing the command.
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "Page.bringToFront", {})`);
  assert.deepEqual(attached, [2]);
  const methods = sentCommands.map(c => c.method);
  assert.deepEqual(methods.slice(0, 3), ['Page.enable', 'Runtime.enable', 'WebMCP.enable']);
  assert.equal(methods[3], 'Page.bringToFront');
  assert.ok(!methods.includes('CSS.enable'));

  // Revoking control rejects even liveness probes on unattached sessions.
  const s5 = sessions[4];
  run('controlAllowed = false;');
  await assert.rejects(
    run(`handleSessionCommand(${JSON.stringify(s5)}, "Runtime.evaluate", { expression: "1", returnByValue: true })`),
    /撤销/
  );
});
