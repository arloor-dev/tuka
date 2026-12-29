document.querySelector(".ver").textContent = "v" + chrome.runtime.getManifest().version;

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
    if (res && !res.connected && res.lastError) {
      errEl.textContent = res.lastError;
    }
    if (toggleEl && res && typeof res.virtualCursorEnabled === "boolean") {
      toggleEl.checked = res.virtualCursorEnabled;
    }
  } catch (e) {
    document.getElementById("err").textContent = String(e);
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

refresh();
setInterval(refresh, 1000);
