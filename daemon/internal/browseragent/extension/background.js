// Tuka Browser Bridge (MV3 Service Worker)
// Connects to Tuka's loopback CDP WebSocket Relay and translates CDP commands
// to chrome.tabs + chrome.debugger APIs so Tuka can control the live browser
// without triggering Chromium/Edge M144+ "Allow remote debugging?" dialogs.
// Also renders an isolated virtual mouse cursor & visual control overlay on
// attached tabs so users can watch every agent action in real time.

const EXTENSION_VERSION = chrome.runtime.getManifest().version;
const DEFAULT_RELAY_URL = "ws://127.0.0.1:19222/extension";
const KEEPALIVE_ALARM = "tuka-relay-keepalive";
const DEFAULT_TAB_GROUP_TITLE = "Tuka";
const DEFAULT_TAB_GROUP_COLOR = "purple";
const MAX_TAB_GROUP_TITLE_CHARS = 18;
const MAX_ACTION_NOTE_CHARS = 64;
const TAB_GROUP_PALETTE = [
  "blue",
  "purple",
  "cyan",
  "green",
  "orange",
  "pink",
  "yellow",
  "red",
];
const VALID_TAB_GROUP_COLORS = new Set(["grey", ...TAB_GROUP_PALETTE]);
const HEARTBEAT_INTERVAL_MS = 15000;
const HEARTBEAT_TIMEOUT_MS = 10000;
const CONNECT_TIMEOUT_MS = 8000;
const DEBUGGER_ATTACH_TIMEOUT_MS = 10000;
const DEBUGGER_DETACH_TIMEOUT_MS = 3000;
const DEBUGGER_COMMAND_TIMEOUT_MS = 35000;
const OVERLAY_COMMAND_TIMEOUT_MS = 2500;
const TARGET_SNAPSHOT_TTL_MS = 2000;
const RECONNECT_MIN_MS = 500;
const RECONNECT_MAX_MS = 5000;
const VIRTUAL_CURSOR_STORAGE_KEY = "virtualCursorEnabled";
const DEMO_DURATION_MS = 2600;
const OVERLAY_WORLD = "tuka-virtual-cursor";
const HANDOVER_BINDING = "__tukaRequestHandover";

const SAFE_KEY_LABELS = Object.freeze({
  Enter: "↵ Enter",
  Tab: "⇥ Tab",
  Escape: "Esc",
  Backspace: "⌫",
  Delete: "Del",
  ArrowUp: "↑",
  ArrowDown: "↓",
  ArrowLeft: "←",
  ArrowRight: "→",
  PageUp: "PgUp",
  PageDown: "PgDn",
  Home: "Home",
  End: "End",
});

// The main socket handles discovery and legacy daemons. Each run has a
// separate CDP namespace, debugger lifecycle, overlay and control lease.
const bridges = new Map();
const tabOwners = new Map();
// Keep a handover fence until the page closes. Only a later run of the same
// group may resume it, even after the owner and its CDP client disappear.
const handedOverTabs = new Map();
let runSequence = 0;
const previews = new Map();
let virtualCursorEnabled = true;
let cachedOverlayScript = null;

