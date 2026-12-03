// Tuka Browser Bridge (MV3 Service Worker)
// Connects to Tuka's loopback CDP WebSocket Relay and translates CDP commands
// to chrome.tabs + chrome.debugger APIs so Tuka can control the live browser
// without triggering Chromium/Edge M144+ "Allow remote debugging?" dialogs.

const DEFAULT_RELAY_URL = "ws://127.0.0.1:19222/extension";
const KEEPALIVE_ALARM = "tuka-relay-keepalive";
const HEARTBEAT_INTERVAL_MS = 20000;
const RECONNECT_MIN_MS = 1000;
const RECONNECT_MAX_MS = 5000;

let ws = null;
let connected = false;
let lastError = "";
let reconnectTimer = null;
let heartbeatTimer = null;
let reconnectDelayMs = RECONNECT_MIN_MS;
let discoverTargets = false;
let sessionSeq = 0;

// sessionId -> tabId
const sessionToTab = new Map();
// tabId -> Set<sessionId>
const tabToSessions = new Map();
// Set<tabId> currently attached via chrome.debugger
const attachedTabs = new Set();
// In-flight chrome.debugger.attach promises per tabId to avoid duplicate attach races
const pendingAttaches = new Map();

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
    attached: attachedTabs.has(tabId),
    canAccessOpener: false,
    browserContextId: "default",
  };
}

function updateBadge() {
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
    return;
  }
  try {
    ws.send(JSON.stringify(obj));
  } catch (err) {
    lastError = String(err);
  }
}

function stopHeartbeat() {
  if (heartbeatTimer !== null) {
    clearInterval(heartbeatTimer);
    heartbeatTimer = null;
  }
}

function startHeartbeat() {
  stopHeartbeat();
  heartbeatTimer = setInterval(() => {
    if (ws && ws.readyState === WebSocket.OPEN) {
      sendJSON({ type: "ping" });
    }
  }, HEARTBEAT_INTERVAL_MS);
}

function scheduleReconnect() {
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

async function detachAllTabs() {
  const tabs = Array.from(attachedTabs);
  sessionToTab.clear();
  tabToSessions.clear();
  attachedTabs.clear();
  for (const tabId of tabs) {
    try {
      await chrome.debugger.detach({ tabId });
    } catch (_) {
      // Tab may already be closed or detached.
    }
  }
}

async function ensureDebuggerAttached(tabId) {
  if (attachedTabs.has(tabId)) {
    return;
  }
  if (pendingAttaches.has(tabId)) {
    await pendingAttaches.get(tabId);
    return;
  }
  const promise = (async () => {
    try {
      await chrome.debugger.attach({ tabId }, "1.3");
      attachedTabs.add(tabId);
    } catch (err) {
      const msg = String(err && err.message ? err.message : err);
      if (msg.includes("Another debugger is already attached")) {
        attachedTabs.add(tabId);
      } else {
        throw err;
      }
    } finally {
      pendingAttaches.delete(tabId);
    }
  })();
  pendingAttaches.set(tabId, promise);
  await promise;
}

async function handleBrowserLevelCommand(method, params) {
  switch (method) {
    case "Browser.getVersion":
      return {
        protocolVersion: "1.3",
        product: `${detectBrowserKind() === "edge" ? "Microsoft Edge" : "Google Chrome"} (Tuka Bridge)`,
        revision: "tuka-bridge",
        userAgent: navigator.userAgent || "",
        jsVersion: "",
      };

    case "Target.setDiscoverTargets":
      discoverTargets = Boolean(params && params.discover);
      return {};

    case "Target.getTargets": {
      const tabs = await chrome.tabs.query({});
      const targetInfos = [];
      for (const tab of tabs) {
        if (typeof tab.id !== "number") {
          continue;
        }
        const url = tab.url || tab.pendingUrl || "";
        if (isRestrictedUrl(url)) {
          continue;
        }
        targetInfos.push(tabToTargetInfo(tab));
      }
      return { targetInfos };
    }

    case "Target.getTargetInfo": {
      const tabId = parseTabId(params && params.targetId);
      if (tabId === null) {
        throw new Error(`Unknown targetId: ${params && params.targetId}`);
      }
      const tab = await chrome.tabs.get(tabId);
      return { targetInfo: tabToTargetInfo(tab) };
    }

    case "Target.createTarget": {
      const rawUrl = params && typeof params.url === "string" ? params.url.trim() : "";
      const url = rawUrl && !isRestrictedUrl(rawUrl) ? rawUrl : "about:blank";
      const tab = await chrome.tabs.create({ url, active: false });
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
      const sessions = tabToSessions.get(tabId);
      if (sessions) {
        for (const sid of sessions) {
          sessionToTab.delete(sid);
        }
        tabToSessions.delete(tabId);
      }
      if (attachedTabs.has(tabId)) {
        attachedTabs.delete(tabId);
        try {
          await chrome.debugger.detach({ tabId });
        } catch (_) {}
      }
      try {
        await chrome.tabs.remove(tabId);
        return { success: true };
      } catch (_) {
        return { success: false };
      }
    }

    case "Target.activateTarget": {
      const tabId = parseTabId(params && params.targetId);
      if (tabId === null) {
        throw new Error(`Unknown targetId: ${params && params.targetId}`);
      }
      await chrome.tabs.update(tabId, { active: true });
      return {};
    }

    case "Target.attachToTarget": {
      const tabId = parseTabId(params && params.targetId);
      if (tabId === null) {
        throw new Error(`Unknown targetId: ${params && params.targetId}`);
      }
      const tab = await chrome.tabs.get(tabId);
      if (isRestrictedUrl(tab.url || tab.pendingUrl || "")) {
        throw new Error(`Cannot attach to restricted browser URL: ${tab.url}`);
      }
      await ensureDebuggerAttached(tabId);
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
    }

    case "Target.detachFromTarget": {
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
            if (attachedTabs.has(tabId)) {
              attachedTabs.delete(tabId);
              try {
                await chrome.debugger.detach({ tabId });
              } catch (_) {}
            }
          }
        }
      }
      return {};
    }

    case "Target.setAutoAttach":
    case "Target.disposeBrowserContext":
      return {};

    default:
      throw new Error(`Unsupported browser-level CDP method in bridge: ${method}`);
  }
}

