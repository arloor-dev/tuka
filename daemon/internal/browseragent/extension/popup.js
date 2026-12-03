async function refresh() {
  try {
    const res = await chrome.runtime.sendMessage({ type: "getStatus" });
    const statusEl = document.getElementById("status");
    const tabsEl = document.getElementById("tabs");
    const relayEl = document.getElementById("relay");
    const errEl = document.getElementById("err");

    if (res && res.connected) {
      statusEl.textContent = "已连接 Tuka";
      statusEl.className = "pill on";
    } else {
      statusEl.textContent = "未连接";
      statusEl.className = "pill off";
    }
    tabsEl.textContent = String((res && res.attachedTabs) || 0);
    relayEl.textContent = `Relay: ${(res && res.relayUrl) || "-"}`;
    errEl.textContent = (res && !res.connected && res.lastError) ? res.lastError : "";
  } catch (e) {
    document.getElementById("err").textContent = String(e);
  }
}

document.getElementById("reconnect").addEventListener("click", async () => {
  await chrome.runtime.sendMessage({ type: "reconnect" });
  setTimeout(refresh, 400);
});

refresh();