function createBridge(runID, initialGroup, relayURL) {
const started = ++runSequence;
let disposed = false;
let disconnectedSince = 0;
let pendingPin = Boolean(runID);
let reservedTab = null;
let needsBootstrap = false;
let bootstrapTab = null;
const listeners = [];
function listen(event, handler) {
  event.addListener(handler);
  listeners.push([event, handler]);
}

function available(tabId) {
  const owner = tabOwners.get(tabId);
  if (owner !== undefined) return owner === runID;
  const fence = handedOverTabs.get(tabId);
  return !fence || (runID && started > fence.sequence && initialGroup?.title === fence.group);
}

function claim(tabId) {
  if (disposed || !controlAllowed) throw new Error("浏览器控制权限已撤销");
  if (!available(tabId)) throw new Error("标签页正在由其他浏览器任务使用");
  if (runID) tabOwners.set(tabId, runID);
}

function releaseTabs() {
  for (const [id, owner] of tabOwners) {
    if (owner === runID) tabOwners.delete(id);
  }
}

let ws = null;
let wsConnectingSince = 0;
let connected = false;
let lastError = "";
let lastInboundAt = 0;
let reconnectTimer = null;
let connectTimer = null;
let heartbeatTimer = null;
let heartbeatTimeoutTimer = null;
let reconnectDelayMs = RECONNECT_MIN_MS;
let discoverTargets = false;
let sessionSeq = 0;
let clientGeneration = 0;
let takeoverActive = false;
let activeTakeoverTabId = null;
let activeActionNote = "";
let controlAllowed = !runID;
let activeControlLease = "";
let controlLeaseSeq = 0;
let controlRevocation = null;
// Only the exact worker instance that held the lease being recovered may accept
// an automatic recovery grant on socket reconnect (checked via previousLeaseId).
// A freshly restarted worker or a different browser/profile starts with "" and
// fails closed on recovery grants.
let workerLastLeaseId = "";
const controlOperations = new Set();
const debuggerOperations = new Map(); // raw promise -> diagnostic metadata, never command params
const unconfirmedDetachTabs = new Map(); // tabId -> bounded detach failure category

function trackDebuggerOperation(promise, tabId, method) {
  debuggerOperations.set(promise, { tabId, method, started: Date.now() });
  const done = () => debuggerOperations.delete(promise);
  promise.then(done, done);
}

function pendingOperations() {
  const now = Date.now();
  const debug = Array.from(debuggerOperations.values()).slice(0, 8).map(({ tabId, method, started }) =>
    `${tabId}:${method}:${now - started}ms`);
  const tabs = queue => Array.from(queue.keys()).slice(0, 8).join(",");
  return `control=${controlOperations.size} debugger=${debuggerOperations.size}[${debug}] input=[${tabs(tabInputQueues)}] attach=[${tabs(pendingAttaches)}]`;
}

async function changeControlLease(allow, leaseId = "", opts = {}) {
  const internalCleanup = Boolean(!allow && opts && opts.internalCleanup);
  const seq = internalCleanup ? controlLeaseSeq : ++controlLeaseSeq;
  if (allow) {
    const grantSocket = ws;
    if (controlRevocation) await controlRevocation;
    if (seq !== controlLeaseSeq || ws !== grantSocket) {
      throw new Error("浏览器控制权限已撤销");
    }
    if (opts && opts.recovery) {
      const prevLease = typeof opts.previousLeaseId === "string" ? opts.previousLeaseId : "";
      if (!Boolean(prevLease && workerLastLeaseId === prevLease)) {
        throw new Error("用户已点击接管或租约不匹配，已阻止自动恢复控制权");
      }
    }
    if (!controlAllowed && (attachedTabs.size || unconfirmedDetachTabs.size
        || controlOperations.size || debuggerOperations.size || pendingAttaches.size)) {
      await changeControlLease(false, "", { internalCleanup: true });
    }
    if (seq !== controlLeaseSeq || ws !== grantSocket) {
      throw new Error("浏览器控制权限已撤销");
    }
    workerLastLeaseId = leaseId;
    activeControlLease = leaseId;
    controlAllowed = true;
    return;
  }
  if (!internalCleanup) {
    workerLastLeaseId = "";
  }
  if (controlRevocation) {
    await controlRevocation;
    if (runID && !internalCleanup) releaseTabs();
    return;
  }
  controlAllowed = false;
  activeControlLease = "";
  takeoverActive = false;
  activeTakeoverTabId = null;
  activeActionNote = "";
  clientGeneration++;
  controlRevocation = (async () => {
    // Raw debugger promises remain tracked when their timeout wrappers expire.
    try {
      await withTimeout(Promise.allSettled([...controlOperations, ...debuggerOperations.keys(), ...tabInputQueues.values(), ...pendingAttaches.values()]), 8000, "停止浏览器操作");
    } catch (err) {
      throw new Error(`${err.message}: ${pendingOperations()}`);
    }
    await enqueueLifecycle(async () => {
      await detachAllTabsLocked(unconfirmedDetachTabs.keys());
      if (debuggerOperations.size) throw new Error(`浏览器调试操作尚未完成: ${pendingOperations()}`);
      if (unconfirmedDetachTabs.size === 0) return;
      const targets = await chrome.debugger.getTargets();
      const stillAttached = new Set(targets.filter(target => target.attached).map(target => target.tabId));
      for (const tabId of unconfirmedDetachTabs.keys()) {
        if (!stillAttached.has(tabId)) unconfirmedDetachTabs.delete(tabId);
      }
      if (unconfirmedDetachTabs.size > 0) {
        const tabs = Array.from(unconfirmedDetachTabs).slice(0, 8).map(([id, reason]) => `${id}:${reason}`);
        throw new Error(`浏览器调试连接尚未释放: tabs=[${tabs}]`);
      }
    });
  })();
  try {
    await controlRevocation;
    // Release before acknowledging a terminal revoke. The next same-group
    // task may start on another socket before close_run arrives.
    if (runID && !internalCleanup) releaseTabs();
  } finally {
    controlRevocation = null;
  }
}

async function handoverFromPage(tabId) {
  if (runID && tabOwners.get(tabId) === runID) {
    handedOverTabs.set(tabId, { sequence: runSequence, group: initialGroup.title });
    for (const [id, bridge] of bridges) {
      if (id !== runID) bridge.forgetTarget(tabId);
    }
  }
  const socket = ws;
  const leaseId = activeControlLease || workerLastLeaseId;
  workerLastLeaseId = "";
  let error;
  try {
    await changeControlLease(false);
  } catch (err) {
    error = String(err.message || err);
  }
  if (ws === socket) {
    sendJSON({ type: "human_takeover", id: leaseId, error });
  }
}

// Serializes client reset / attach / detach transitions so a transient probe
// disconnect cannot race with and wipe out a freshly established session.
let lifecycleChain = Promise.resolve();

// sessionId -> tabId
const sessionToTab = new Map();
// tabId -> Set<sessionId>
const tabToSessions = new Map();
// Set<tabId> currently attached via chrome.debugger for Tuka sessions
const attachedTabs = new Set();
// Set<tabId> temporarily attached only for popup visual demo preview
const demoAttachedTabs = new Set();
// In-flight chrome.debugger.attach promises per tabId to avoid duplicate attach races
const pendingAttaches = new Map();
// tabId -> { tab, expiresAt } cached briefly from Target.getTargets / Target.createTarget
// so burst Target.attachToTarget across many tabs stays pure in-memory.
const recentTabSnapshots = new Map();
// tabId -> Map<method, params> of deferred *.enable commands before debugger attaches
const pendingTabEnables = new Map();
// tabId -> Promise tail for flushing deferred *.enable commands after debugger attaches
const pendingTabEnableFlushes = new Map();
// Active intent tab group spec ({ title, color }) pushed by Tuka relay.
let activeTabGroup = initialGroup ? normalizeTabGroupSpec(initialGroup) : null;

// Tabs created by Target.createTarget recently so tabs.onCreated does not emit duplicates
const recentlyCreatedTabs = new Set();
// Tabs created by this bridge via Target.createTarget (used to adopt unused blank placeholders)
const bridgeCreatedTabs = new Set();
// `${windowId}:${title}` -> groupId for Tuka's named tab groups per browser window
const namedTabGroups = new Map();
// windowId -> Promise tail to serialize tab group creation/membership updates
const tabGroupQueues = new Map();
// tabId -> { contextId, injected, lastX, lastY, glideArriveAt, typingCooldownUntil }
const tabOverlayState = new Map();
// tabId -> Promise<number|null> to dedup parallel overlay injections
const tabOverlayInjectPending = new Map();
// tabId -> Promise tail for strict FIFO ordering of Input.* and screenshot commands
const tabInputQueues = new Map();

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function withTimeout(promise, ms, label) {
  let timer = null;
  const timeoutPromise = new Promise((_, reject) => {
    timer = setTimeout(() => {
      reject(new Error(`${label} timed out after ${ms}ms`));
    }, ms);
  });
  return Promise.race([promise, timeoutPromise]).finally(() => {
    if (timer !== null) {
      clearTimeout(timer);
    }
  });
}

function enqueueLifecycle(fn) {
  const next = lifecycleChain.then(fn, fn);
  lifecycleChain = next.catch(() => {});
  return next;
}

function sendDebuggerCommand(tabId, method, params = {}, timeoutMs = DEBUGGER_COMMAND_TIMEOUT_MS, allowWithoutControl = false) {
  if (!controlAllowed && !allowWithoutControl) {
    return Promise.reject(new Error("用户已接管，浏览器控制权限已撤销"));
  }
  const pending = chrome.debugger.sendCommand({ tabId }, method, params || {});
  trackDebuggerOperation(pending, tabId, /^[A-Za-z]{1,32}\.[A-Za-z]{1,64}$/.test(method) ? method : "unknown");
  return withTimeout(
    pending,
    timeoutMs,
    `CDP ${method} (tab ${tabId})`
  );
}

function ensureKeepaliveAlarm() {
  try {
    chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
  } catch (_) {}
}

function clamp(val, min, max) {
  if (!Number.isFinite(val)) return min;
  return Math.max(min, Math.min(max, val));
}

function detectBrowserKind() {
  const ua = (navigator.userAgent || "").toLowerCase();
  if (ua.includes("edg/") || ua.includes("edge/")) {
    return "edge";
  }
  return "chrome";
}

function isRestrictedUrl(url) {
  if (!url || typeof url !== "string") {
    return false;
  }
  const lower = url.trim().toLowerCase();
  return (
    lower.startsWith("edge://") ||
    lower.startsWith("chrome://") ||
    lower.startsWith("devtools://") ||
    lower.startsWith("chrome-extension://") ||
    lower.startsWith("extension://") ||
    lower.startsWith("view-source:")
  );
}

function targetIdForTab(tabId) {
  return `tab-${tabId}`;
}

function parseTabId(targetId) {
  if (typeof targetId !== "string" || !targetId.startsWith("tab-")) {
    return null;
  }
  const id = Number.parseInt(targetId.slice(4), 10);
  return Number.isFinite(id) ? id : null;
}

function tabToTargetInfo(tab) {
  const tabId = tab.id;
  return {
    targetId: targetIdForTab(tabId),
    type: "page",
    title: tab.title || "",
    url: tab.url || tab.pendingUrl || "about:blank",
    attached: attachedTabs.has(tabId) || tabToSessions.has(tabId),
    canAccessOpener: false,
    browserContextId: "default",
  };
}

function updateBadge() {
  if (runID) return;
  try {
    if (connected) {
      chrome.action.setBadgeText({ text: "ON" });
      chrome.action.setBadgeBackgroundColor({ color: "#16a34a" });
    } else {
      chrome.action.setBadgeText({ text: "OFF" });
      chrome.action.setBadgeBackgroundColor({ color: "#6b7280" });
    }
  } catch (_) {
    // Ignore badge API errors when action is unavailable.
  }
}

async function loadVirtualCursorPreference() {
  try {
    const stored = await chrome.storage.local.get([VIRTUAL_CURSOR_STORAGE_KEY]);
    if (typeof stored[VIRTUAL_CURSOR_STORAGE_KEY] === "boolean") {
      virtualCursorEnabled = stored[VIRTUAL_CURSOR_STORAGE_KEY];
    }
  } catch (_) {
    // Keep default enabled state.
  }
  return virtualCursorEnabled;
}

function isBlankUrl(url) {
  if (!url || typeof url !== "string") {
    return true;
  }
  const lower = url.trim().toLowerCase();
  return lower === "" || lower === "about:blank";
}

function hashStringFNV1a(str) {
  let hash = 2166136261;
  const bytes = new TextEncoder().encode(str);
  for (let i = 0; i < bytes.length; i++) {
    hash ^= bytes[i];
    hash = Math.imul(hash, 16777619) >>> 0;
  }
  return hash >>> 0;
}

function colorForTabGroupTitle(title) {
  const trimmed = typeof title === "string" ? title.trim() : "";
  if (!trimmed || trimmed.toLowerCase() === DEFAULT_TAB_GROUP_TITLE.toLowerCase()) {
    return DEFAULT_TAB_GROUP_COLOR;
  }
  const idx = hashStringFNV1a(trimmed.toLowerCase()) % TAB_GROUP_PALETTE.length;
  return TAB_GROUP_PALETTE[idx];
}

function normalizeTabGroupSpec(rawSpec) {
  let title =
    rawSpec && typeof rawSpec.title === "string"
      ? rawSpec.title.replace(/[\u0000-\u001f\u007f]+/g, " ").replace(/\s+/g, " ").trim()
      : "";
  if (title) {
    const chars = Array.from(title);
    if (chars.length > MAX_TAB_GROUP_TITLE_CHARS) {
      title = chars.slice(0, MAX_TAB_GROUP_TITLE_CHARS).join("").trim();
    }
  }
  if (!title) {
    title = DEFAULT_TAB_GROUP_TITLE;
  }
  let color =
    rawSpec && typeof rawSpec.color === "string" ? rawSpec.color.trim().toLowerCase() : "";
  if (!VALID_TAB_GROUP_COLORS.has(color)) {
    color = colorForTabGroupTitle(title);
  }
  return { title, color };
}

function currentTabGroupSpec() {
  return activeTabGroup ? activeTabGroup : { title: DEFAULT_TAB_GROUP_TITLE, color: DEFAULT_TAB_GROUP_COLOR };
}

function tabGroupCacheKey(windowId, title) {
  return `${windowId}:${title}`;
}

function deleteCachedGroupById(groupId) {
  for (const [key, gid] of namedTabGroups.entries()) {
    if (gid === groupId) {
      namedTabGroups.delete(key);
    }
  }
}

function enqueueWindowTabGroup(windowId, fn) {
  const prev = tabGroupQueues.get(windowId) || Promise.resolve();
  const run = prev.then(fn, fn);
  const tail = run.catch(() => {});
  tabGroupQueues.set(windowId, tail);
  tail.finally(() => {
    if (tabGroupQueues.get(windowId) === tail) {
      tabGroupQueues.delete(windowId);
    }
  });
  return run;
}

async function ensureTabInGroupLocked(tabId, rawSpec) {
  try {
    const currentTab = await chrome.tabs.get(tabId);
    if (!currentTab || typeof currentTab.id !== "number") {
      return null;
    }
    const windowId = currentTab.windowId;
    if (typeof windowId !== "number" || windowId < 0) {
      return null;
    }

    const spec = normalizeTabGroupSpec(rawSpec || currentTabGroupSpec());
    const cacheKey = tabGroupCacheKey(windowId, spec.title);

    let groupId = namedTabGroups.get(cacheKey) ?? null;
    if (groupId !== null && chrome.tabGroups && typeof chrome.tabGroups.get === "function") {
      try {
        const existing = await chrome.tabGroups.get(groupId);
        if (!existing || existing.windowId !== windowId || (existing.title || "") !== spec.title) {
          namedTabGroups.delete(cacheKey);
          groupId = null;
        }
      } catch (_) {
        namedTabGroups.delete(cacheKey);
        groupId = null;
      }
    }

    if (groupId === null && chrome.tabGroups && typeof chrome.tabGroups.query === "function") {
      try {
        const groups = await chrome.tabGroups.query({
          windowId,
          title: spec.title,
        });
        if (Array.isArray(groups) && groups.length > 0 && typeof groups[0].id === "number") {
          groupId = groups[0].id;
          namedTabGroups.set(cacheKey, groupId);
        }
      } catch (_) {}
    }

    if (groupId !== null && currentTab.groupId === groupId) {
      return groupId;
    }

    if (groupId !== null) {
      try {
        await chrome.tabs.group({ groupId, tabIds: [tabId] });
        return groupId;
      } catch (_) {
        namedTabGroups.delete(cacheKey);
        groupId = null;
      }
    }

    const newGroupId = await chrome.tabs.group({ tabIds: [tabId] });
    namedTabGroups.set(cacheKey, newGroupId);
    if (chrome.tabGroups && typeof chrome.tabGroups.update === "function") {
      try {
        await chrome.tabGroups.update(newGroupId, {
          title: spec.title,
          color: spec.color,
          collapsed: false,
        });
      } catch (_) {}
    }
    return newGroupId;
  } catch (_) {
    // Popup/app windows or closed tabs may reject grouping; never break tab creation.
    return null;
  }
}

async function ensureTabInGroup(tabOrId, groupSpec = null) {
  if (!chrome.tabs || typeof chrome.tabs.group !== "function") {
    return null;
  }
  const tabId = typeof tabOrId === "number" ? tabOrId : tabOrId && tabOrId.id;
  if (typeof tabId !== "number") {
    return null;
  }

  let initialWindowId =
    typeof tabOrId === "object" && tabOrId && typeof tabOrId.windowId === "number"
      ? tabOrId.windowId
      : null;
  if (initialWindowId === null) {
    try {
      const fetched = await chrome.tabs.get(tabId);
      initialWindowId = fetched && typeof fetched.windowId === "number" ? fetched.windowId : null;
    } catch (_) {
      return null;
    }
  }
  if (initialWindowId === null || initialWindowId < 0) {
    return null;
  }

  const spec = normalizeTabGroupSpec(groupSpec || currentTabGroupSpec());
  return enqueueWindowTabGroup(initialWindowId, () => ensureTabInGroupLocked(tabId, spec));
}

async function ensureChildTabInOpenerOrActiveGroup(tab) {
  if (!tab || typeof tab.id !== "number") {
    return null;
  }
  if (typeof tab.openerTabId === "number" && chrome.tabs && typeof chrome.tabs.group === "function") {
    try {
      const opener = await chrome.tabs.get(tab.openerTabId);
      if (
        opener &&
        typeof opener.groupId === "number" &&
        opener.groupId >= 0 &&
        typeof opener.windowId === "number" &&
        opener.windowId === tab.windowId
      ) {
        return enqueueWindowTabGroup(tab.windowId, async () => {
          try {
            await chrome.tabs.group({ groupId: opener.groupId, tabIds: [tab.id] });
            return opener.groupId;
          } catch (_) {
            return ensureTabInGroupLocked(tab.id, currentTabGroupSpec());
          }
        });
      }
    } catch (_) {
      // Opener may already be closed; fall through to active intent group.
    }
  }
  return ensureTabInGroup(tab, currentTabGroupSpec());
}

async function handlePrepareTabGroup(msg) {
  const spec = normalizeTabGroupSpec(msg);
  activeTabGroup = spec;

  if (!chrome.tabs || typeof chrome.tabs.group !== "function") {
    return { found: false, reused: false, adopted: false, title: spec.title, color: spec.color };
  }

  // 1) Look for an existing tab group with the exact intent title.
  if (chrome.tabGroups && typeof chrome.tabGroups.query === "function") {
    try {
      const groups = await chrome.tabGroups.query({ title: spec.title });
      if (Array.isArray(groups) && groups.length > 0) {
        let preferredWindowId = null;
        if (chrome.windows && typeof chrome.windows.getLastFocused === "function") {
          try {
            const win = await chrome.windows.getLastFocused();
            if (win && typeof win.id === "number") {
              preferredWindowId = win.id;
            }
          } catch (_) {}
        }
        const ordered = [...groups].sort((a, b) => {
          const aPref = preferredWindowId !== null && a.windowId === preferredWindowId ? 0 : 1;
          const bPref = preferredWindowId !== null && b.windowId === preferredWindowId ? 0 : 1;
          return aPref - bPref;
        });

        for (const group of ordered) {
          if (!group || typeof group.id !== "number") {
            continue;
          }
          const groupTabs = await chrome.tabs.query({ groupId: group.id });
          const usable = (groupTabs || []).filter((t) => {
            if (!t || typeof t.id !== "number" || !available(t.id)) {
              return false;
            }
            const url = t.url || t.pendingUrl || "";
            return !isRestrictedUrl(url);
          });
          if (usable.length === 0) {
            continue;
          }
          const chosen =
            usable.find((t) => activeTakeoverTabId === t.id) ||
            usable.find((t) => attachedTabs.has(t.id) && t.active) ||
            usable.find((t) => attachedTabs.has(t.id)) ||
            usable.find((t) => t.active) ||
            usable[usable.length - 1];
          if (runID) {
            for (const t of usable) claim(t.id);
          }
          if (typeof chosen.windowId === "number") {
            namedTabGroups.set(tabGroupCacheKey(chosen.windowId, spec.title), group.id);
          }
          if (group.collapsed && typeof chrome.tabGroups.update === "function") {
            try {
              await chrome.tabGroups.update(group.id, { collapsed: false });
            } catch (_) {}
          }
          return {
            found: true,
            reused: true,
            adopted: false,
            groupId: group.id,
            targetId: targetIdForTab(chosen.id),
            title: spec.title,
            color: group.color || spec.color,
          };
        }
      }
    } catch (_) {}
  }

  // 2) Adopt an unused blank placeholder tab created by this bridge (e.g. initial
  // connect --pin-tab) so we don't leave behind an orphan "Tuka" group.
  for (const candidateTabId of Array.from(bridgeCreatedTabs)) {
    let tab;
    try {
      tab = await chrome.tabs.get(candidateTabId);
    } catch (_) {
      bridgeCreatedTabs.delete(candidateTabId);
      continue;
    }
    if (!tab || typeof tab.id !== "number" || typeof tab.windowId !== "number" || tab.windowId < 0) {
      continue;
    }
    if (!isBlankUrl(tab.url || tab.pendingUrl || "")) {
      continue;
    }

    let eligible = typeof tab.groupId !== "number" || tab.groupId < 0;
    let inDefaultGroup = false;
    if (!eligible && chrome.tabGroups && typeof chrome.tabGroups.get === "function") {
      try {
        const g = await chrome.tabGroups.get(tab.groupId);
        if (g && (g.title || "") === DEFAULT_TAB_GROUP_TITLE && spec.title !== DEFAULT_TAB_GROUP_TITLE) {
          eligible = true;
          inDefaultGroup = true;
        }
      } catch (_) {}
    }
    if (!eligible) {
      continue;
    }

    const adoptedResult = await enqueueWindowTabGroup(tab.windowId, async () => {
      try {
        const fresh = await chrome.tabs.get(tab.id);
        if (!fresh || !isBlankUrl(fresh.url || fresh.pendingUrl || "")) {
          return null;
        }
        if (
          inDefaultGroup &&
          typeof fresh.groupId === "number" &&
          fresh.groupId >= 0 &&
          chrome.tabGroups &&
          typeof chrome.tabGroups.update === "function"
        ) {
          const tabsInDefault = await chrome.tabs.query({ groupId: fresh.groupId });
          if (Array.isArray(tabsInDefault) && tabsInDefault.length === 1) {
            await chrome.tabGroups.update(fresh.groupId, {
              title: spec.title,
              color: spec.color,
              collapsed: false,
            });
            deleteCachedGroupById(fresh.groupId);
            namedTabGroups.set(tabGroupCacheKey(fresh.windowId, spec.title), fresh.groupId);
            return {
              found: true,
              reused: true,
              adopted: true,
              groupId: fresh.groupId,
              targetId: targetIdForTab(fresh.id),
              title: spec.title,
              color: spec.color,
            };
          }
        }
        const gid = await ensureTabInGroupLocked(fresh.id, spec);
        if (typeof gid === "number") {
          return {
            found: true,
            reused: true,
            adopted: true,
            groupId: gid,
            targetId: targetIdForTab(fresh.id),
            title: spec.title,
            color: spec.color,
          };
        }
        return null;
      } catch (_) {
        return null;
      }
    });

    if (adoptedResult) {
      return adoptedResult;
    }
  }

  return {
    found: false,
    reused: false,
    adopted: false,
    title: spec.title,
    color: spec.color,
  };
}

async function setVirtualCursorPreference(enabled) {
  virtualCursorEnabled = Boolean(enabled);
  try {
    await chrome.storage.local.set({ [VIRTUAL_CURSOR_STORAGE_KEY]: virtualCursorEnabled });
  } catch (_) {}

  await Promise.all([refreshCursor(), ...[...bridges.values()].map(b => b.refreshCursor())]);
  return virtualCursorEnabled;
}

async function refreshCursor() {
  const tabs = Array.from(attachedTabs);
  await Promise.all(
    tabs.map(async (tabId) => {
      if (!isTakeoverVisualActive(tabId)) {
        return;
      }
      const st = tabOverlayState.get(tabId);
      if (st && st.injected && st.contextId !== null) {
        await callOverlay(tabId, "setCursorVisible", [virtualCursorEnabled], {
          allowWhenDisabled: true,
        });
      } else {
        await ensureOverlayInjected(tabId);
      }
    })
  );
}

function getTabOverlayState(tabId) {
  let st = tabOverlayState.get(tabId);
  if (!st) {
    st = {
      contextId: null,
      injected: false,
      handoverContextId: null,
      lastX: null,
      lastY: null,
      glideArriveAt: 0,
      typingCooldownUntil: 0,
    };
    tabOverlayState.set(tabId, st);
  }
  return st;
}

function invalidateTabOverlayContext(tabId) {
  const st = tabOverlayState.get(tabId);
  if (st) {
    st.contextId = null;
    st.injected = false;
  }
}

function clearTabOverlayTracking(tabId) {
  tabOverlayState.delete(tabId);
  tabOverlayInjectPending.delete(tabId);
  tabInputQueues.delete(tabId);
  pendingTabEnables.delete(tabId);
  pendingTabEnableFlushes.delete(tabId);
}

function enqueueTabInput(tabId, fn) {
  const prev = tabInputQueues.get(tabId) || Promise.resolve();
  const generation = clientGeneration;
  const run = prev.then(() => {
    if (!controlAllowed || generation !== clientGeneration) throw new Error("浏览器操作已取消");
    return fn();
  });
  const tail = run.catch(() => {});
  tabInputQueues.set(tabId, tail);
  tail.finally(() => {
    if (tabInputQueues.get(tabId) === tail) {
      tabInputQueues.delete(tabId);
    }
  });
  return run;
}

async function getOverlayScriptSource() {
  if (cachedOverlayScript) {
    return cachedOverlayScript;
  }
  const resp = await fetch(chrome.runtime.getURL("cursor-overlay.js"), {
    cache: "no-store",
  });
  if (!resp.ok) {
    throw new Error(`Failed to load cursor-overlay.js: ${resp.status}`);
  }
  cachedOverlayScript = await resp.text();
  return cachedOverlayScript;
}

function isTabDebuggerActive(tabId) {
  return attachedTabs.has(tabId) || demoAttachedTabs.has(tabId);
}

function isTakeoverVisualActive(tabId) {
  return demoAttachedTabs.has(tabId) || isPageHandoverActive(tabId);
}

function isPageHandoverActive(tabId) {
  return (
    controlAllowed &&
    takeoverActive &&
    activeTakeoverTabId === tabId &&
    attachedTabs.has(tabId) &&
    !demoAttachedTabs.has(tabId)
  );
}

function isLivenessProbeEval(method, params) {
  return (
    method === "Runtime.evaluate" &&
    typeof params?.expression === "string" &&
    params.expression.trim() === "1"
  );
}

function isTabOperationCommand(method, params) {
  if (typeof method !== "string" || !method) {
    return false;
  }
  if (
    method === "Target.setAutoAttach" ||
    method === "Runtime.runIfWaitingForDebugger" ||
    method === "Runtime.releaseObject" ||
    method === "Runtime.releaseObjectGroup" ||
    /^[A-Za-z]+\.(enable|disable)$/.test(method)
  ) {
    return false;
  }
  if (isLivenessProbeEval(method, params)) {
    return false;
  }
  return true;
}

function cacheTabSnapshot(tab) {
  if (!tab || typeof tab.id !== "number") {
    return;
  }
  recentTabSnapshots.set(tab.id, {
    tab,
    expiresAt: Date.now() + TARGET_SNAPSHOT_TTL_MS,
  });
}

function getFreshTabSnapshot(tabId) {
  const entry = recentTabSnapshots.get(tabId);
  if (!entry) {
    return null;
  }
  if (entry.expiresAt <= Date.now()) {
    recentTabSnapshots.delete(tabId);
    return null;
  }
  return entry.tab;
}

async function flushPendingTabEnables(tabId) {
  const inFlight = pendingTabEnableFlushes.get(tabId);
  if (inFlight) {
    await inFlight;
  }
  const queued = pendingTabEnables.get(tabId);
  if (!queued || queued.size === 0) {
    return;
  }
  pendingTabEnables.delete(tabId);
  const entries = Array.from(queued.entries());
  const flushPromise = Promise.all(
    entries.map(([enableMethod, enableParams]) =>
      sendDebuggerCommand(tabId, enableMethod, enableParams || {}, 5000).catch(() => {})
    )
  ).finally(() => {
    if (pendingTabEnableFlushes.get(tabId) === flushPromise) {
      pendingTabEnableFlushes.delete(tabId);
    }
  });
  pendingTabEnableFlushes.set(tabId, flushPromise);
  await flushPromise;
}

function setActiveTakeoverTab(tabId) {
  const nextTabId = typeof tabId === "number" ? tabId : null;
  const prevTabId = activeTakeoverTabId;
  if (prevTabId !== nextTabId) {
    activeTakeoverTabId = nextTabId;
    if (prevTabId !== null && !demoAttachedTabs.has(prevTabId)) {
      const prevPending = tabOverlayInjectPending.get(prevTabId);
      const cleanupPrev = () => {
        if (activeTakeoverTabId !== prevTabId && !demoAttachedTabs.has(prevTabId)) {
          return destroyOverlayOnTab(prevTabId, true);
        }
        return undefined;
      };
      if (prevPending) {
        void prevPending.finally(cleanupPrev);
      } else {
        void cleanupPrev();
      }
    }
  }
  if (nextTabId !== null && isTakeoverVisualActive(nextTabId)) {
    const st = tabOverlayState.get(nextTabId);
    if (!st || !st.injected || st.contextId === null || st.isPreview) {
      void ensureOverlayInjected(nextTabId);
    }
  }
}

async function getTabFallbackFaviconUrl(tabId) {
  try {
    const tab = await chrome.tabs.get(tabId);
    const url = tab && typeof tab.favIconUrl === "string" ? tab.favIconUrl.trim() : "";
    if (!url || url.startsWith("data:image/svg+xml")) {
      return "";
    }
    return url;
  } catch (_) {
    return "";
  }
}

async function ensureOverlayInjected(tabId, forceReinject = false, allowWhenDisabled = false, preview = false) {
  if (!isTabDebuggerActive(tabId)) {
    return null;
  }
  // Never let a popup preview overwrite an active agent-controlled takeover tab.
  if (preview && isPageHandoverActive(tabId)) {
    return null;
  }
  if (!allowWhenDisabled && !isTakeoverVisualActive(tabId)) {
    return null;
  }

  const st = getTabOverlayState(tabId);
  const wantPreview = Boolean(preview || !isPageHandoverActive(tabId));
  if (!forceReinject && st.contextId !== null && st.injected && (wantPreview || !st.isPreview)) {
    return st.contextId;
  }

  if (tabOverlayInjectPending.has(tabId)) {
    return tabOverlayInjectPending.get(tabId);
  }

  const promise = (async () => {
    try {
      const [scriptSource, fallbackFaviconUrl] = await Promise.all([
        getOverlayScriptSource(),
        getTabFallbackFaviconUrl(tabId),
      ]);
      if (!isTabDebuggerActive(tabId) || (!allowWhenDisabled && !isTakeoverVisualActive(tabId))) {
        return null;
      }
      const isPreview = allowWhenDisabled && demoAttachedTabs.has(tabId);
      let contextId = forceReinject ? null : st.contextId;
      if (contextId === null) {
        const tree = await sendDebuggerCommand(tabId, "Page.getFrameTree", {}, OVERLAY_COMMAND_TIMEOUT_MS, isPreview);
        const frameId = tree && tree.frameTree && tree.frameTree.frame && tree.frameTree.frame.id;
        if (!frameId) {
          return null;
        }
        const world = await sendDebuggerCommand(
          tabId,
          "Page.createIsolatedWorld",
          {
            frameId,
            worldName: OVERLAY_WORLD,
            grantUniveralAccess: false,
          },
          OVERLAY_COMMAND_TIMEOUT_MS, isPreview
        );
        if (!world || typeof world.executionContextId !== "number") {
          return null;
        }
        contextId = world.executionContextId;
      }

      const shieldsInput = !preview && isPageHandoverActive(tabId);
      if (shieldsInput) {
        // Binding an existing context by ID delivers bindingCalled even when
        // Runtime is disabled. Leave Runtime.enable/disable to the CDP client.
        await sendDebuggerCommand(tabId, "Runtime.addBinding", {
          name: HANDOVER_BINDING,
          executionContextId: contextId,
        }, OVERLAY_COMMAND_TIMEOUT_MS);
      }
      const evalRes = await sendDebuggerCommand(
        tabId,
        "Runtime.evaluate",
        {
          contextId,
          expression: scriptSource,
          silent: true,
          returnByValue: true,
        },
        OVERLAY_COMMAND_TIMEOUT_MS, isPreview
      );

      if (preview && isPageHandoverActive(tabId)) {
        return null;
      }
      if (evalRes && evalRes.exceptionDetails) {
        st.contextId = null;
        st.injected = false;
        return null;
      }

      if (evalRes && evalRes.result && evalRes.result.value === false) {
        st.contextId = contextId;
        st.injected = false;
        return null;
      }

      const showCursor = Boolean(virtualCursorEnabled || allowWhenDisabled);
      const noteForTab = shieldsInput ? activeActionNote : "";
      await sendDebuggerCommand(
        tabId,
        "Runtime.evaluate",
        {
          contextId,
          expression: `if (globalThis.__tukaCursor) { globalThis.__tukaCursor.setCursorVisible(${JSON.stringify(showCursor)}); globalThis.__tukaCursor.applyTakeoverFavicon(${JSON.stringify(fallbackFaviconUrl)}); globalThis.__tukaCursor.setInputShield(${shieldsInput}); globalThis.__tukaCursor.setActionNote(${JSON.stringify(noteForTab)}); }`,
          silent: true,
          returnByValue: true,
        },
        OVERLAY_COMMAND_TIMEOUT_MS, isPreview
      );

      if (!isTabDebuggerActive(tabId) || (!allowWhenDisabled && !isTakeoverVisualActive(tabId))) {
        try {
          await sendDebuggerCommand(
            tabId,
            "Runtime.evaluate",
            {
              contextId,
              expression: "globalThis.__tukaCursor && globalThis.__tukaCursor.destroy(true)",
              silent: true,
              returnByValue: true,
            },
            OVERLAY_COMMAND_TIMEOUT_MS, true
          );
        } catch (_) {}
        st.contextId = null;
        st.handoverContextId = null;
        st.injected = false;
        return null;
      }

      st.contextId = contextId;
      st.handoverContextId = shieldsInput ? contextId : null;
      st.injected = true;
      st.isPreview = !shieldsInput;
      return contextId;
    } catch (_) {
      st.injected = false;
      return null;
    } finally {
      tabOverlayInjectPending.delete(tabId);
    }
  })();

  tabOverlayInjectPending.set(tabId, promise);
  return promise;
}

async function callOverlay(tabId, methodName, args = [], opts = {}) {
  const allowWhenDisabled = Boolean(opts.allowWhenDisabled);
  const preview = Boolean(opts.preview || methodName === "runDemo");
  if (!isTabDebuggerActive(tabId)) {
    return false;
  }
  // Abort popup preview calls immediately once the tab becomes the active agent takeover tab.
  if (preview && isPageHandoverActive(tabId)) {
    return false;
  }
  if (!allowWhenDisabled && !isTakeoverVisualActive(tabId)) {
    return false;
  }

  const serializedArgs = args.map((arg) => JSON.stringify(arg)).join(",");
  const expression = `globalThis.__tukaCursor && typeof globalThis.__tukaCursor[${JSON.stringify(methodName)}] === "function" ? globalThis.__tukaCursor[${JSON.stringify(methodName)}](${serializedArgs}) : false`;

  const tryInvoke = async (contextId) => {
    const res = await sendDebuggerCommand(
      tabId,
      "Runtime.evaluate",
      {
        contextId,
        expression,
        silent: true,
        returnByValue: true,
      },
      OVERLAY_COMMAND_TIMEOUT_MS, allowWhenDisabled && demoAttachedTabs.has(tabId)
    );
    return !res?.exceptionDetails && res?.result?.value !== false;
  };

  try {
    let contextId = await ensureOverlayInjected(tabId, false, allowWhenDisabled, preview);
    if (contextId === null) {
      return false;
    }
    try {
      if (await tryInvoke(contextId)) {
        return true;
      }
    } catch (_) {
      // Context likely invalidated by navigation; retry once below.
    }

    if (opts.noRetry) {
      return false;
    }
    invalidateTabOverlayContext(tabId);
    contextId = await ensureOverlayInjected(tabId, true, allowWhenDisabled, preview);
    if (contextId === null) {
      return false;
    }
    return await tryInvoke(contextId);
  } catch (_) {
    invalidateTabOverlayContext(tabId);
    return false;
  }
}

async function destroyOverlayOnTab(tabId, immediate = false) {
  const st = tabOverlayState.get(tabId);
  const contextId = st?.contextId ?? st?.handoverContextId;
  if (contextId == null || !isTabDebuggerActive(tabId)) {
    invalidateTabOverlayContext(tabId);
    return;
  }
  try {
    await sendDebuggerCommand(
      tabId,
      "Runtime.evaluate",
      {
        contextId,
        expression: `globalThis.__tukaCursor && globalThis.__tukaCursor.destroy(${Boolean(immediate)})`,
        silent: true,
        returnByValue: true,
      },
      OVERLAY_COMMAND_TIMEOUT_MS, true
    );
  } catch (_) {}
  if (st.handoverContextId === contextId) {
    st.handoverContextId = null;
  }
  if (st.contextId === contextId) {
    invalidateTabOverlayContext(tabId);
  }
}

async function loadRelayConfig() {
  let fileCfg = { relayUrl: DEFAULT_RELAY_URL, token: "" };
  try {
    const resp = await fetch(chrome.runtime.getURL("relay-config.json"), {
      cache: "no-store",
    });
    if (resp.ok) {
      const parsed = await resp.json();
      if (parsed && typeof parsed.relayUrl === "string" && parsed.relayUrl.trim()) {
        fileCfg.relayUrl = parsed.relayUrl.trim();
      }
      if (parsed && typeof parsed.token === "string" && parsed.token.trim()) {
        fileCfg.token = parsed.token.trim();
      }
    }
  } catch (_) {
    // relay-config.json is optional if configured in chrome.storage.local.
  }

  let stored = {};
  try {
    stored = await chrome.storage.local.get(["relayUrl", "token"]);
  } catch (_) {
    stored = {};
  }

  const relayUrl =
    typeof stored.relayUrl === "string" && stored.relayUrl.trim()
      ? stored.relayUrl.trim()
      : fileCfg.relayUrl;
  const token =
    typeof stored.token === "string" && stored.token.trim()
      ? stored.token.trim()
      : fileCfg.token;

  return { relayUrl, token };
}

function sendJSON(obj) {
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    return false;
  }
  try {
    ws.send(JSON.stringify(obj));
    return true;
  } catch (err) {
    lastError = String(err);
    return false;
  }
}

