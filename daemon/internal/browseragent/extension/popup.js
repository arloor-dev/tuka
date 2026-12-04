const takeover = document.getElementById("takeover");
const hint = document.getElementById("hint");
const error = document.getElementById("err");
let confirmingTakeover = false;
let hasActiveControl = false;
const delay = (ms) => new Promise(resolve => setTimeout(resolve, ms));

async function refresh() {
  try {
    const res = await chrome.runtime.sendMessage({ type: "getStatus" });
    const statusEl = document.getElementById("status");
    const tabsEl = document.getElementById("tabs");
    const tabGroupEl = document.getElementById("tab-group");
    const relayEl = document.getElementById("relay");
    const errEl = document.getElementById("err");
    const toggleEl = document.getElementById("virtual-cursor-toggle");

    if (res && res.connected) {
      statusEl.textContent = "已连接 Tuka";
      statusEl.className = "pill on";
    } else {
      statusEl.textContent = "未连接";
      statusEl.className = "pill off";
    }
    tabsEl.textContent = String((res && res.attachedTabs) || 0);
    if (tabGroupEl) {
      tabGroupEl.textContent = (res && res.activeTabGroup) ? res.activeTabGroup : "-";
    }
    relayEl.textContent = `Relay: ${(res && res.relayUrl) || "-"}`;
    if (res && !res.connected && res.lastError && !confirmingTakeover) {
      errEl.textContent = res.lastError;
    }
    hasActiveControl = res?.hasActiveControl ?? Boolean(res?.connected && res.controlAllowed
      && (res.takeoverActive || res.attachedTabs > 0));
    if (hasActiveControl && !confirmingTakeover && hint.textContent.startsWith("已交给你")) {
      hint.textContent = "";
    }
    takeover.disabled = confirmingTakeover || !hasActiveControl;
    if (toggleEl && res && typeof res.virtualCursorEnabled === "boolean") {
      toggleEl.checked = res.virtualCursorEnabled;
    }
    return res;
  } catch (e) {
    hasActiveControl = false;
    takeover.disabled = true;
    error.textContent = String(e);
  }
}

document.getElementById("virtual-cursor-toggle").addEventListener("change", async (e) => {
  const enabled = Boolean(e.target.checked);
  const errEl = document.getElementById("err");
  try {
    await chrome.runtime.sendMessage({ type: "setVirtualCursor", enabled });
    errEl.textContent = "";
  } catch (err) {
    errEl.textContent = String(err);
  }
});

document.getElementById("preview").addEventListener("click", async () => {
  const btn = document.getElementById("preview");
  const hintEl = document.getElementById("hint");
  const errEl = document.getElementById("err");
  btn.disabled = true;
  hintEl.textContent = "";
  errEl.textContent = "";
  try {
    const res = await chrome.runtime.sendMessage({ type: "previewVirtualCursor" });
    if (res && res.ok) {
      hintEl.textContent = "已在当前页面播放虚拟鼠标演示（无真实点击）。";
    } else {
      errEl.textContent = (res && res.error) || "无法预览虚拟鼠标";
    }
  } catch (err) {
    errEl.textContent = String(err);
  } finally {
    setTimeout(() => {
      btn.disabled = false;
    }, 800);
  }
});

document.getElementById("reconnect").addEventListener("click", async () => {
  await chrome.runtime.sendMessage({ type: "reconnect" });
  setTimeout(refresh, 400);
});

takeover.addEventListener("click", async () => {
  confirmingTakeover = true;
  takeover.disabled = true;
  error.textContent = "";
  hint.textContent = "正在停止浏览器操作…";
  try {
    const response = await chrome.runtime.sendMessage({ type: "humanTakeover" });
    if (!response?.ok) {
      throw new Error(response?.error || "无法向 Tuka 发送接管请求。");
    }
    const deadline = Date.now() + 12000;
    while (Date.now() < deadline) {
      await delay(350);
      const status = await refresh();
      if (status?.connected && status.controlRevocationConfirmed
          && !status.controlAllowed && !status.takeoverActive && status.attachedTabs === 0) {
        hint.textContent = "已交给你。可在 Tuka 中交回 Agent。";
        return;
      }
    }
    throw new Error("尚未确认浏览器操作停止，请在 Tuka 中检查接管状态。");
  } catch (err) {
    hint.textContent = "";
    error.textContent = err.message;
  } finally {
    confirmingTakeover = false;
    takeover.disabled = !hasActiveControl;
  }
});

refresh();
setInterval(() => { if (!confirmingTakeover) refresh(); }, 1000);
