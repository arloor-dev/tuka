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
    tabs:{get:async()=>({}),update:async()=>({}),onCreated:event(),onUpdated:event(),onRemoved:event()},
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
      if (type !== 'pagehide' && type !== 'resize') {
        assert.equal(options.capture, true);
        assert.equal(options.passive, false);
      }
      listeners.set(type, callback);
    },
    removeEventListener(type, callback, options) {
      assert.equal(listeners.get(type), callback);
      if (type !== 'pagehide' && type !== 'resize') assert.equal(options.capture, true);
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
    overlay: context.__tukaCursor, host, root, capsule, button, listeners, window,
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

test('handover overlay is excluded from accessibility snapshots and avoids stealing focus', () => {
  const page = overlayPage();
  assert.equal(page.host.getAttribute('aria-hidden'), 'true');
  assert.equal(page.root.getAttribute('aria-hidden'), 'true');
  assert.equal(page.capsule.getAttribute('aria-hidden'), 'true');
  assert.equal(page.button.getAttribute('aria-hidden'), 'true');
  assert.equal(page.button.tabIndex, -1);
  assert.equal(page.fire('mousedown', { isTrusted: true, fromButton: true }).prevented, true);
  assert.equal(page.fire('mousedown', { isTrusted: false, fromButton: true }).prevented, false);
});

test('agent CDP input bypass disables handover hit-testing and ignores clicks on handover button', () => {
  const page = overlayPage();
  page.overlay.setInputShield(true);
  let requests = 0;
  page.onHandover(() => { requests++; });

  page.overlay.setInputBypass(true);
  assert.equal(page.root.classes.has('is-input-bypass'), true);
  assert.equal(page.button.style['pointer-events'], 'none');
  page.fire('click', { isTrusted: true, fromButton: true });
  assert.equal(requests, 0);
  assert.equal(page.button.disabled, undefined);

  // Restored on explicit release and on TTL expiry.
  page.overlay.setInputBypass(false);
  assert.equal(page.root.classes.has('is-input-bypass'), false);
  assert.equal(page.button.style['pointer-events'], undefined);

  page.overlay.setInputBypass(true);
  page.advance(1500);
  assert.equal(page.root.classes.has('is-input-bypass'), false);
  assert.equal(page.button.style['pointer-events'], undefined);

  // A subsequent real human click still triggers takeover normally.
  page.fire('click', { isTrusted: true, fromButton: true });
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
  await run(`handleSessionCommand(${JSON.stringify(s2)}, "Page.getFrameTree", {})`);
  assert.deepEqual(attached, [2]);
  const methods = sentCommands.map(c => c.method);
  assert.deepEqual(methods.slice(0, 3), ['Page.enable', 'Runtime.enable', 'WebMCP.enable']);
  assert.equal(methods[3], 'Page.getFrameTree');
  assert.ok(!methods.includes('CSS.enable'));

  // Page.bringToFront switches the tab inside its window without forwarding native CDP Page.bringToFront (which steals OS window focus).
  const s3 = sessions[2];
  const tabUpdates = [];
  let windowsUpdated = false;
  chrome.tabs.update = async (tabId, props) => {
    tabUpdates.push({ tabId, props: { ...props } });
    return { id: tabId, ...props };
  };
  chrome.windows = {
    async update() {
      windowsUpdated = true;
      return {};
    },
  };
  sentCommands.length = 0;
  await run(`handleSessionCommand(${JSON.stringify(s3)}, "Page.enable", {})`);
  await run(`handleSessionCommand(${JSON.stringify(s3)}, "Page.bringToFront", {})`);
  assert.deepEqual(attached, [2, 3]);
  assert.deepEqual(sentCommands.map(c => c.method), ['Page.enable']);
  assert.deepEqual(tabUpdates, [{ tabId: 3, props: { active: true } }]);
  assert.equal(windowsUpdated, false);
  assert.equal(run('activeTakeoverTabId'), 3);

  // Revoking control rejects even liveness probes on unattached sessions.
  const s5 = sessions[4];
  run('controlAllowed = false;');
  await assert.rejects(
    run(`handleSessionCommand(${JSON.stringify(s5)}, "Runtime.evaluate", { expression: "1", returnByValue: true })`),
    /撤销/
  );
});

test('setActionNote reveals cursor on initial read-only step and stays hidden when empty', () => {
  const page = overlayPage();
  const cursor = page.root.children.find(el => el.className === 'tuka-cursor');
  const pill = cursor.children.find(el => el.className === 'tuka-pill');
  const label = pill.children.find(el => el.className === 'tuka-label');

  // Empty action note on initial injection must not reveal the cursor prematurely.
  page.overlay.setActionNote('');
  assert.equal(cursor.classes.has('is-visible'), false);
  assert.equal(label.textContent, 'Tuka');

  // Non-empty action note before any pointer/typing event initializes position and reveals cursor.
  page.overlay.setActionNote('读取页面结构');
  assert.equal(cursor.classes.has('is-visible'), true);
  assert.equal(label.textContent, '读取页面结构');
});

test('narrow viewport re-measures natural width, clamps on resize, and avoids top clipping in typing mode', () => {
  const page = overlayPage();
  const cursor = page.root.children.find(el => el.className === 'tuka-cursor');
  const pill = cursor.children.find(el => el.className === 'tuka-pill');

  // Simulate layout engine clamping offsetWidth by inline pill.style.maxWidth.
  let naturalWidth = 100;
  Object.defineProperty(pill, 'offsetWidth', {
    configurable: true,
    get() {
      const cap = parseInt(pill.style.maxWidth, 10);
      return Number.isFinite(cap) ? Math.min(naturalWidth, cap) : naturalWidth;
    },
  });

  // At x=250 in a 400px viewport: availRight=122, availLeft=226.
  // A short note (100px) fits on the right with cap 122px.
  page.window.innerWidth = 400;
  page.window.innerHeight = 600;
  page.overlay.move(250, 200);
  assert.equal(cursor.classes.has('flip-x'), false);
  assert.equal(pill.style.maxWidth, '122px');

  // Switching to a long note (260px) clears the stale 122px cap before measuring,
  // sees 260 > 122 and 226 > 122, flips left, and gives it 226px instead of keeping 122px.
  naturalWidth = 260;
  page.overlay.setActionNote('这是一段很长的动作简述，需要切换到左侧更宽区域');
  assert.equal(cursor.classes.has('flip-x'), true);
  assert.equal(pill.style.maxWidth, '226px');

  // Shrinking the viewport re-clamps a stationary cursor and updates pill cap.
  page.window.innerWidth = 1280;
  page.window.innerHeight = 800;
  page.overlay.move(900, 500);
  page.window.innerWidth = 400;
  page.window.innerHeight = 300;
  page.listeners.get('resize')();
  assert.equal(cursor.style.transform, 'translate3d(400px, 300px, 0)');
  assert.equal(cursor.classes.has('flip-x'), true);

  // Typing near top edge (y=8) flips pill below the keyboard icon instead of clipping at y=-4.
  page.overlay.move(120, 8);
  page.overlay.typing('');
  assert.equal(cursor.classes.has('is-typing'), true);
  assert.equal(cursor.classes.has('flip-top'), true);
  assert.equal(cursor.classes.has('flip-y'), false);
});

test('cursor overlay keeps semantic actionNote across low-level input and toggles typing icon', () => {
  const page = overlayPage();
  const cursor = page.root.children.find(el => el.className === 'tuka-cursor');
  const pill = cursor.children.find(el => el.className === 'tuka-pill');
  const label = pill.children.find(el => el.className === 'tuka-label');

  // Default state shows Tuka; low-level press falls back to Tuka · 点击 when no actionNote is set.
  assert.equal(label.textContent, 'Tuka');
  page.overlay.press(200, 160, { button: 'left', clickCount: 1 });
  assert.equal(label.textContent, 'Tuka · 点击');

  // Semantic actionNote overrides transient labels and survives low-level mouse/typing + timer expiry.
  page.overlay.setActionNote('  切换到\n高写版 (ref=e61) 和单可用区  ');
  assert.equal(label.textContent, '切换到 高写版 (ref=e61) 和单可用区');

  page.overlay.press(320, 240, { button: 'left', clickCount: 1 });
  assert.equal(label.textContent, '切换到 高写版 (ref=e61) 和单可用区');
  assert.equal(cursor.classes.has('is-typing'), false);

  page.overlay.typing('');
  assert.equal(cursor.classes.has('is-typing'), true);
  assert.equal(label.textContent, '切换到 高写版 (ref=e61) 和单可用区');

  // Advancing past LABEL_RESET_MS / TYPING_MODE_MS exits typing icon mode but keeps actionNote intact.
  page.advance(1500);
  assert.equal(cursor.classes.has('is-typing'), false);
  assert.equal(label.textContent, '切换到 高写版 (ref=e61) 和单可用区');

  // Typing icon returns on typing() and immediately switches back to pointer on move().
  page.overlay.typing('Enter');
  assert.equal(cursor.classes.has('is-typing'), true);
  page.overlay.move(400, 300);
  assert.equal(cursor.classes.has('is-typing'), false);

  // Flip-x respects wider pill width near the right viewport edge.
  pill.offsetWidth = 260;
  page.overlay.move(1050, 200);
  assert.equal(cursor.classes.has('flip-x'), true);
  page.overlay.move(400, 200);
  assert.equal(cursor.classes.has('flip-x'), false);

  // Clearing actionNote reverts back to the default label.
  page.overlay.setActionNote('');
  assert.equal(label.textContent, 'Tuka');
});

test('background relays action_note, replays on reinjection, and clears on takeover end or revocation', async () => {
  const commands = [];
  let contextSeq = 200;
  const run = bridge(async (target, method, params) => {
    commands.push({ tabId: target.tabId, method, params });
    if (method === 'Page.getFrameTree') return { frameTree: { frame: { id: `frame-${target.tabId}` } } };
    if (method === 'Page.createIsolatedWorld') return { executionContextId: ++contextSeq };
    return {};
  });
  const chrome = run('chrome');
  chrome.debugger.attach = async () => {};
  chrome.tabs.get = async (tabId) => ({ id: tabId, url: `https://tab${tabId}.example/` });
  run('cachedOverlayScript = "true";');
  run('sendJSON = message => __sent.push(message);');
  run('var __sent = [];');

  const s1 = (await run('handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-1" })')).sessionId;
  await run('setTakeoverActiveLocked(true)');

  // action_note arriving before a tab is active is cached and replayed when the tab injects overlay.
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '切换到高写版和单可用区' }))})`);
  await run(`handleSessionCommand(${JSON.stringify(s1)}, "Page.getFrameTree", {})`);
  await run('tabOverlayInjectPending.get(1)');
  assert.ok(commands.some(c => c.tabId === 1 && c.params?.expression?.includes('setActionNote("切换到高写版和单可用区")')));

  // Subsequent action_note immediately updates the active tab overlay.
  commands.length = 0;
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '输入集群存储容量' }))})`);
  assert.ok(commands.some(c => c.tabId === 1 && c.params?.expression?.includes('["setActionNote"]("输入集群存储容量")')));

  // Ending takeover clears activeActionNote.
  await run('setTakeoverActiveLocked(false)');
  assert.equal(run('activeActionNote'), '');

  // Revoking control clears activeActionNote and silently drops late action_note messages without error frames.
  await run('setTakeoverActiveLocked(true)');
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '操作中' }))})`);
  assert.equal(run('activeActionNote'), '操作中');
  await run('changeControlLease(false)');
  assert.equal(run('activeActionNote'), '');

  const sentBefore = run('__sent.length');
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '撤权后的迟到文案' }))})`);
  assert.equal(run('activeActionNote'), '');
  assert.equal(run('__sent.length'), sentBefore);

  // Reconnect + grant sequence: control_lease=true, takeover_state=true, then action_note
  // restores active takeover and displays the replayed note once the agent tab attaches.
  commands.length = 0;
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'control_lease', id: 'grant-2', allow: true }))})`);
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'takeover_state', active: true }))})`);
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '重连恢复后的动作' }))})`);
  assert.equal(run('takeoverActive'), true);
  assert.equal(run('activeActionNote'), '重连恢复后的动作');
  const sReconnected = (await run('handleBrowserLevelCommand("Target.attachToTarget", { targetId: "tab-1" })')).sessionId;
  await run(`handleSessionCommand(${JSON.stringify(sReconnected)}, "Page.getFrameTree", {})`);
  await run('tabOverlayInjectPending.get(1)');
  assert.ok(commands.some(c => c.tabId === 1 && c.params?.expression?.includes('setActionNote("重连恢复后的动作")')));

  // Ordering with queued teardown: action_note queued behind takeover_state:false is not wiped by teardown.
  run('var __hold;');
  run('enqueueLifecycle(() => new Promise(resolve => { __hold = resolve; }))');
  await Promise.resolve();
  const pStop = run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'takeover_state', active: false }))})`);
  const pStart = run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'takeover_state', active: true }))})`);
  const pNote = run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '新任务第一步' }))})`);
  await Promise.resolve();
  run('__hold()');
  await Promise.all([pStop, pStart, pNote]);
  assert.equal(run('takeoverActive'), true);
  assert.equal(run('activeActionNote'), '新任务第一步');

  // A queued action_note from a lease that gets revoked before the queue drains must not repopulate activeActionNote.
  run('var __holdRevoke;');
  run('enqueueLifecycle(() => new Promise(resolve => { __holdRevoke = resolve; }))');
  await Promise.resolve();
  const pStaleNote = run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '旧租约排队文案' }))})`);
  await Promise.resolve();
  const pRevoke = run('changeControlLease(false)');
  await Promise.resolve();
  run('__holdRevoke()');
  await Promise.all([pStaleNote, pRevoke]);
  assert.equal(run('activeActionNote'), '');

  // Preview on an already-attached non-active tab must not inherit the live note from the active tab,
  // and promoting that previewed tab to the active takeover tab must force-refresh it with the live note.
  commands.length = 0;
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'control_lease', id: 'grant-preview', allow: true }))})`);
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'takeover_state', active: true }))})`);
  await run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '活跃页任务文案' }))})`);
  run('attachedTabs.add(1); attachedTabs.add(9); activeTakeoverTabId = 1;');
  await run('ensureOverlayInjected(9, true, true)');
  assert.ok(commands.some(c => c.tabId === 9 && c.params?.expression?.includes('setActionNote("")')));
  assert.ok(!commands.some(c => c.tabId === 9 && c.params?.expression?.includes('活跃页任务文案')));
  commands.length = 0;
  run('setActiveTakeoverTab(9)');
  await run('tabOverlayInjectPending.get(9)');
  assert.ok(commands.some(c => c.tabId === 9 && c.params?.expression?.includes('setActionNote("活跃页任务文案")')));

  // Browser-level CDP commands wait for queued takeover_state/action_note lifecycle replay before running.
  run('var __holdReplay; var __order = [];');
  run('enqueueLifecycle(() => new Promise(resolve => { __holdReplay = () => { __order.push("replay_done"); resolve(); }; }))');
  await Promise.resolve();
  run('handleBrowserLevelCommand = async (method) => { __order.push(method); return {}; };');
  const pReplayNote = run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ type: 'action_note', text: '重放完成后执行' }))})`);
  const pBrowserCmd = run(`handleRelayMessage(${JSON.stringify(JSON.stringify({ id: 99, method: 'Target.createTarget', params: { url: 'about:blank' } }))})`);
  await Promise.resolve();
  assert.deepEqual([...run('__order')], []);
  run('__holdReplay()');
  await Promise.all([pReplayNote, pBrowserCmd]);
  assert.deepEqual([...run('__order')], ['replay_done', 'Target.createTarget']);
});

test('recovery grants require the same worker and lease, and stop after human takeover', async () => {
  const run = bridge();
  run('var socket = { close() {} }; ws = socket; scheduleReconnect = () => {}; sendJSON = () => true;');
  await run('changeControlLease(true, "lease-1")');
  run('dropStaleSocket(socket, "disconnected"); ws = { close() {} };');

  await assert.rejects(
    run('changeControlLease(true, "wrong", { recovery: true, previousLeaseId: "other-lease" })'),
    /租约/
  );
  await run('changeControlLease(true, "lease-2", { recovery: true, previousLeaseId: "lease-1" })');
  assert.equal(run('activeControlLease'), 'lease-2');

  const freshWorker = bridge();
  await assert.rejects(
    freshWorker('changeControlLease(true, "restarted", { recovery: true, previousLeaseId: "lease-2" })'),
    /租约/
  );
  assert.equal(freshWorker('activeControlLease'), '');

  run('attachedTabs.add(7); takeoverActive = true; activeTakeoverTabId = 7; getTabOverlayState(7).handoverContextId = 88;');
  run('chrome.debugger.onEvent.fire({ tabId: 7 }, "Runtime.bindingCalled", { name: "__tukaRequestHandover", executionContextId: 88, payload: "takeover" })');
  await run('controlRevocation');
  await assert.rejects(
    run('changeControlLease(true, "after-takeover", { recovery: true, previousLeaseId: "lease-2" })'),
    /接管/
  );
  assert.equal(run('controlAllowed'), false);
  await run('changeControlLease(true, "fresh-grant")');
  assert.equal(run('activeControlLease'), 'fresh-grant');
});

test('preview cannot overwrite the active takeover overlay', async () => {
  const commands = [];
  const run = bridge((...args) => { commands.push(args); return {}; });
  run('attachedTabs.add(11); takeoverActive = true; activeTakeoverTabId = 11;');
  run('Object.assign(getTabOverlayState(11), { injected: true, contextId: 88, isPreview: false });');
  assert.equal(await run('ensureOverlayInjected(11, false, true, true)'), null);
  assert.equal(await run('callOverlay(11, "runDemo", [], { allowWhenDisabled: true })'), false);
  assert.equal(commands.length, 0);
  assert.equal(run('getTabOverlayState(11).contextId'), 88);
});

test('client_disconnected cancels queued CDP commands behind lifecycleChain without breaking next client', async () => {
  const sent = [];
  let createdTabs = 0;
  const run = bridge();
  const chrome = run('chrome');
  chrome.tabs.create = async () => {
    createdTabs++;
    return { id: 99, url: 'about:blank' };
  };
  chrome.tabs.query = async () => [{ id: 1, url: 'https://example.com', title: 'Example', active: true }];
  run('var sock = { close() {} }; ws = sock; controlAllowed = true; scheduleReconnect = () => {};');
  run('sendJSON = msg => { __sent.push(msg); return true; };');
  run('var __sent = [];');

  // Block lifecycleChain, queue a retired client's Target.createTarget behind it,
  // then deliver client_disconnected on the same socket and queue a new client's Target.getTargets.
  run('var __releaseLifecycle; enqueueLifecycle(() => new Promise(resolve => { __releaseLifecycle = resolve; }));');
  const pOldCmd = run('handleRelayMessage(JSON.stringify({ id: 101, method: "Target.createTarget", params: { url: "about:blank" } }))');
  await new Promise(resolve => setImmediate(resolve));

  const pReset = run('handleRelayMessage(JSON.stringify({ type: "client_disconnected" }))');
  const pNewCmd = run('handleRelayMessage(JSON.stringify({ id: 102, method: "Target.getTargets", params: {} }))');

  run('__releaseLifecycle()');
  await Promise.all([pOldCmd, pReset, pNewCmd]);

  sent.push(...run('__sent'));
  assert.equal(createdTabs, 0, 'retired client Target.createTarget must not execute after client_disconnected');
  const respOld = sent.find(m => m.id === 101);
  assert.equal(respOld, undefined, 'retired client command must drop reply silently instead of colliding on shared socket');
  const respNew = sent.find(m => m.id === 102);
  assert.ok(respNew && respNew.result && Array.isArray(respNew.result.targetInfos), 'next client command after client_disconnected must succeed');
});