function clearConnectTimer() {
  if (connectTimer !== null) {
    clearTimeout(connectTimer);
    connectTimer = null;
  }
}

function clearReconnectTimer() {
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
}

function clearHeartbeatTimeout() {
  if (heartbeatTimeoutTimer !== null) {
    clearTimeout(heartbeatTimeoutTimer);
    heartbeatTimeoutTimer = null;
  }
}

function stopHeartbeat() {
  if (heartbeatTimer !== null) {
    clearInterval(heartbeatTimer);
    heartbeatTimer = null;
  }
  clearHeartbeatTimeout();
}

function markInboundActivity() {
  lastInboundAt = Date.now();
  clearHeartbeatTimeout();
}

function sendHeartbeatPing(socket) {
  if (!socket || ws !== socket || socket.readyState !== WebSocket.OPEN) {
    return;
  }
  const ok = sendJSON({ type: "ping", ts: Date.now() });
  if (!ok) {
    dropStaleSocket(socket, "Failed to send heartbeat ping");
    return;
  }
  if (heartbeatTimeoutTimer === null) {
    heartbeatTimeoutTimer = setTimeout(() => {
      heartbeatTimeoutTimer = null;
      if (ws === socket) {
        dropStaleSocket(socket, "Relay heartbeat timed out");
      }
    }, HEARTBEAT_TIMEOUT_MS);
  }
}

