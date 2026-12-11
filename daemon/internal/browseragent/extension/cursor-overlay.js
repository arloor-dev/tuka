// Tuka Browser Bridge - Virtual Cursor & Agent Control Visual Overlay
// Injected into attached tabs (isolated world) via chrome.debugger.
// The visuals are pointer-transparent. Only the handover button is hit-testable.
(() => {
  const HOST_ATTR = "data-tuka-cursor-overlay";
  const FAVICON_ATTR = "data-tuka-takeover-favicon";
  const FAVICON_RESTORE_ATTR = "data-tuka-restore-favicon";
  const ORIG_REL_ATTR = "data-tuka-orig-rel";
  const ORIG_FAVICON_ATTR = "data-tuka-orig-favicon";
  const SAVED_REL_VALUE = "tuka-saved-icon";
  const WATCHDOG_TTL_MS = 65000;
  const WATCHDOG_CHECK_MS = 10000;
  const IDLE_AFTER_MS = 4500;
  const LABEL_RESET_MS = 1400;
  const TYPING_MODE_MS = 1400;
  const MAX_ACTION_NOTE_CHARS = 64;
  const HIGHLIGHT_FADE_MS = 460;
  const INPUT_BYPASS_TTL_MS = 1500;
  const INPUT_EVENTS = [
    "pointerdown", "pointerup", "mousedown", "mouseup", "click", "dblclick", "auxclick", "contextmenu",
    "wheel", "touchstart", "touchmove", "touchend",
    "keydown", "keypress", "keyup", "beforeinput", "input",
  ];
  const INPUT_LISTENER_OPTIONS = { capture: true, passive: false };

  // Crisp 32x32 SVG favicon signifying active Tuka browser agent takeover:
  // Indigo-violet badge + white agent pointer cursor + emerald live status dot.
  const TAKEOVER_FAVICON_SVG =
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">' +
    '<defs><linearGradient id="bg" x1="2" y1="2" x2="30" y2="30" gradientUnits="userSpaceOnUse">' +
    '<stop offset="0%" stop-color="#4f46e5"/><stop offset="100%" stop-color="#7c3aed"/>' +
    '</linearGradient></defs>' +
    '<rect x="1.5" y="1.5" width="29" height="29" rx="8" fill="url(#bg)" stroke="#a5b4fc" stroke-opacity="0.7" stroke-width="1.5"/>' +
    '<path d="M9.6 7.8L22.6 15.1C23.4 15.55 23.25 16.75 22.35 16.95L16.55 18.25L13.95 23.55C13.55 24.35 12.35 24.22 12.1 23.35L8.45 9.15C8.22 8.32 8.9 7.4 9.6 7.8Z" fill="#ffffff" stroke="#312e81" stroke-width="0.9" stroke-linejoin="round"/>' +
    '<circle cx="25.5" cy="6.5" r="4.6" fill="#10b981" stroke="#ffffff" stroke-width="1.8"/>' +
    "</svg>";
  const TAKEOVER_FAVICON_URL =
    "data:image/svg+xml;charset=utf-8," + encodeURIComponent(TAKEOVER_FAVICON_SVG);

  // Reuse existing instance if still connected to the live document.
  const existing = globalThis.__tukaCursor;
  if (existing && typeof existing.isConnected === "function" && existing.isConnected()) {
    existing.ping();
    return true;
  }
  if (existing) existing.destroy(true);

  // Clean up any stale host node from an earlier context.
  try {
    document.querySelectorAll(`[${HOST_ATTR}]`).forEach((node) => node.remove());
  } catch (_) {}

  const rootTarget = document.documentElement || document.body;
  if (!rootTarget) {
    return false;
  }

  const host = document.createElement("div");
  host.setAttribute(HOST_ATTR, "1");
  host.setAttribute("aria-hidden", "true");
  host.style.cssText = [
    "all: initial",
    "position: fixed",
    "inset: 0",
    "width: 100vw",
    "height: 100vh",
    "pointer-events: none",
    "user-select: none",
    "-webkit-user-select: none",
    "z-index: 2147483647",
    "contain: layout style",
    "overflow: visible",
  ].join(" !important;") + " !important;";

  const shadow = host.attachShadow({ mode: "closed" });

  const style = document.createElement("style");
  style.textContent = `
    :host {
      all: initial;
      pointer-events: none;
      user-select: none;
    }

    *, *::before, *::after {
      box-sizing: border-box;
      pointer-events: none;
      user-select: none;
    }

    .tuka-root {
      position: fixed;
      inset: 0;
      width: 100vw;
      height: 100vh;
      overflow: hidden;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
      opacity: 1;
      transition: opacity 220ms ease;
    }

    .tuka-root.is-destroying {
      opacity: 0;
    }

    /* Subtle viewport control frame */
    .tuka-frame {
      position: fixed;
      inset: 0;
      border-radius: 0;
      box-shadow:
        inset 0 0 0 2px rgba(99, 102, 241, 0.52),
        inset 0 0 22px rgba(99, 102, 241, 0.16);
      opacity: 1;
      transition: opacity 360ms ease, box-shadow 360ms ease;
      animation: tuka-frame-breathe 2.8s ease-in-out infinite;
    }

    .tuka-root.is-idle .tuka-frame {
      animation: none;
      opacity: 0.45;
      box-shadow:
        inset 0 0 0 1.5px rgba(99, 102, 241, 0.34),
        inset 0 0 10px rgba(99, 102, 241, 0.08);
    }

    @keyframes tuka-frame-breathe {
      0%, 100% {
        box-shadow:
          inset 0 0 0 2px rgba(99, 102, 241, 0.46),
          inset 0 0 18px rgba(99, 102, 241, 0.14);
      }
      50% {
        box-shadow:
          inset 0 0 0 2.5px rgba(124, 58, 237, 0.72),
          inset 0 0 28px rgba(99, 102, 241, 0.24);
      }
    }

    /* Target element subtle highlight box */
    .tuka-highlight {
      position: fixed;
      left: 0;
      top: 0;
      width: 0;
      height: 0;
      border-radius: 6px;
      border: 1.5px solid rgba(99, 102, 241, 0.78);
      background: rgba(99, 102, 241, 0.09);
      box-shadow: 0 0 0 3px rgba(99, 102, 241, 0.14);
      opacity: 0;
      transform: scale(0.98);
      transition:
        opacity 180ms ease,
        transform 180ms cubic-bezier(0.22, 1, 0.36, 1),
        left 90ms ease,
        top 90ms ease,
        width 90ms ease,
        height 90ms ease;
    }

    .tuka-highlight.is-visible {
      opacity: 1;
      transform: scale(1);
    }

    /* Ripple container */
    .tuka-ripples {
      position: fixed;
      inset: 0;
      overflow: hidden;
    }

    .tuka-ripple {
      position: fixed;
      left: 0;
      top: 0;
      width: 16px;
      height: 16px;
      margin-left: -8px;
      margin-top: -8px;
      border-radius: 999px;
      border: 2px solid var(--tuka-ripple-color, rgba(99, 102, 241, 0.9));
      background: var(--tuka-ripple-bg, rgba(99, 102, 241, 0.18));
      transform: translate3d(var(--tx, 0px), var(--ty, 0px), 0) scale(0.35);
      opacity: 0.95;
      animation: tuka-ripple-expand 480ms cubic-bezier(0.16, 1, 0.3, 1) forwards;
    }

    .tuka-ripple.is-secondary {
      animation-delay: 95ms;
      animation-duration: 520ms;
    }

    @keyframes tuka-ripple-expand {
      0% {
        transform: translate3d(var(--tx, 0px), var(--ty, 0px), 0) scale(0.35);
        opacity: 0.95;
      }
      100% {
        transform: translate3d(var(--tx, 0px), var(--ty, 0px), 0) scale(2.9);
        opacity: 0;
      }
    }

    /* Virtual cursor assembly */
    .tuka-cursor {
      position: fixed;
      left: 0;
      top: 0;
      width: 0;
      height: 0;
      opacity: 0;
      will-change: transform, opacity;
      transition-property: transform, opacity;
      transition-duration: 180ms, 180ms;
      transition-timing-function: cubic-bezier(0.22, 1, 0.36, 1), ease;
    }

    .tuka-cursor.is-visible {
      opacity: 1;
    }

    .tuka-root.is-idle .tuka-cursor.is-visible {
      opacity: 0.68;
    }

    /* Soft ambient halo behind cursor tip */
    .tuka-halo {
      position: absolute;
      left: -14px;
      top: -14px;
      width: 28px;
      height: 28px;
      border-radius: 999px;
      background: radial-gradient(circle, rgba(99, 102, 241, 0.32) 0%, rgba(124, 58, 237, 0.08) 55%, rgba(124, 58, 237, 0) 75%);
      transform: scale(0.9);
      transition: transform 160ms ease, opacity 160ms ease;
    }

    .tuka-cursor.is-pressing .tuka-halo {
      transform: scale(1.35);
      opacity: 1;
    }

    /* Pointer SVG: tip anchored at exact (0, 0) */
    .tuka-pointer {
      position: absolute;
      left: -2px;
      top: -2px;
      width: 26px;
      height: 26px;
      transform-origin: 2px 2px;
      transform: scale(1);
      transition: transform 110ms cubic-bezier(0.22, 1, 0.36, 1);
      filter: drop-shadow(0 3px 6px rgba(15, 23, 42, 0.38));
    }

    .tuka-pointer-keyboard {
      display: none;
    }

    .tuka-cursor.is-typing .tuka-pointer {
      left: -13px;
      top: -13px;
      width: 26px;
      height: 26px;
      transform-origin: 13px 13px;
    }

    .tuka-cursor.is-typing .tuka-pointer-arrow {
      display: none;
    }

    .tuka-cursor.is-typing .tuka-pointer-keyboard {
      display: block;
    }

    .tuka-cursor.is-pressing .tuka-pointer {
      transform: scale(0.84);
    }

    /* Floating action pill beside cursor */
    .tuka-pill {
      position: absolute;
      left: 16px;
      top: 20px;
      display: inline-flex;
      align-items: center;
      gap: 6px;
      height: 24px;
      max-width: min(280px, calc(100vw - 36px));
      padding: 0 10px 0 8px;
      border-radius: 999px;
      background: rgba(15, 23, 42, 0.9);
      border: 1px solid rgba(129, 140, 248, 0.5);
      box-shadow:
        0 4px 14px rgba(15, 23, 42, 0.32),
        0 0 0 1px rgba(255, 255, 255, 0.06) inset;
      backdrop-filter: blur(8px);
      -webkit-backdrop-filter: blur(8px);
      color: #f8fafc;
      font-size: 11px;
      font-weight: 600;
      letter-spacing: 0.01em;
      line-height: 1;
      white-space: nowrap;
      transition: transform 140ms ease, background-color 160ms ease, border-color 160ms ease;
    }

    .tuka-cursor.is-typing .tuka-pill {
      left: 18px;
      top: -12px;
    }

    .tuka-cursor.is-typing.flip-top .tuka-pill {
      top: 16px;
    }

    .tuka-cursor.flip-x .tuka-pill {
      left: auto;
      right: 12px;
    }

    .tuka-cursor.is-typing.flip-x .tuka-pill {
      left: auto;
      right: 18px;
    }

    .tuka-cursor.flip-y .tuka-pill {
      top: -28px;
    }

    .tuka-cursor.is-typing.flip-y .tuka-pill {
      top: -32px;
    }

    .tuka-dot {
      width: 6px;
      height: 6px;
      border-radius: 999px;
      background: #818cf8;
      box-shadow: 0 0 8px rgba(129, 140, 248, 0.9);
      flex-shrink: 0;
      animation: tuka-dot-pulse 1.6s ease-in-out infinite;
    }

    .tuka-cursor.is-pressing .tuka-dot {
      background: #34d399;
      box-shadow: 0 0 8px rgba(52, 211, 153, 0.95);
    }

    @keyframes tuka-dot-pulse {
      0%, 100% { opacity: 1; transform: scale(1); }
      50% { opacity: 0.55; transform: scale(0.82); }
    }

    .tuka-label {
      color: #f8fafc;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      min-width: 0;
    }

    .tuka-root.is-cursor-hidden :is(.tuka-cursor, .tuka-ripples, .tuka-highlight) {
      display: none;
    }

    .tuka-handover {
      position: fixed;
      bottom: 10px;
      left: 50%;
      transform: translateX(-50%);
      display: flex;
      align-items: center;
      gap: 8px;
      padding: 4px 4px 4px 10px;
      border: 1px solid rgba(165, 180, 252, 0.45);
      border-radius: 999px;
      background: #17213a;
      box-shadow: 0 3px 14px rgba(15, 23, 42, 0.32);
      color: #f8fafc;
      font-size: 12px;
      white-space: nowrap;
    }

    .tuka-handover[hidden] {
      display: none;
    }

    .tuka-handover-button {
      pointer-events: auto;
      cursor: pointer;
      font: inherit;
      font-weight: 600;
      color: #eef2ff;
      padding: 5px 10px;
      border: 0;
      border-radius: 999px;
      background: #4338ca;
    }

    .tuka-handover-button:is(:hover, :focus-visible) {
      background: #4f46e5;
    }

    .tuka-handover-button:disabled {
      cursor: default;
    }

    .tuka-root.is-input-bypass .tuka-handover-button {
      pointer-events: none;
    }

    @media (prefers-reduced-motion: reduce) {
      .tuka-frame, .tuka-dot {
        animation: none !important;
      }
      .tuka-cursor {
        transition-duration: 40ms, 80ms !important;
      }
    }
  `;

  const root = document.createElement("div");
  root.className = "tuka-root";
  root.setAttribute("aria-hidden", "true");

  const frame = document.createElement("div");
  frame.className = "tuka-frame";

  const highlight = document.createElement("div");
  highlight.className = "tuka-highlight";

  const ripples = document.createElement("div");
  ripples.className = "tuka-ripples";

  const cursor = document.createElement("div");
  cursor.className = "tuka-cursor";

  const halo = document.createElement("div");
  halo.className = "tuka-halo";

  const pointerWrap = document.createElement("div");
  pointerWrap.className = "tuka-pointer";
  pointerWrap.innerHTML = `
    <svg class="tuka-pointer-arrow" width="26" height="26" viewBox="0 0 26 26" fill="none" xmlns="http://www.w3.org/2000/svg">
      <defs>
        <linearGradient id="tuka-cursor-grad" x1="2" y1="2" x2="20" y2="22" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stop-color="#4f46e5" />
          <stop offset="100%" stop-color="#7c3aed" />
        </linearGradient>
      </defs>
      <path
        d="M3.2 2.4L21.4 12.1C22.3 12.58 22.12 13.92 21.12 14.15L13.75 15.82L10.35 22.58C9.88 23.51 8.52 23.37 8.24 22.36L2.02 3.8C1.74 2.95 2.42 1.98 3.2 2.4Z"
        fill="url(#tuka-cursor-grad)"
        stroke="#ffffff"
        stroke-width="1.8"
        stroke-linejoin="round"
      />
    </svg>
    <svg class="tuka-pointer-keyboard" width="26" height="26" viewBox="0 0 26 26" fill="none" xmlns="http://www.w3.org/2000/svg">
      <circle cx="13" cy="13" r="11.5" fill="#ffffff" stroke="#4f46e5" stroke-width="2" />
      <rect x="6.5" y="9" width="13" height="8" rx="1.8" fill="#1e293b" />
      <rect x="8.2" y="10.7" width="1.6" height="1.4" rx="0.4" fill="#f8fafc" />
      <rect x="10.6" y="10.7" width="1.6" height="1.4" rx="0.4" fill="#f8fafc" />
      <rect x="13" y="10.7" width="1.6" height="1.4" rx="0.4" fill="#f8fafc" />
      <rect x="15.4" y="10.7" width="2.2" height="1.4" rx="0.4" fill="#f8fafc" />
      <rect x="8.2" y="13.2" width="2.2" height="1.4" rx="0.4" fill="#f8fafc" />
      <rect x="11.1" y="13.2" width="4.4" height="1.4" rx="0.4" fill="#a5b4fc" />
      <rect x="16.2" y="13.2" width="1.4" height="1.4" rx="0.4" fill="#f8fafc" />
    </svg>
  `;

  const pill = document.createElement("div");
  pill.className = "tuka-pill";
  const dot = document.createElement("span");
  dot.className = "tuka-dot";
  const labelEl = document.createElement("span");
  labelEl.className = "tuka-label";
  labelEl.textContent = "Tuka";
  pill.appendChild(dot);
  pill.appendChild(labelEl);

  cursor.appendChild(halo);
  cursor.appendChild(pointerWrap);
  cursor.appendChild(pill);

  root.appendChild(frame);
  root.appendChild(highlight);
  root.appendChild(ripples);
  root.appendChild(cursor);
  for (const visual of [frame, highlight, ripples, cursor]) {
    visual.setAttribute("aria-hidden", "true");
  }

  const handover = document.createElement("div");
  handover.className = "tuka-handover";
  handover.setAttribute("aria-hidden", "true");
  handover.hidden = true;
  const handoverDot = document.createElement("span");
  handoverDot.className = "tuka-dot";
  handoverDot.setAttribute("aria-hidden", "true");
  const handoverStatus = document.createElement("span");
  handoverStatus.textContent = "Agent 操作中";
  const handoverButton = document.createElement("button");
  handoverButton.className = "tuka-handover-button";
  handoverButton.type = "button";
  handoverButton.tabIndex = -1;
  handoverButton.setAttribute("aria-hidden", "true");
  handoverButton.textContent = "我要接管";
  handover.appendChild(handoverDot);
  handover.appendChild(handoverStatus);
  handover.appendChild(handoverButton);
  root.appendChild(handover);

  shadow.appendChild(style);
  shadow.appendChild(root);
  rootTarget.appendChild(host);

  let posX = Math.round((window.innerWidth || 1280) * 0.5);
  let posY = Math.round((window.innerHeight || 800) * 0.5);
  let hasPosition = false;
  let lastActivityAt = Date.now();
  let idleTimer = null;
  let labelTimer = null;
  let typingModeTimer = null;
  let highlightTimer = null;
  let actionNote = "";
  let transientLabel = "";
  let isTypingMode = false;
  let demoTimers = [];
  let destroyed = false;
  let inputShield = false;
  let inputBypass = false;
  let inputBypassTimer = null;
  let handoverPending = false;
  let handoverNudge = null;
  let faviconActive = false;
  let faviconObserver = null;
  let faviconRestoreTimer = null;

  function filterUserInput(event) {
    if (event.isTrusted !== true || inputBypass || event.composedPath().includes(host)) {
      // Closed shadow roots retarget the button to the host outside the shadow.
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    event.stopImmediatePropagation();
    if (!handoverNudge || handoverNudge.playState === "finished") {
      handoverNudge = handoverButton.animate(
        [{ backgroundColor: "#4338ca" }, { backgroundColor: "#6366f1", offset: 0.4 }, { backgroundColor: "#4338ca" }],
        { duration: 320, easing: "ease-out" }
      );
    }
  }

  function setInputShield(active) {
    active = Boolean(active) && !destroyed && !handoverPending;
    if (active !== inputShield) {
      for (const type of INPUT_EVENTS) {
        if (active) window.addEventListener(type, filterUserInput, INPUT_LISTENER_OPTIONS);
        else window.removeEventListener(type, filterUserInput, INPUT_LISTENER_OPTIONS);
      }
      inputShield = active;
    }
    handover.hidden = !active && !handoverPending;
    return true;
  }

  function setInputBypass(active) {
    clearTimeout(inputBypassTimer);
    inputBypass = Boolean(active);
    root.classList.toggle("is-input-bypass", inputBypass);
    if (inputBypass) {
      handoverButton.style.setProperty("pointer-events", "none", "important");
    } else {
      handoverButton.style.removeProperty("pointer-events");
    }
    inputBypassTimer = inputBypass ? setTimeout(() => setInputBypass(false), INPUT_BYPASS_TTL_MS) : null;
    return true;
  }

  handoverButton.addEventListener("mousedown", (event) => {
    if (event.isTrusted) {
      event.preventDefault();
    }
  });

  handoverButton.addEventListener("click", (event) => {
    if (!event.isTrusted || !inputShield || inputBypass || handoverPending) return;
    event.stopPropagation();
    handoverPending = true;
    setInputShield(false);
    setInputBypass(false);
    handoverButton.textContent = "正在接管…";
    handoverButton.disabled = true;
    globalThis.__tukaRequestHandover("takeover");
  });

  function isIconLinkElement(node) {
    if (!node || node.nodeType !== 1 || node.tagName !== "LINK") {
      return false;
    }
    if (node.hasAttribute(FAVICON_ATTR) || node.hasAttribute(FAVICON_RESTORE_ATTR)) {
      return false;
    }
    const rel = (node.getAttribute("rel") || "").trim().toLowerCase();
    if (!rel) {
      return false;
    }
    return rel.split(/\s+/).includes("icon");
  }

  function stashOriginalIconLinks() {
    let foundAny = false;
    try {
      const links = document.querySelectorAll("link[rel]");
      for (const link of links) {
        if (!isIconLinkElement(link)) {
          continue;
        }
        foundAny = true;
        if (!link.hasAttribute(ORIG_REL_ATTR)) {
          link.setAttribute(ORIG_REL_ATTR, link.getAttribute("rel") || "icon");
        }
        link.setAttribute("rel", SAVED_REL_VALUE);
      }
    } catch (_) {}
    return foundAny;
  }

  function ensureTakeoverIconLink() {
    try {
      const parent = document.head || document.documentElement;
      if (!parent) {
        return;
      }
      document.querySelectorAll(`link[${FAVICON_RESTORE_ATTR}]`).forEach((n) => n.remove());
      const existingTakeover = document.querySelectorAll(`link[${FAVICON_ATTR}]`);
      let link = existingTakeover[0] || null;
      for (let i = 1; i < existingTakeover.length; i++) {
        existingTakeover[i].remove();
      }
      if (!link) {
        link = document.createElement("link");
        link.setAttribute(FAVICON_ATTR, "1");
        link.setAttribute("rel", "icon");
        link.setAttribute("type", "image/svg+xml");
        link.setAttribute("href", TAKEOVER_FAVICON_URL);
        parent.appendChild(link);
      } else {
        if (link.getAttribute("rel") !== "icon") {
          link.setAttribute("rel", "icon");
        }
        if (link.getAttribute("href") !== TAKEOVER_FAVICON_URL) {
          link.setAttribute("href", TAKEOVER_FAVICON_URL);
        }
        if (link.parentNode !== parent || parent.lastElementChild !== link) {
          parent.appendChild(link);
        }
      }
    } catch (_) {}
  }

  function startFaviconObserver() {
    if (faviconObserver) {
      return;
    }
    const target = document.head || document.documentElement;
    if (!target || typeof MutationObserver !== "function") {
      return;
    }
    try {
      faviconObserver = new MutationObserver((mutations) => {
        if (destroyed || !faviconActive) {
          return;
        }
        let needReapply = false;
        for (const m of mutations) {
          if (m.type === "attributes" && m.target && isIconLinkElement(m.target)) {
            needReapply = true;
            break;
          }
          if (m.type === "childList") {
            for (const added of m.addedNodes) {
              if (isIconLinkElement(added)) {
                needReapply = true;
                break;
              }
            }
            if (!needReapply) {
              for (const removed of m.removedNodes) {
                if (removed && removed.nodeType === 1 && removed.hasAttribute && removed.hasAttribute(FAVICON_ATTR)) {
                  needReapply = true;
                  break;
                }
              }
            }
            if (needReapply) {
              break;
            }
          }
        }
        if (needReapply) {
          stashOriginalIconLinks();
          ensureTakeoverIconLink();
        }
      });
      faviconObserver.observe(target, {
        childList: true,
        subtree: target === document.head,
        attributes: true,
        attributeFilter: ["rel", "href"],
      });
    } catch (_) {
      faviconObserver = null;
    }
  }

  function stopFaviconObserver() {
    if (faviconObserver) {
      try {
        faviconObserver.disconnect();
      } catch (_) {}
      faviconObserver = null;
    }
  }

  function applyTakeoverFavicon(fallbackFaviconUrl) {
    if (destroyed) {
      return false;
    }
    if (faviconRestoreTimer !== null) {
      clearTimeout(faviconRestoreTimer);
      faviconRestoreTimer = null;
    }
    try {
      const rootEl = document.documentElement;
      if (
        rootEl &&
        typeof fallbackFaviconUrl === "string" &&
        fallbackFaviconUrl.trim() &&
        !fallbackFaviconUrl.startsWith("data:image/svg+xml") &&
        !rootEl.hasAttribute(ORIG_FAVICON_ATTR)
      ) {
        rootEl.setAttribute(ORIG_FAVICON_ATTR, fallbackFaviconUrl.trim());
      }
    } catch (_) {}
    faviconActive = true;
    stashOriginalIconLinks();
    ensureTakeoverIconLink();
    startFaviconObserver();
    return true;
  }

  function restoreFavicon() {
    faviconActive = false;
    stopFaviconObserver();
    if (faviconRestoreTimer !== null) {
      clearTimeout(faviconRestoreTimer);
      faviconRestoreTimer = null;
    }
    try {
      document.querySelectorAll(`link[${FAVICON_ATTR}]`).forEach((node) => node.remove());
      document.querySelectorAll(`link[${FAVICON_RESTORE_ATTR}]`).forEach((node) => node.remove());

      const stashed = document.querySelectorAll(`link[${ORIG_REL_ATTR}]`);
      let restoredCount = 0;
      for (const link of stashed) {
        const origRel = link.getAttribute(ORIG_REL_ATTR);
        link.removeAttribute(ORIG_REL_ATTR);
        if (origRel !== null) {
          link.setAttribute("rel", origRel);
          restoredCount++;
        }
      }

      const rootEl = document.documentElement;
      const savedFallback = rootEl ? rootEl.getAttribute(ORIG_FAVICON_ATTR) : "";
      if (rootEl) {
        rootEl.removeAttribute(ORIG_FAVICON_ATTR);
      }

      // If the page originally had no <link rel~="icon"> (relied on default /favicon.ico),
      // trigger an immediate browser tab icon refresh so Chromium does not keep showing
      // our removed data-URI favicon.
      if (restoredCount === 0 && (location.protocol === "http:" || location.protocol === "https:")) {
        const parent = document.head || document.documentElement;
        if (parent) {
          const restoreUrl =
            savedFallback && !savedFallback.startsWith("data:image/svg+xml")
              ? savedFallback
              : `${location.origin}/favicon.ico`;
          const restoreLink = document.createElement("link");
          restoreLink.setAttribute(FAVICON_RESTORE_ATTR, "1");
          restoreLink.setAttribute("rel", "icon");
          restoreLink.setAttribute("href", restoreUrl);
          parent.appendChild(restoreLink);
          faviconRestoreTimer = setTimeout(() => {
            faviconRestoreTimer = null;
            try {
              restoreLink.remove();
            } catch (_) {}
          }, 350);
        }
      }
    } catch (_) {}
    return true;
  }

  function clamp(val, min, max) {
    if (!Number.isFinite(val)) return min;
    return Math.max(min, Math.min(max, val));
  }

  function markActive() {
    lastActivityAt = Date.now();
    root.classList.remove("is-idle");
    if (idleTimer !== null) {
      clearTimeout(idleTimer);
    }
    idleTimer = setTimeout(() => {
      if (!destroyed) {
        root.classList.add("is-idle");
      }
    }, IDLE_AFTER_MS);
  }

  function normalizeActionNote(raw) {
    if (typeof raw !== "string") return "";
    const cleaned = raw.replace(/[\u0000-\u001f\u007f]+/g, " ").replace(/\s+/g, " ").trim();
    if (!cleaned) return "";
    const chars = Array.from(cleaned);
    if (chars.length <= MAX_ACTION_NOTE_CHARS) {
      return cleaned;
    }
    return chars.slice(0, MAX_ACTION_NOTE_CHARS - 1).join("").trimEnd() + "…";
  }

  function renderLabel() {
    if (actionNote) {
      labelEl.textContent = actionNote;
      return;
    }
    labelEl.textContent = transientLabel ? `Tuka · ${transientLabel}` : "Tuka";
  }

  function setLabel(text, stickyMs) {
    transientLabel = typeof text === "string" ? text.trim() : "";
    renderLabel();
    if (labelTimer !== null) {
      clearTimeout(labelTimer);
      labelTimer = null;
    }
    if (transientLabel && stickyMs !== 0) {
      labelTimer = setTimeout(() => {
        labelTimer = null;
        if (!destroyed) {
          transientLabel = "";
          renderLabel();
        }
      }, stickyMs || LABEL_RESET_MS);
    }
  }

  function setActionNote(text) {
    if (destroyed) return false;
    actionNote = normalizeActionNote(text);
    transientLabel = "";
    if (labelTimer !== null) {
      clearTimeout(labelTimer);
      labelTimer = null;
    }
    markActive();
    renderLabel();
    if (actionNote && !hasPosition) {
      const vw = window.innerWidth || 1280;
      const vh = window.innerHeight || 800;
      applyPosition(Math.round(vw * 0.5), Math.round(vh * 0.18), 0);
    } else if (hasPosition) {
      updatePillFlip(posX, posY);
    }
    return true;
  }

  function setTypingMode(active) {
    if (typingModeTimer !== null) {
      clearTimeout(typingModeTimer);
      typingModeTimer = null;
    }
    const on = Boolean(active) && !destroyed;
    const changed = isTypingMode !== on;
    isTypingMode = on;
    cursor.classList.toggle("is-typing", on);
    if (changed && hasPosition) {
      updatePillFlip(posX, posY);
    }
    if (on) {
      typingModeTimer = setTimeout(() => {
        typingModeTimer = null;
        if (!destroyed) {
          isTypingMode = false;
          cursor.classList.remove("is-typing");
          if (hasPosition) {
            updatePillFlip(posX, posY);
          }
        }
      }, TYPING_MODE_MS);
    }
  }

  function updatePillFlip(x, y) {
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 800;
    const rightOffset = isTypingMode ? 18 : 16;
    const leftOffset = isTypingMode ? 18 : 12;
    const margin = 12;
    // Clear any previous inline side width cap before measuring natural pill width.
    pill.style.removeProperty("max-width");
    pill.style.maxWidth = "";
    const availRight = Math.max(0, vw - x - rightOffset - margin);
    const availLeft = Math.max(0, x - leftOffset - margin);
    const desiredWidth = Math.min(Math.max(Number(pill.offsetWidth) || 150, 110), 280);
    const flipX = availRight < desiredWidth && availLeft > availRight;
    const sideAvail = flipX ? availLeft : availRight;
    const avail = Math.min(280, Math.max(40, Math.floor(sideAvail)));
    const flipTop = isTypingMode && y < 20;
    const flipY = !flipTop && y > vh - 56;
    cursor.classList.toggle("flip-x", flipX);
    cursor.classList.toggle("flip-top", flipTop);
    cursor.classList.toggle("flip-y", flipY);
    pill.style.maxWidth = `${avail}px`;
  }

  function applyPosition(x, y, durationMs) {
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 800;
    const nx = clamp(x, 0, vw);
    const ny = clamp(y, 0, vh);
    const ms = Math.max(0, Math.round(durationMs || 0));

    if (!hasPosition) {
      // Place cursor near viewport center-top on first frame, then smoothly glide to first target.
      cursor.style.transitionDuration = `0ms, 180ms`;
      cursor.style.transform = `translate3d(${nx}px, ${ny}px, 0)`;
      updatePillFlip(nx, ny);
      void cursor.offsetWidth;
      cursor.classList.add("is-visible");
      hasPosition = true;
    } else {
      cursor.style.transitionDuration = `${ms}ms, 180ms`;
      cursor.style.transform = `translate3d(${nx}px, ${ny}px, 0)`;
      updatePillFlip(nx, ny);
    }

    posX = nx;
    posY = ny;
  }

  function highlightElement(el, durationMs) {
    if (!el || el === document.documentElement || el === document.body || el === host) {
      return;
    }
    let rect;
    try {
      rect = el.getBoundingClientRect();
    } catch (_) {
      return;
    }
    if (!rect || rect.width < 4 || rect.height < 4) {
      return;
    }
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 800;
    // Skip huge page containers so we don't highlight the entire viewport.
    if (rect.width > vw * 0.88 && rect.height > vh * 0.85) {
      return;
    }

    const pad = 2;
    highlight.style.left = `${Math.round(rect.left - pad)}px`;
    highlight.style.top = `${Math.round(rect.top - pad)}px`;
    highlight.style.width = `${Math.round(rect.width + pad * 2)}px`;
    highlight.style.height = `${Math.round(rect.height + pad * 2)}px`;
    highlight.classList.add("is-visible");

    if (highlightTimer !== null) {
      clearTimeout(highlightTimer);
    }
    highlightTimer = setTimeout(() => {
      if (!destroyed) {
        highlight.classList.remove("is-visible");
      }
    }, durationMs || HIGHLIGHT_FADE_MS);
  }

  function highlightAtPoint(x, y, durationMs) {
    try {
      const target = document.elementFromPoint(x, y);
      if (target) {
        highlightElement(target, durationMs);
      }
    } catch (_) {}
  }

  function spawnRipple(x, y, button, clickCount) {
    let color = "rgba(99, 102, 241, 0.92)";
    let bg = "rgba(99, 102, 241, 0.18)";
    if (button === "right") {
      color = "rgba(245, 158, 11, 0.92)";
      bg = "rgba(245, 158, 11, 0.16)";
    } else if (button === "middle") {
      color = "rgba(6, 182, 212, 0.92)";
      bg = "rgba(6, 182, 212, 0.16)";
    }

    const createOne = (secondary) => {
      const el = document.createElement("div");
      el.className = secondary ? "tuka-ripple is-secondary" : "tuka-ripple";
      el.style.setProperty("--tx", `${x}px`);
      el.style.setProperty("--ty", `${y}px`);
      el.style.setProperty("--tuka-ripple-color", color);
      el.style.setProperty("--tuka-ripple-bg", bg);
      ripples.appendChild(el);
      setTimeout(() => el.remove(), secondary ? 650 : 540);
    };

    createOne(false);
    if ((clickCount || 1) >= 2) {
      createOne(true);
    }
  }

  function move(x, y, opts) {
    if (destroyed) return false;
    markActive();
    setTypingMode(false);
    const o = opts || {};
    const dist = hasPosition ? Math.hypot(x - posX, y - posY) : 0;
    const duration =
      typeof o.durationMs === "number"
        ? o.durationMs
        : o.dragging
          ? 24
          : Math.round(clamp(dist * 0.24, 70, 210));

    applyPosition(x, y, duration);
    if (o.dragging) {
      setLabel("拖拽中", 900);
    } else if (o.label) {
      setLabel(o.label, 1200);
    }
    return true;
  }

  function press(x, y, opts) {
    if (destroyed) return false;
    markActive();
    setTypingMode(false);
    const o = opts || {};
    const nx = typeof x === "number" ? x : posX;
    const ny = typeof y === "number" ? y : posY;
    const dist = hasPosition ? Math.hypot(nx - posX, ny - posY) : 0;
    const duration = typeof o.durationMs === "number" ? o.durationMs : dist > 6 ? 90 : 0;

    applyPosition(nx, ny, duration);
    cursor.classList.add("is-pressing");

    const button = o.button || "left";
    const clickCount = o.clickCount || 1;
    let actionLabel = "点击";
    if (button === "right") {
      actionLabel = "右键";
    } else if (button === "middle") {
      actionLabel = "中键";
    } else if (clickCount >= 2) {
      actionLabel = "双击";
    }
    setLabel(actionLabel, 1200);
    highlightAtPoint(nx, ny, 520);
    spawnRipple(nx, ny, button, clickCount);
    return true;
  }

  function release(x, y) {
    if (destroyed) return false;
    markActive();
    if (typeof x === "number" && typeof y === "number") {
      const dist = hasPosition ? Math.hypot(x - posX, y - posY) : 0;
      if (dist > 4) {
        applyPosition(x, y, 45);
      }
    }
    cursor.classList.remove("is-pressing");
    return true;
  }

  function wheel(x, y, deltaX, deltaY) {
    if (destroyed) return false;
    markActive();
    setTypingMode(false);
    if (typeof x === "number" && typeof y === "number") {
      applyPosition(x, y, 90);
    }
    const dx = Number(deltaX) || 0;
    const dy = Number(deltaY) || 0;
    let dir = "滚动";
    if (Math.abs(dy) >= Math.abs(dx)) {
      if (dy > 0) dir = "向下滚动 ↓";
      else if (dy < 0) dir = "向上滚动 ↑";
    } else {
      if (dx > 0) dir = "向右滚动 →";
      else if (dx < 0) dir = "向左滚动 ←";
    }
    setLabel(dir, 1100);
    return true;
  }

  function typing(keyLabel) {
    if (destroyed) return false;
    markActive();
    setTypingMode(true);
    // Glide gently toward the focused element if it's visible and cursor isn't already on it.
    try {
      const active = document.activeElement;
      if (active && active !== document.body && active !== document.documentElement) {
        const rect = active.getBoundingClientRect();
        const vw = window.innerWidth || 1280;
        const vh = window.innerHeight || 800;
        if (
          rect.width > 4 &&
          rect.height > 4 &&
          rect.bottom > 0 &&
          rect.top < vh &&
          rect.right > 0 &&
          rect.left < vw
        ) {
          const targetX = clamp(rect.left + Math.min(rect.width * 0.72, rect.width - 10), 8, vw - 8);
          const targetY = clamp(rect.top + rect.height * 0.5, 8, vh - 8);
          const dist = hasPosition ? Math.hypot(targetX - posX, targetY - posY) : 999;
          if (dist > 36) {
            applyPosition(targetX, targetY, Math.round(clamp(dist * 0.22, 80, 180)));
          }
          highlightElement(active, 650);
        }
      }
    } catch (_) {}

    setLabel(keyLabel ? `按键 ${keyLabel}` : "输入中…", 1200);
    return true;
  }

  function navigate() {
    if (destroyed) return false;
    markActive();
    setLabel("跳转中…", 3000);
    return true;
  }

  function setScreenshotHidden(hidden) {
    if (destroyed) return false;
    if (hidden) host.style.setProperty("display", "none", "important");
    else host.style.removeProperty("display");
    return true;
  }

  function setCursorVisible(visible) {
    if (destroyed) return false;
    root.classList.toggle("is-cursor-hidden", !visible);
    return true;
  }

  function ping() {
    if (destroyed) return false;
    lastActivityAt = Date.now();
    return true;
  }

  function runDemo() {
    if (destroyed || inputShield || handoverPending) return false;
    demoTimers.forEach((t) => clearTimeout(t));
    demoTimers = [];
    markActive();

    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 800;
    const startX = Math.round(vw * 0.24);
    const startY = Math.round(vh * 0.34);

    // Try to pick a visible clickable element on the page for a realistic visual demo (no real click fired).
    let targetX = Math.round(vw * 0.52);
    let targetY = Math.round(vh * 0.44);
    try {
      const candidates = document.querySelectorAll("a, button, input, [role='button']");
      for (const el of candidates) {
        const rect = el.getBoundingClientRect();
        if (
          rect.width >= 24 &&
          rect.height >= 18 &&
          rect.width < vw * 0.6 &&
          rect.left >= 40 &&
          rect.top >= 40 &&
          rect.right <= vw - 40 &&
          rect.bottom <= vh - 60
        ) {
          targetX = Math.round(rect.left + rect.width / 2);
          targetY = Math.round(rect.top + rect.height / 2);
          break;
        }
      }
    } catch (_) {}

    move(startX, startY, { durationMs: 0, label: "演示模式" });
    demoTimers.push(setTimeout(() => move(targetX, targetY, { durationMs: 420, label: "移动到目标" }), 180));
    demoTimers.push(setTimeout(() => press(targetX, targetY, { button: "left", clickCount: 1, durationMs: 0 }), 680));
    demoTimers.push(setTimeout(() => release(targetX, targetY), 840));
    demoTimers.push(setTimeout(() => wheel(targetX, targetY, 0, 240), 1150));
    demoTimers.push(
      setTimeout(() => {
        move(Math.round(vw * 0.66), Math.round(vh * 0.6), { durationMs: 360, label: "演示完成" });
      }, 1600)
    );
    return true;
  }

  function destroy(immediate) {
    if (destroyed) return true;
    destroyed = true;
    handoverPending = false;
    setInputShield(false);
    setInputBypass(false);
    handoverNudge?.cancel();
    window.removeEventListener("pagehide", handlePageHide);
    window.removeEventListener("resize", handleResize);
    restoreFavicon();
    if (idleTimer !== null) clearTimeout(idleTimer);
    if (labelTimer !== null) clearTimeout(labelTimer);
    if (typingModeTimer !== null) clearTimeout(typingModeTimer);
    if (highlightTimer !== null) clearTimeout(highlightTimer);
    actionNote = "";
    transientLabel = "";
    isTypingMode = false;
    clearInterval(watchdogTimer);
    demoTimers.forEach((t) => clearTimeout(t));
    demoTimers = [];

    if (globalThis.__tukaCursor === api) {
      delete globalThis.__tukaCursor;
    }

    if (immediate) {
      host.remove();
    } else {
      root.classList.add("is-destroying");
      setTimeout(() => host.remove(), 220);
    }
    return true;
  }

  const watchdogTimer = setInterval(() => {
    if (Date.now() - lastActivityAt > WATCHDOG_TTL_MS) {
      destroy(true);
    }
  }, WATCHDOG_CHECK_MS);

  function handlePageHide() {
    destroy(true);
  }

  function handleResize() {
    if (!destroyed && hasPosition) {
      applyPosition(posX, posY, 0);
    }
  }

  window.addEventListener("pagehide", handlePageHide, { once: true });
  window.addEventListener("resize", handleResize, { passive: true });

  const api = {
    isConnected: () => !destroyed && host.isConnected,
    ping,
    move,
    press,
    release,
    wheel,
    typing,
    navigate,
    setActionNote,
    setScreenshotHidden,
    setCursorVisible,
    setInputShield,
    setInputBypass,
    applyTakeoverFavicon,
    restoreFavicon,
    runDemo,
    destroy,
  };

  globalThis.__tukaCursor = api;
  applyTakeoverFavicon();
  markActive();
  return true;
})();