async function handleSessionCommand(sessionId, method, params) {
  const tabId = sessionToTab.get(sessionId);
  if (typeof tabId !== "number") {
    throw new Error(`Unknown or detached sessionId: ${sessionId}`);
  }
  await ensureDebuggerAttached(tabId);

  if (method === "Target.setAutoAttach" || method === "Runtime.runIfWaitingForDebugger") {
    try {
      const res = await chrome.debugger.sendCommand({ tabId }, method, params || {});
      return res || {};
    } catch (_) {
      return {};
    }
  }

  const res = await chrome.debugger.sendCommand({ tabId }, method, params || {});
  return res || {};
}

async function handleRelayMessage(raw) {
  let msg;
  try {
    msg = JSON.parse(raw);
  } catch (_) {
    return;
  }

  if (msg.type === "pong") {
    return;
  }
  if (msg.type === "client_disconnected") {
    discoverTargets = false;
    await detachAllTabs();
    return;
  }
  if (typeof msg.method !== "string") {
    return;
  }

  const id = msg.id;
  try {
    let result;
    if (msg.sessionId) {
      result = await handleSessionCommand(msg.sessionId, msg.method, msg.params);
    } else {
      result = await handleBrowserLevelCommand(msg.method, msg.params);
    }
    if (id !== undefined) {
      const resp = { id, result: result || {} };
      if (msg.sessionId) {
        resp.sessionId = msg.sessionId;
      }
      sendJSON(resp);
    }
  } catch (err) {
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
  }
}

async function connectRelay() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
    return;
  }
  const cfg = await loadRelayConfig();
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

    socket.addEventListener("open", () => {
      if (ws !== socket) {
        socket.close();
        return;
      }
      connected = true;
      lastError = "";
      reconnectDelayMs = RECONNECT_MIN_MS;
      updateBadge();
      startHeartbeat();
      sendJSON({
        type: "hello",
        browser: detectBrowserKind(),
        userAgent: navigator.userAgent || "",
        version: "0.1.0",
      });
    });

    socket.addEventListener("message", (event) => {
      if (typeof event.data === "string") {
        handleRelayMessage(event.data);
      }
    });

    socket.addEventListener("close", (event) => {
      if (ws === socket) {
        ws = null;
        connected = false;
        stopHeartbeat();
        if (event.reason) {
          lastError = event.reason;
        }
        updateBadge();
        detachAllTabs();
        scheduleReconnect();
      }
    });

    socket.addEventListener("error", () => {
      lastError = "Unable to connect to local Tuka relay";
    });
  } catch (err) {
    connected = false;
    lastError = String(err);
    updateBadge();
    scheduleReconnect();
  }
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  if (!source || typeof source.tabId !== "number") {
    return;
  }
  const sessions = tabToSessions.get(source.tabId);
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

chrome.debugger.onDetach.addListener((source) => {
  if (!source || typeof source.tabId !== "number") {
    return;
  }
  const tabId = source.tabId;
  attachedTabs.delete(tabId);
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

chrome.tabs.onCreated.addListener((tab) => {
  if (!discoverTargets || typeof tab.id !== "number") {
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

chrome.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
  if (!discoverTargets || !tab || typeof tab.id !== "number") {
    return;
  }
  if (!changeInfo.url && !changeInfo.title) {
    return;
  }
  const url = tab.url || tab.pendingUrl || "";
  if (isRestrictedUrl(url)) {
    return;
  }
  sendJSON({
    method: "Target.targetInfoChanged",
    params: { targetInfo: tabToTargetInfo(tab) },
  });
});

chrome.tabs.onRemoved.addListener((tabId) => {
  attachedTabs.delete(tabId);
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
});

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm && alarm.name === KEEPALIVE_ALARM) {
    connectRelay();
  }
});

chrome.runtime.onInstalled.addListener(() => {
  chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
  connectRelay();
});

chrome.runtime.onStartup.addListener(() => {
  chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
  connectRelay();
});

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (!msg || typeof msg !== "object") {
    return false;
  }
  if (msg.type === "getStatus") {
    loadRelayConfig().then((cfg) => {
      sendResponse({
        connected,
        lastError,
        relayUrl: cfg.relayUrl,
        hasToken: Boolean(cfg.token),
        attachedTabs: attachedTabs.size,
      });
    });
    return true;
  }
  if (msg.type === "reconnect") {
    if (ws) {
      try {
        ws.close();
      } catch (_) {}
      ws = null;
    }
    connected = false;
    reconnectDelayMs = RECONNECT_MIN_MS;
    connectRelay().then(() => sendResponse({ ok: true }));
    return true;
  }
  return false;
});

// Connect immediately when service worker wakes.
chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
updateBadge();
connectRelay();