function startHeartbeat(socket) {
  stopHeartbeat();
  heartbeatTimer = setInterval(() => {
    if (ws !== socket || !ws || ws.readyState !== WebSocket.OPEN) {
      stopHeartbeat();
      return;
    }
    sendHeartbeatPing(socket);
    for (const tabId of attachedTabs) {
      if (isTakeoverVisualActive(tabId)) {
        callOverlay(tabId, "ping", [], { noRetry: true });
      }
    }
  }, HEARTBEAT_INTERVAL_MS);
}

function scheduleReconnect() {
  if (disposed) return;
  // Discovery reconnects independently. Only retire a child after its own
  // connection has been unavailable beyond the relay's recovery window.
  if (runID) {
    if (!disconnectedSince) disconnectedSince = Date.now();
    if (Date.now() - disconnectedSince >= 45000) {
      bridges.delete(runID);
      void dispose();
      return;
    }
  }
  if (reconnectTimer !== null) {
    return;
  }
  const delay = reconnectDelayMs;
  reconnectDelayMs = Math.min(reconnectDelayMs * 2, RECONNECT_MAX_MS);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    connectRelay();
  }, delay);
}

function dropStaleSocket(socket, reason) {
  if (ws !== socket) {
    return;
  }
  controlLeaseSeq++;
  controlAllowed = false;
  activeControlLease = "";
  takeoverActive = false;
  activeTakeoverTabId = null;
  activeActionNote = "";
  ws = null;
  wsConnectingSince = 0;
  connected = false;
  lastError = reason || "Relay connection lost";
  clearConnectTimer();
  stopHeartbeat();
  updateBadge();
  try {
    socket.close();
  } catch (_) {}
  enqueueLifecycle(() => detachAllTabsLocked());
  scheduleReconnect();
}

function normalizeActionNote(raw) {
  if (typeof raw !== "string") {
    return "";
  }
  const cleaned = raw.replace(/[\u0000-\u001f\u007f]+/g, " ").replace(/\s+/g, " ").trim();
  if (!cleaned) {
    return "";
  }
  const chars = Array.from(cleaned);
  if (chars.length <= MAX_ACTION_NOTE_CHARS) {
    return cleaned;
  }
  return chars.slice(0, MAX_ACTION_NOTE_CHARS - 1).join("").trimEnd() + "…";
}

async function handleActionNote(msg, socket = ws, leaseId = activeControlLease) {
  if (!controlAllowed || ws !== socket || activeControlLease !== leaseId) {
    return;
  }
  activeActionNote = normalizeActionNote(msg && msg.text);
  if (!takeoverActive || activeTakeoverTabId === null) {
    return;
  }
  const tabId = activeTakeoverTabId;
  if (!isTakeoverVisualActive(tabId)) {
    return;
  }
  await callOverlay(tabId, "setActionNote", [activeActionNote], { noRetry: true });
}

async function setTakeoverActiveLocked(active) {
  takeoverActive = Boolean(active);
  if (takeoverActive) {
    if (activeTakeoverTabId !== null && isTakeoverVisualActive(activeTakeoverTabId)) {
      await ensureOverlayInjected(activeTakeoverTabId, false);
    }
  } else {
    activeActionNote = "";
    const tabs = new Set([...attachedTabs, ...tabOverlayState.keys()]);
    for (const tabId of demoAttachedTabs) {
      tabs.delete(tabId);
    }
    await Promise.all(Array.from(tabs, (tabId) => destroyOverlayOnTab(tabId, false)));
  }
}

async function detachAllTabsLocked(retryTabs = [], opts = {}) {
  if (opts.bumpGeneration !== false) {
    clientGeneration++;
  }
  discoverTargets = false;
  activeTakeoverTabId = null;
  const tabs = new Set([...attachedTabs, ...retryTabs]);
  sessionToTab.clear();
  tabToSessions.clear();
  recentTabSnapshots.clear();
  pendingTabEnables.clear();
  pendingTabEnableFlushes.clear();
  await Promise.all(Array.from(tabs, tabId => detachDebugger(tabId, true)));
}

// Individual target closes and whole-run revocation must both track a detach
// that times out. Only confirmation (or a later getTargets check) clears it.
async function detachDebugger(tabId, immediate) {
  await destroyOverlayOnTab(tabId, immediate);
  attachedTabs.delete(tabId);
  clearTabOverlayTracking(tabId);
  unconfirmedDetachTabs.set(tabId, "pending");
  try {
    const detach = Promise.resolve(chrome.debugger.detach({ tabId }));
    trackDebuggerOperation(detach, tabId, "debugger.detach");
    await withTimeout(detach, DEBUGGER_DETACH_TIMEOUT_MS, `chrome.debugger.detach(${tabId})`);
    unconfirmedDetachTabs.delete(tabId);
  } catch (err) {
    // Browser errors may contain URLs; never forward arbitrary exception text.
    const reason = /timed out|not attached|no tab|cannot attach|busy|access denied/i.exec(err?.message)?.[0];
    if (unconfirmedDetachTabs.has(tabId)) unconfirmedDetachTabs.set(tabId, reason || "detach failed");
  }
}

async function ensureDebuggerAttached(tabId) {
  claim(tabId);
  // Wait through an in-progress preview attach or cleanup before attaching.
  // A preview belongs to the discovery bridge, not to this task's closure.
  const preview = previews.get(tabId);
  if (preview) {
    await preview.stop();
    claim(tabId);
  }
  if (attachedTabs.has(tabId)) {
    return;
  }
  // Keep the raw operation in the drain barrier, even when the caller times
  // out. A late successful attach must still be detached before releasing.
  let pending = pendingAttaches.get(tabId);
  if (!pending) {
    pending = (async () => {
      try {
        await chrome.debugger.attach({ tabId }, "1.3");
      } catch (err) {
        if (!String(err?.message || err).includes("Another debugger is already attached")) throw err;
        // Recover a stale attachment left by a previous service worker.
        claim(tabId);
        await chrome.debugger.detach({ tabId });
        claim(tabId);
        await chrome.debugger.attach({ tabId }, "1.3");
      }
      attachedTabs.add(tabId);
    })();
    pendingAttaches.set(tabId, pending);
    const done = () => pendingAttaches.delete(tabId);
    pending.then(done, done);
  }
  await withTimeout(pending, DEBUGGER_ATTACH_TIMEOUT_MS, `chrome.debugger.attach(${tabId})`);
  claim(tabId);

  if (isTakeoverVisualActive(tabId)) {
    ensureOverlayInjected(tabId);
  }
}

async function handleMouseEventWithOverlay(tabId, params) {
  const p = params || {};
  const type = p.type;
  const x = typeof p.x === "number" ? p.x : null;
  const y = typeof p.y === "number" ? p.y : null;
  const button = typeof p.button === "string" ? p.button : "left";
  const buttons = typeof p.buttons === "number" ? p.buttons : 0;
  const clickCount = typeof p.clickCount === "number" ? p.clickCount : 1;
  const st = getTabOverlayState(tabId);

  if (virtualCursorEnabled) {
    if (type === "mouseMoved" && x !== null && y !== null) {
      const dist = st.lastX !== null && st.lastY !== null ? Math.hypot(x - st.lastX, y - st.lastY) : 0;
      const dragging = buttons > 0;
      const durationMs = dragging ? 20 : Math.round(clamp(dist * 0.24, 70, 200));
      st.lastX = x;
      st.lastY = y;
      st.glideArriveAt = dragging ? 0 : Date.now() + durationMs;
      await callOverlay(tabId, "move", [x, y, { durationMs, dragging }]);
    } else if (type === "mousePressed") {
      if (x !== null && y !== null) {
        const dist = st.lastX !== null && st.lastY !== null ? Math.hypot(x - st.lastX, y - st.lastY) : 0;
        if (st.lastX !== null && dist > 14) {
          const glideMs = Math.round(clamp(dist * 0.22, 85, 175));
          await callOverlay(tabId, "move", [x, y, { durationMs: glideMs }]);
          await sleep(glideMs);
        } else if (st.glideArriveAt > Date.now()) {
          const waitMs = Math.min(st.glideArriveAt - Date.now(), 180);
          if (waitMs > 12) {
            await sleep(waitMs);
          }
        }
        st.lastX = x;
        st.lastY = y;
        st.glideArriveAt = 0;
      }
      await callOverlay(tabId, "press", [x, y, { button, clickCount, durationMs: 0 }]);
      await sleep(32);
    } else if (type === "mouseReleased") {
      await sleep(36);
      const res = await dispatchInputWithBypass(tabId, "Input.dispatchMouseEvent", p);
      if (x !== null && y !== null) {
        st.lastX = x;
        st.lastY = y;
      }
      await callOverlay(tabId, "release", [x, y]);
      return res || {};
    } else if (type === "mouseWheel") {
      if (x !== null && y !== null) {
        st.lastX = x;
        st.lastY = y;
      }
      await callOverlay(tabId, "wheel", [x, y, Number(p.deltaX) || 0, Number(p.deltaY) || 0]);
    }
  }

  const res = await dispatchInputWithBypass(tabId, "Input.dispatchMouseEvent", p);
  return res || {};
}

async function handleTouchEventWithOverlay(tabId, params) {
  const p = params || {};
  const type = p.type;
  const pt = Array.isArray(p.touchPoints) && p.touchPoints.length > 0 ? p.touchPoints[0] : null;
  const x = pt && typeof pt.x === "number" ? pt.x : null;
  const y = pt && typeof pt.y === "number" ? pt.y : null;

  if (virtualCursorEnabled && x !== null && y !== null) {
    const st = getTabOverlayState(tabId);
    st.lastX = x;
    st.lastY = y;
    if (type === "touchStart") {
      await callOverlay(tabId, "press", [x, y, { button: "left", clickCount: 1, durationMs: 80 }]);
    } else if (type === "touchMove") {
      await callOverlay(tabId, "move", [x, y, { durationMs: 24, dragging: true }]);
    } else if (type === "touchEnd" || type === "touchCancel") {
      await callOverlay(tabId, "release", [x, y]);
    }
  }

  const res = await dispatchInputWithBypass(tabId, "Input.dispatchTouchEvent", p);
  return res || {};
}

async function handleTypingWithOverlay(tabId, method, params) {
  const p = params || {};
  if (virtualCursorEnabled) {
    const st = getTabOverlayState(tabId);
    const now = Date.now();
    if (method === "Input.insertText") {
      if (now >= st.typingCooldownUntil) {
        st.typingCooldownUntil = now + 140;
        // Never pass typed text to overlay to avoid exposing passwords/secrets.
        await callOverlay(tabId, "typing", [""]);
      }
    } else if (method === "Input.dispatchKeyEvent") {
      const type = p.type;
      if (type === "keyDown" || type === "rawKeyDown") {
        const keyLabel = typeof p.key === "string" ? SAFE_KEY_LABELS[p.key] || "" : "";
        if (keyLabel || now >= st.typingCooldownUntil) {
          st.typingCooldownUntil = now + 140;
          await callOverlay(tabId, "typing", [keyLabel]);
        }
      }
    }
  }
  const res = await dispatchInputWithBypass(tabId, method, p);
  return res || {};
}

async function dispatchInputWithBypass(tabId, method, params) {
  try {
    await callOverlay(tabId, "setInputBypass", [true], { noRetry: true });
    return await sendDebuggerCommand(tabId, method, params);
  } finally {
    await callOverlay(tabId, "setInputBypass", [false], { noRetry: true });
  }
}

async function handleScreenshotWithOverlay(tabId, params) {
  if (!isTakeoverVisualActive(tabId)) {
    const res = await sendDebuggerCommand(tabId, "Page.captureScreenshot", params || {});
    return res || {};
  }
  // Temporarily hide overlay so vision screenshots stay 100% clean and unobstructed.
  try {
    await callOverlay(tabId, "setScreenshotHidden", [true]);
    const res = await sendDebuggerCommand(tabId, "Page.captureScreenshot", params || {});
    return res || {};
  } finally {
    await callOverlay(tabId, "setScreenshotHidden", [false], { noRetry: true });
  }
}

async function runVisualPreviewOnActiveTab() {
  const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
  const tab = tabs && tabs[0];
  if (!tab || typeof tab.id !== "number") {
    return { ok: false, error: "未找到当前活动标签页" };
  }
  const url = tab.url || tab.pendingUrl || "";
  if (isRestrictedUrl(url)) {
    return { ok: false, error: "无法在浏览器内置页面预览，请切换到普通网页标签页" };
  }

  const tabId = tab.id;
  const alreadyManagedByTuka = attachedTabs.has(tabId);
  if (!available(tabId) || isPageHandoverActive(tabId) || unconfirmedDetachTabs.has(tabId)) {
    return { ok: false, error: "当前标签页正在由 Agent 使用，请切换到其他标签页预览" };
  }

  if (previews.has(tabId)) return { ok: false, error: "当前标签页正在预览" };
  if (alreadyManagedByTuka) {
    const ok = await callOverlay(tabId, "runDemo", [], { allowWhenDisabled: true, preview: true });
    return ok ? { ok: true } : { ok: false, error: "无法在当前页面注入虚拟鼠标覆盖层" };
  }

  // Publish the reservation before the first await. Both the timer and the
  // next real owner join the same cleanup, even while detach is awaiting confirmation.
  let timer, stopping;
  const preview = {
    stop() {
      if (!stopping) {
        stopping = stopPreview().catch(err => {
          stopping = null;
          timer = setTimeout(cleanup, RECONNECT_MAX_MS);
          throw err;
        });
      }
      return stopping;
    },
  };
  previews.set(tabId, preview);
  const ready = (async () => {
    await chrome.debugger.attach({ tabId }, "1.3");
    demoAttachedTabs.add(tabId);
    return callOverlay(tabId, "runDemo", [], { allowWhenDisabled: true, preview: true });
  })();
  async function stopPreview() {
    clearTimeout(timer);
    await ready.catch(() => {});
    if (demoAttachedTabs.has(tabId)) {
      await destroyOverlayOnTab(tabId, true);
      try {
        await chrome.debugger.detach({ tabId });
      } catch (err) {
        const targets = await chrome.debugger.getTargets();
        if (targets.some(t => t.tabId === tabId && t.attached)) throw err;
      }
      demoAttachedTabs.delete(tabId);
      clearTabOverlayTracking(tabId);
    }
    previews.delete(tabId);
  }
  function cleanup() {
    void preview.stop().catch(() => {});
  }
  let ok;
  try {
    ok = await ready;
  } catch (err) {
    cleanup();
    return { ok: false, error: String(err && err.message ? err.message : err) };
  }
  if (!stopping) timer = setTimeout(cleanup, DEMO_DURATION_MS);

  return ok ? { ok: true } : { ok: false, error: "无法在当前页面注入虚拟鼠标覆盖层" };
}

async function createTargetTab(url) {
  try {
    return await chrome.tabs.create({ url, active: false });
  } catch (err) {
    if (!chrome.windows || typeof chrome.windows.create !== "function" ||
        !/no current window/i.test(err?.message || String(err))) {
      throw err;
    }
    const win = await chrome.windows.create({ url, focused: false });
    let tab = win?.tabs?.[0];
    if (!tab && typeof win?.id === "number") {
      const tabs = await chrome.tabs.query({ windowId: win.id });
      tab = tabs?.[0];
    }
    if (!tab) {
      throw err;
    }
    return tab;
  }
}

async function handleBrowserLevelCommand(method, params) {
  const target = parseTabId(params?.targetId);
  if (target !== null && !available(target)) throw new Error("标签页正在由其他浏览器任务使用");
  switch (method) {
    case "Browser.getVersion":
      return {
        protocolVersion: "1.3",
        product: `${detectBrowserKind() === "edge" ? "Microsoft Edge" : "Google Chrome"} (Tuka Bridge)`,
        revision: `tuka-bridge-${EXTENSION_VERSION}`,
        userAgent: navigator.userAgent || "",
        jsVersion: "",
      };

    case "Target.setDiscoverTargets":
      return enqueueLifecycle(async () => {
        discoverTargets = Boolean(params && params.discover);
        return {};
      });

    case "Target.getTargets": {
      await lifecycleChain;
      // The CLI registers every discovered target, then registers the pin
      // returned by createTarget. Never advertise the pin twice.
      if (pendingPin && reservedTab === null) {
        const previous = await handlePrepareTabGroup(activeTabGroup);
        if (previous.found) reservedTab = parseTabId(previous.targetId);
      }
      const tabs = await chrome.tabs.query({});
      recentTabSnapshots.clear();
      const targetInfos = [];
      for (const tab of tabs) {
        if (typeof tab.id !== "number" || tab.id === reservedTab || !available(tab.id)) {
          continue;
        }
        const url = tab.url || tab.pendingUrl || "";
        if (isRestrictedUrl(url)) {
          continue;
        }
        cacheTabSnapshot(tab);
        targetInfos.push(tabToTargetInfo(tab));
      }
      // With no visible pages the CLI requests a startup page before the pin.
      needsBootstrap = pendingPin && !targetInfos.length && bootstrapTab === null;
      return { targetInfos };
    }

    case "Target.getTargetInfo": {
      const tabId = parseTabId(params && params.targetId);
      if (tabId === null) {
        throw new Error(`Unknown targetId: ${params && params.targetId}`);
      }
      const tab = await chrome.tabs.get(tabId);
      if (!available(tabId)) throw new Error("标签页控制权已变更");
      return { targetInfo: tabToTargetInfo(tab) };
    }

    case "Target.createTarget": {
      const rawUrl = params && typeof params.url === "string" ? params.url.trim() : "";
      const url = rawUrl && !isRestrictedUrl(rawUrl) ? rawUrl : "about:blank";
      const bootstrap = needsBootstrap && isBlankUrl(url);
      needsBootstrap = false;
      if (pendingPin && !bootstrap) {
        pendingPin = false;
        const pin = reservedTab;
        reservedTab = null;
        if (pin !== null && isBlankUrl(url) && tabOwners.get(pin) === runID) {
          return { targetId: targetIdForTab(pin) };
        }
      }
      const tab = await createTargetTab(url);
      if (typeof tab.id === "number") {
        claim(tab.id);
        recentlyCreatedTabs.add(tab.id);
        bridgeCreatedTabs.add(tab.id);
        cacheTabSnapshot(tab);
        setTimeout(() => recentlyCreatedTabs.delete(tab.id), 2000);
        if (bootstrap) bootstrapTab = tab.id;
        else await ensureTabInGroup(tab);
      }
      const info = tabToTargetInfo(tab);
      if (discoverTargets) {
        sendJSON({ method: "Target.targetCreated", params: { targetInfo: info } });
      }
      return { targetId: info.targetId };
    }

    case "Target.closeTarget": {
      const tabId = parseTabId(params && params.targetId);
      if (tabId === null) {
        return { success: false };
      }
      return enqueueLifecycle(async () => {
        claim(tabId);
        const sessions = tabToSessions.get(tabId);
        if (sessions) {
          for (const sid of sessions) {
            sessionToTab.delete(sid);
          }
          tabToSessions.delete(tabId);
        }
        if (activeTakeoverTabId === tabId) {
          activeTakeoverTabId = null;
        }
        recentTabSnapshots.delete(tabId);
        pendingTabEnables.delete(tabId);
        pendingTabEnableFlushes.delete(tabId);
        if (attachedTabs.has(tabId)) {
          await detachDebugger(tabId, true);
        }
        try {
          await chrome.tabs.remove(tabId);
          return { success: true };
        } catch (_) {
          return { success: false };
        }
      });
    }

    case "Target.activateTarget": {
      const tabId = parseTabId(params && params.targetId);
      if (tabId === null) {
        throw new Error(`Unknown targetId: ${params && params.targetId}`);
      }
      claim(tabId);
      await chrome.tabs.update(tabId, { active: true });
      if (attachedTabs.has(tabId)) {
        setActiveTakeoverTab(tabId);
      }
      return {};
    }

    case "Target.attachToTarget": {
      const tabId = parseTabId(params && params.targetId);
      if (tabId === null) {
        throw new Error(`Unknown targetId: ${params && params.targetId}`);
      }
      return enqueueLifecycle(async () => {
        if (!controlAllowed) {
          throw new Error("浏览器控制权限已撤销");
        }
        const gen = clientGeneration;
        const tab = getFreshTabSnapshot(tabId) || (await chrome.tabs.get(tabId));
        if (isRestrictedUrl(tab.url || tab.pendingUrl || "")) {
          throw new Error(`Cannot attach to restricted browser URL: ${tab.url}`);
        }
        if (!available(tabId)) throw new Error("标签页控制权已变更");
        if (gen !== clientGeneration) {
          throw new Error("Client session reset during Target.attachToTarget");
        }
        const sessionId = `tuka-s-${++sessionSeq}`;
        sessionToTab.set(sessionId, tabId);
        let set = tabToSessions.get(tabId);
        if (!set) {
          set = new Set();
          tabToSessions.set(tabId, set);
        }
        set.add(sessionId);

        sendJSON({
          method: "Target.attachedToTarget",
          params: {
            sessionId,
            targetInfo: tabToTargetInfo(tab),
            waitingForDebugger: false,
          },
        });
        return { sessionId };
      });
    }

    case "Target.detachFromTarget": {
      return enqueueLifecycle(async () => {
        const sid = params && params.sessionId;
        let tabId = sid ? sessionToTab.get(sid) : null;
        if (tabId == null && params && params.targetId) {
          tabId = parseTabId(params.targetId);
        }
        if (sid) {
          sessionToTab.delete(sid);
        }
        if (tabId != null) {
          const set = tabToSessions.get(tabId);
          if (set) {
            if (sid) {
              set.delete(sid);
            } else {
              for (const s of set) {
                sessionToTab.delete(s);
              }
              set.clear();
            }
            if (set.size === 0) {
              tabToSessions.delete(tabId);
              pendingTabEnables.delete(tabId);
              pendingTabEnableFlushes.delete(tabId);
              if (activeTakeoverTabId === tabId) {
                activeTakeoverTabId = null;
              }
              if (attachedTabs.has(tabId)) {
                await detachDebugger(tabId, false);
              }
            }
          }
        }
        return {};
      });
    }

    case "Target.setAutoAttach":
    case "Target.disposeBrowserContext":
      return {};

    default:
      throw new Error(`Unsupported browser-level CDP method in bridge: ${method}`);
  }
}

async function handleSessionCommand(sessionId, method, params) {
  await lifecycleChain;
  const tabId = sessionToTab.get(sessionId);
  if (typeof tabId !== "number" || !available(tabId)) {
    throw new Error(`Unknown or detached sessionId: ${sessionId}`);
  }

  // Never forward Target.setAutoAttach (especially waitForDebuggerOnStart:true)
  // to chrome.debugger: Chromium pauses child targets / cross-process frames
  // waiting for a child sessionId that this bridge does not track, which hangs
  // Page.navigate and Runtime.evaluate until timeout.
  if (method === "Target.setAutoAttach") {
    return {};
  }

  // Defer chrome.debugger.attach until the tab receives a real operation.
  // Connection probes and domain *.enable calls on untouched user tabs are
  // handled in memory (with *.enable replayed on first real operation).
  if (!attachedTabs.has(tabId) && !pendingAttaches.has(tabId)) {
    if (!controlAllowed) {
      throw new Error("浏览器控制权限已撤销");
    }
    if (isLivenessProbeEval(method, params)) {
      return { result: { type: "number", value: 1, description: "1" } };
    }
    const domainToggle = /^([A-Za-z]+)\.(enable|disable)$/.exec(method);
    if (domainToggle) {
      const domain = domainToggle[1];
      const action = domainToggle[2];
      if (action === "enable") {
        let queued = pendingTabEnables.get(tabId);
        if (!queued) {
          queued = new Map();
          pendingTabEnables.set(tabId, queued);
        }
        queued.set(method, params || {});
      } else {
        const queued = pendingTabEnables.get(tabId);
        if (queued) {
          queued.delete(`${domain}.enable`);
          if (queued.size === 0) {
            pendingTabEnables.delete(tabId);
          }
        }
      }
      return {};
    }
    if (
      method === "Runtime.runIfWaitingForDebugger" ||
      method === "Runtime.releaseObject" ||
      method === "Runtime.releaseObjectGroup"
    ) {
      return {};
    }
  }

  await ensureDebuggerAttached(tabId);
  await flushPendingTabEnables(tabId);
  if (isTabOperationCommand(method, params)) {
    setActiveTakeoverTab(tabId);
  }

  if (method === "Runtime.runIfWaitingForDebugger") {
    try {
      const res = await sendDebuggerCommand(tabId, method, params || {}, 5000);
      return res || {};
    } catch (_) {
      return {};
    }
  }

  if (method === "Page.bringToFront") {
    if (!controlAllowed) {
      throw new Error("用户已接管，浏览器控制权限已撤销");
    }
    // Native CDP Page.bringToFront calls BrowserWindow::Activate(), which steals
    // OS window focus and switches macOS Spaces/displays when the browser lives on
    // another screen. Switch the active tab inside its existing window instead.
    await chrome.tabs.update(tabId, { active: true });
    return {};
  }

  if (method === "Input.dispatchMouseEvent") {
    return enqueueTabInput(tabId, () => handleMouseEventWithOverlay(tabId, params));
  }

  if (method === "Input.dispatchTouchEvent") {
    return enqueueTabInput(tabId, () => handleTouchEventWithOverlay(tabId, params));
  }

  if (method === "Input.insertText" || method === "Input.dispatchKeyEvent") {
    return enqueueTabInput(tabId, () => handleTypingWithOverlay(tabId, method, params));
  }

  if (method === "Page.captureScreenshot") {
    return enqueueTabInput(tabId, () => handleScreenshotWithOverlay(tabId, params));
  }

  if (method === "Page.navigate" || method === "Page.reload") {
    if (virtualCursorEnabled) {
      callOverlay(tabId, "navigate", [], { noRetry: true });
    }
    const res = await sendDebuggerCommand(tabId, method, params || {});
    invalidateTabOverlayContext(tabId);
    return res || {};
  }

  const res = await sendDebuggerCommand(tabId, method, params || {});
  return res || {};
}

async function dispatchRelayMessage(raw) {
  let msg;
  try {
    msg = JSON.parse(raw);
  } catch (_) {
    return;
  }

  if (!runID && msg.type === "open_run" && /^[0-9a-f]{48}$/.test(msg.id)) {
    if (!bridges.has(msg.id)) {
      const bridge = createBridge(msg.id, msg.group, ws.url);
      bridges.set(msg.id, bridge);
      await bridge.connectRelay();
    }
    return;
  }
  if (msg.type === "close_run" && (!runID || msg.id === runID)) {
    const bridge = bridges.get(msg.id);
    bridges.delete(msg.id);
    if (bridge) await bridge.dispose();
    return;
  }
  if (msg.type === "pong") {
    return;
  }
  if (msg.type === "ping") {
    const pong = { type: "pong" };
    if (msg.id !== undefined) {
      pong.id = msg.id;
    }
    sendJSON(pong);
    return;
  }
  if (msg.type === "control_lease") {
    const socket = ws;
    let error;
    try {
      await changeControlLease(Boolean(msg.allow), msg.id, {
        recovery: Boolean(msg.recovery),
        previousLeaseId: typeof msg.previousLeaseId === "string" ? msg.previousLeaseId : "",
      });
    } catch (err) {
      error = String(err.message || err);
    }
    if (ws === socket) sendJSON({ type: "control_result", id: msg.id, error });
    return;
  }
  if (msg.type === "client_disconnected") {
    // Synchronously invalidate the previous CDP client generation so commands
    // already waiting behind lifecycleChain cannot execute after a reset.
    clientGeneration++;
    await enqueueLifecycle(() => detachAllTabsLocked([], { bumpGeneration: false }));
    return;
  }
  if (msg.type === "takeover_state") {
    await enqueueLifecycle(() => setTakeoverActiveLocked(Boolean(msg.active)));
    return;
  }
  if (msg.type === "action_note") {
    const socket = ws;
    const leaseId = activeControlLease;
    await enqueueLifecycle(() => handleActionNote(msg, socket, leaseId));
    return;
  }
  if (msg.type === "tab_group_context") {
    activeTabGroup = normalizeTabGroupSpec(msg);
    return;
  }
  if (msg.type === "prepare_tab_group") {
    pendingPin = false;
    reservedTab = null;
    needsBootstrap = false;
    const reqId = typeof msg.id === "string" ? msg.id : "";
    try {
      if (bootstrapTab !== null) {
        const id = bootstrapTab;
        bootstrapTab = null;
        const tab = await chrome.tabs.get(id).catch(() => null);
        // Never close a user tab or a startup page that has since been used.
        if (tab && !tab.active && !tab.pinned && tab.url === "about:blank" &&
            isBlankUrl(tab.pendingUrl) && bridgeCreatedTabs.has(id) && tabOwners.get(id) === runID &&
            controlAllowed && !disposed && !attachedTabs.has(id)) {
          await chrome.tabs.remove(id);
        }
      }
      const res = await handlePrepareTabGroup(msg);
      if (reqId) {
        sendJSON({ type: "tab_group_result", id: reqId, ...res });
      }
    } catch (err) {
      if (reqId) {
        sendJSON({
          type: "tab_group_result",
          id: reqId,
          found: false,
          error: String(err && err.message ? err.message : err),
        });
      }
    }
    return;
  }
  if (msg.type === "reload_extension") {
    await enqueueLifecycle(() => detachAllTabsLocked());
    try {
      chrome.runtime.reload();
    } catch (_) {}
    return;
  }
  if (typeof msg.method !== "string") {
    return;
  }

  if (!controlAllowed) {
    sendJSON({id:msg.id,sessionId:msg.sessionId,error:{code:-32000,message:"浏览器控制权限已撤销"}});
    return;
  }
  const id = msg.id;
  const generation = clientGeneration;
  const socket = ws;
  let completeControl;
  const controlTask = new Promise(resolve => { completeControl = resolve; });
  controlOperations.add(controlTask);
  try {
    // Wait for any queued takeover_state / action_note lifecycle updates to apply
    // before dispatching stateful CDP commands (including Target.createTarget).
    // Stateless Browser.getVersion probes need not stall behind lifecycle work.
    if (msg.method !== "Browser.getVersion") {
      await lifecycleChain;
    }
    if (generation !== clientGeneration || ws !== socket) {
      // The originating CDP client was already disconnected/replaced; drop the
      // reply silently so it cannot collide with a replacement client's request ID.
      return;
    }
    if (!controlAllowed) {
      if (id !== undefined) {
        const resp = {
          id,
          error: { code: -32000, message: "浏览器控制权限已撤销" },
        };
        if (msg.sessionId) resp.sessionId = msg.sessionId;
        sendJSON(resp);
      }
      return;
    }
    let result;
    if (msg.sessionId) {
      result = await handleSessionCommand(msg.sessionId, msg.method, msg.params);
    } else {
      result = await handleBrowserLevelCommand(msg.method, msg.params);
    }
    if (generation !== clientGeneration || ws !== socket) {
      return;
    }
    if (id !== undefined) {
      const resp = { id, result: result || {} };
      if (msg.sessionId) {
        resp.sessionId = msg.sessionId;
      }
      sendJSON(resp);
    }
  } catch (err) {
    if (generation !== clientGeneration || ws !== socket) {
      return;
    }
    if (id !== undefined) {
      const resp = {
        id,
        error: {
          code: -32000,
          message: String(err && err.message ? err.message : err),
        },
      };
      if (msg.sessionId) {
        resp.sessionId = msg.sessionId;
      }
      sendJSON(resp);
    }
  } finally {
    controlOperations.delete(controlTask); completeControl();
  }
}

// Include setup operations in the drain barrier, not only CDP input commands.
async function handleRelayMessage(raw) {
  let msg; try { msg=JSON.parse(raw); } catch (_) {return;}
  const tracked = typeof msg.method === "string" || msg.type === "prepare_tab_group" || (msg.type === "takeover_state" && msg.active) || msg.type === "action_note";
  if (!tracked) return dispatchRelayMessage(raw);
  if (!controlAllowed) {
    if (msg.type === "prepare_tab_group") sendJSON({type:"tab_group_result",id:msg.id,error:"控制权限已撤销"});
    else if (msg.type === "action_note") return;
    else sendJSON({id:msg.id,sessionId:msg.sessionId,error:{code:-32000,message:"控制权限已撤销"}});
    return;
  }
  const pending=dispatchRelayMessage(raw);
  controlOperations.add(pending);
  try { await pending; } finally { controlOperations.delete(pending); }
}

async function connectRelay() {
  if (disposed) return;
  if (ws) {
    if (ws.readyState === WebSocket.OPEN) {
      if (lastInboundAt > 0 && Date.now() - lastInboundAt > HEARTBEAT_INTERVAL_MS + HEARTBEAT_TIMEOUT_MS) {
        dropStaleSocket(ws, "Relay connection became unresponsive");
      } else {
        return;
      }
    } else if (ws.readyState === WebSocket.CONNECTING) {
      if (wsConnectingSince > 0 && Date.now() - wsConnectingSince > CONNECT_TIMEOUT_MS) {
        dropStaleSocket(ws, "Relay handshake timed out");
      } else {
        return;
      }
    }
  }
  const cfg = runID ? { relayUrl: relayURL, token: runID } : await loadRelayConfig();
  if (disposed) return;
  if (!cfg.token) {
    connected = false;
    lastError = "Missing relay token (ensure Tuka has started at least once)";
    updateBadge();
    scheduleReconnect();
    return;
  }

  let url;
  try {
    const parsed = new URL(cfg.relayUrl);
    parsed.searchParams.set("token", cfg.token);
    url = parsed.toString();
  } catch (err) {
    connected = false;
    lastError = `Invalid relay URL: ${err}`;
    updateBadge();
    return;
  }

  try {
    const socket = new WebSocket(url);
    ws = socket;
    wsConnectingSince = Date.now();
    clearConnectTimer();
    connectTimer = setTimeout(() => {
      connectTimer = null;
      if (ws === socket && socket.readyState === WebSocket.CONNECTING) {
        dropStaleSocket(socket, "Relay connection attempt timed out");
      }
    }, CONNECT_TIMEOUT_MS);

    socket.addEventListener("open", () => {
      if (ws !== socket) {
        try {
          socket.close();
        } catch (_) {}
        return;
      }
      clearConnectTimer();
      wsConnectingSince = 0;
      connected = true;
      disconnectedSince = 0;
      lastError = "";
      reconnectDelayMs = RECONNECT_MIN_MS;
      markInboundActivity();
      updateBadge();
      startHeartbeat(socket);
      sendJSON({
        type: "hello",
        browser: detectBrowserKind(),
        userAgent: navigator.userAgent || "",
        version: EXTENSION_VERSION,
        capabilities: ["server_ping", "takeover_state", "tab_groups", "named_tab_groups", "reload_extension", "control_leases", "control_lease_recovery", "action_note", "parallel_runs"],
      });
    });

    socket.addEventListener("message", (event) => {
      if (ws !== socket) {
        return;
      }
      markInboundActivity();
      if (typeof event.data === "string") {
        handleRelayMessage(event.data);
      }
    });

    socket.addEventListener("close", (event) => {
      if (ws === socket) {
        controlLeaseSeq++;
        controlAllowed = false;
        activeControlLease = "";
        takeoverActive = false;
        activeTakeoverTabId = null;
        activeActionNote = "";
        ws = null;
        wsConnectingSince = 0;
        connected = false;
        clearConnectTimer();
        stopHeartbeat();
        if (event.reason) {
          lastError = event.reason;
        }
        updateBadge();
        enqueueLifecycle(() => detachAllTabsLocked());
        scheduleReconnect();
      }
    });

    socket.addEventListener("error", () => {
      if (ws === socket) {
        lastError = "Unable to connect to local Tuka relay";
      }
    });
  } catch (err) {
    ws = null;
    wsConnectingSince = 0;
    connected = false;
    lastError = String(err);
    clearConnectTimer();
    updateBadge();
    scheduleReconnect();
  }
}

async function forceReconnect() {
  clearReconnectTimer();
  clearConnectTimer();
  stopHeartbeat();
  const prev = ws;
  controlLeaseSeq++;
  controlAllowed = false;
  activeControlLease = "";
  takeoverActive = false;
  activeTakeoverTabId = null;
  activeActionNote = "";
  ws = null;
  wsConnectingSince = 0;
  connected = false;
  lastError = "";
  reconnectDelayMs = RECONNECT_MIN_MS;
  updateBadge();
  if (prev) {
    try {
      prev.close();
    } catch (_) {}
  }
  await enqueueLifecycle(() => detachAllTabsLocked());
  await connectRelay();
}

listen(chrome.debugger.onEvent, (source, method, params) => {
  if (!source || typeof source.tabId !== "number") {
    return;
  }
  // Ignore child target/worker events that carry an untracked child sessionId.
  if (source.sessionId && !sessionToTab.has(source.sessionId)) {
    return;
  }
  const tabId = source.tabId;
  if (!available(tabId)) return;
  if (method === "Runtime.bindingCalled" && params?.name === HANDOVER_BINDING) {
    const activeLease = activeControlLease || workerLastLeaseId;
    const activeMatch =
      Boolean(activeLease) &&
      (isPageHandoverActive(tabId) || Boolean(workerLastLeaseId && attachedTabs.has(tabId))) &&
      params.executionContextId === tabOverlayState.get(tabId)?.handoverContextId;
    if (!source.sessionId && params.payload === "takeover" && activeMatch) {
      void handoverFromPage(tabId);
    }
    return;
  }

  // Keep takeover favicon & virtual cursor overlay in sync across top-level document navigations.
  if (attachedTabs.has(tabId)) {
    if (method === "Page.frameNavigated" && params && params.frame && !params.frame.parentId) {
      invalidateTabOverlayContext(tabId);
    } else if (
      isTakeoverVisualActive(tabId) &&
      (method === "Page.domContentEventFired" || method === "Page.loadEventFired")
    ) {
      ensureOverlayInjected(tabId, false);
    }
  }

  const sessions = tabToSessions.get(tabId);
  if (!sessions || sessions.size === 0) {
    return;
  }
  for (const sessionId of sessions) {
    sendJSON({
      method,
      params: params || {},
      sessionId,
    });
  }
});

listen(chrome.debugger.onDetach, (source) => {
  if (!source || typeof source.tabId !== "number") {
    return;
  }
  const tabId = source.tabId;
  if (!available(tabId)) return;
  if (activeTakeoverTabId === tabId) {
    activeTakeoverTabId = null;
  }
  attachedTabs.delete(tabId);
  demoAttachedTabs.delete(tabId);
  clearTabOverlayTracking(tabId);
  const sessions = tabToSessions.get(tabId);
  if (sessions) {
    for (const sessionId of sessions) {
      sessionToTab.delete(sessionId);
      sendJSON({
        method: "Target.detachedFromTarget",
        params: { sessionId, targetId: targetIdForTab(tabId) },
      });
    }
    tabToSessions.delete(tabId);
  }
});

listen(chrome.tabs.onCreated, (tab) => {
  if (!tab || typeof tab.id !== "number") {
    return;
  }
  if (runID && tab.openerTabId != null && tabOwners.get(tab.openerTabId) === runID && controlAllowed) {
    claim(tab.id);
  }
  if (runID && tabOwners.get(tab.id) !== runID) return;
  const createdByBridge = recentlyCreatedTabs.has(tab.id);
  if (!createdByBridge && typeof tab.openerTabId === "number" && isPageHandoverActive(tab.openerTabId)) {
    ensureChildTabInOpenerOrActiveGroup(tab);
  }
  if (!discoverTargets) {
    return;
  }
  if (createdByBridge) {
    recentlyCreatedTabs.delete(tab.id);
    return;
  }
  const url = tab.url || tab.pendingUrl || "";
  if (isRestrictedUrl(url)) {
    return;
  }
  sendJSON({
    method: "Target.targetCreated",
    params: { targetInfo: tabToTargetInfo(tab) },
  });
});

listen(chrome.tabs.onUpdated, (tabId, changeInfo, tab) => {
  if (!tab || typeof tab.id !== "number") {
    return;
  }
  if (!available(tabId) || reservedTab === tabId) return;
  recentTabSnapshots.delete(tabId);
  const url = tab.url || tab.pendingUrl || "";
  if (attachedTabs.has(tabId) && !isRestrictedUrl(url)) {
    if (changeInfo.status === "loading") {
      invalidateTabOverlayContext(tabId);
    } else if (changeInfo.status === "complete" && isTakeoverVisualActive(tabId)) {
      ensureOverlayInjected(tabId, false);
    }
  }

  if (!discoverTargets) {
    return;
  }
  if (!changeInfo.url && !changeInfo.title) {
    return;
  }
  if (isRestrictedUrl(url)) {
    return;
  }
  sendJSON({
    method: "Target.targetInfoChanged",
    params: { targetInfo: tabToTargetInfo(tab) },
  });
});

if (chrome.tabGroups && chrome.tabGroups.onRemoved) {
  listen(chrome.tabGroups.onRemoved, (group) => {
    if (!group || typeof group.id !== "number") {
      return;
    }
    deleteCachedGroupById(group.id);
  });
}

if (chrome.tabGroups && chrome.tabGroups.onUpdated) {
  listen(chrome.tabGroups.onUpdated, (group) => {
    if (!group || typeof group.id !== "number") {
      return;
    }
    for (const [key, gid] of namedTabGroups.entries()) {
      if (gid === group.id) {
        const wantKey =
          typeof group.windowId === "number" && typeof group.title === "string" && group.title
            ? tabGroupCacheKey(group.windowId, group.title)
            : "";
        if (key !== wantKey) {
          namedTabGroups.delete(key);
          if (wantKey) {
            namedTabGroups.set(wantKey, group.id);
          }
        }
      }
    }
  });
}

listen(chrome.tabs.onRemoved, (tabId) => {
  handedOverTabs.delete(tabId);
  if (tabOwners.get(tabId) === runID) tabOwners.delete(tabId);
  forgetTarget(tabId);
});

function forgetTarget(tabId) {
  if (reservedTab === tabId) reservedTab = null;
  if (bootstrapTab === tabId) bootstrapTab = null;
  pendingTabEnables.delete(tabId);
  pendingTabEnableFlushes.delete(tabId);
  bridgeCreatedTabs.delete(tabId);
  recentTabSnapshots.delete(tabId);
  if (activeTakeoverTabId === tabId) {
    activeTakeoverTabId = null;
  }
  attachedTabs.delete(tabId);
  demoAttachedTabs.delete(tabId);
  clearTabOverlayTracking(tabId);
  const sessions = tabToSessions.get(tabId);
  if (sessions) {
    for (const sessionId of sessions) {
      sessionToTab.delete(sessionId);
      sendJSON({
        method: "Target.detachedFromTarget",
        params: { sessionId, targetId: targetIdForTab(tabId) },
      });
    }
    tabToSessions.delete(tabId);
  }
  if (discoverTargets) {
    sendJSON({
      method: "Target.targetDestroyed",
      params: { targetId: targetIdForTab(tabId) },
    });
  }
}

async function dispose() {
  if (disposed) return;
  disposed = true;
  clearReconnectTimer();
  clearConnectTimer();
  stopHeartbeat();
  for (const [event, handler] of listeners) event.removeListener(handler);
  const socket = ws;
  ws = null;
  if (socket) socket.close();
  await retryRelease();
}

async function retryRelease() {
  try {
    await changeControlLease(false);
  } catch (err) {
    // Retain the original bridge and ownership while inputs or debugger
    // detaches are unconfirmed. A new owner must not race a late detach.
    console.warn("Failed to detach browser run, retrying", err);
    setTimeout(retryRelease, RECONNECT_MAX_MS);
  }
}

// Root-only listeners and startup.
if (runID) {
  return { connectRelay, dispose, forgetTarget, attachedTabs, group: activeTabGroup, refreshCursor };
}

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm && alarm.name === KEEPALIVE_ALARM) {
    if (ws && ws.readyState === WebSocket.OPEN) {
      sendHeartbeatPing(ws);
    } else {
      connectRelay();
    }
  }
});

chrome.runtime.onInstalled.addListener(() => {
  ensureKeepaliveAlarm();
  loadVirtualCursorPreference();
  connectRelay();
});

chrome.runtime.onStartup.addListener(() => {
  ensureKeepaliveAlarm();
  loadVirtualCursorPreference();
  connectRelay();
});

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (!msg || typeof msg !== "object") {
    return false;
  }
  if (msg.type === "getStatus") {
    Promise.all([loadRelayConfig(), loadVirtualCursorPreference()]).then(([cfg, cursorEnabled]) => {
      sendResponse({
        connected,
        lastError,
        relayUrl: cfg.relayUrl,
        hasToken: Boolean(cfg.token),
        attachedTabs: attachedTabs.size + [...bridges.values()].reduce((n, b) => n + b.attachedTabs.size, 0),
        virtualCursorEnabled: cursorEnabled,
        activeTabGroup: bridges.size ? [...bridges.values()].map(b => b.group.title).join("、") : activeTabGroup?.title || "",
      });
    });
    return true;
  }
  if (msg.type === "setVirtualCursor") {
    setVirtualCursorPreference(Boolean(msg.enabled)).then((enabled) => {
      sendResponse({ ok: true, virtualCursorEnabled: enabled });
    });
    return true;
  }
  if (msg.type === "previewVirtualCursor") {
    runVisualPreviewOnActiveTab().then((result) => {
      sendResponse(result);
    });
    return true;
  }
  if (msg.type === "reconnect") {
    forceReconnect().then(() => sendResponse({ ok: true }));
    return true;
  }
  return false;
});

// Connect immediately when service worker wakes.
ensureKeepaliveAlarm();
updateBadge();
loadVirtualCursorPreference().finally(() => {
  connectRelay();
});

}

createBridge("", null, null);
