// The bell of rwfw (docs/NOTIFICATIONS.md, `rwfw docs notifications`). The frame's content changes
// at each reload, so every listener is on the document:
// - opening the bell hides the badge and tells the server what it showed (`seen`, with the mark
//   of the newest row it rendered: a row that came after stays unseen);
// - while it is open, a reload neither closes it (the morph keeps `open`) nor runs (stream.js
//   tries again each second, and the list does not move under the cursor);
// - the safety net: a visit reloads a frame older than 60 s, and so does the tab coming back.
//   It covers the notice that does not come (a worker in another process on SQLite, the NOTIFY
//   breaker open, a connection that fell).
// It uses window.Turbo and never imports it.

const BELL = "details[data-rwfw-bell]";
const FRAMES = 'turbo-frame[id^="rwfw-bell-"]';
const STALE_MS = 60000;
const BACK_MS = 5000;
const LOCAL = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

const loadedAt = new WeakMap();

function csrfToken(bell) {
  const meta = document.querySelector('meta[name="csrf-token"]');
  if (meta && meta.content) return meta.content;
  if (LOCAL) console.warn('[rwfw-bell] the layout has no <meta name="csrf-token">: the bell reads the token of its form');
  const field = bell.querySelector('input[name="_csrf"]');
  return field ? field.value : "";
}

function markSeen(bell) {
  const badge = bell.querySelector("[data-rwfw-bell-badge]");
  if (badge) badge.hidden = true;
  const upto = bell.dataset.upto || "";
  const url = bell.dataset.seenUrl;
  if (!url || !upto || bell.dataset.seenSent === upto) return;
  bell.dataset.seenSent = upto;
  fetch(url, {
    method: "POST",
    credentials: "same-origin",
    headers: {
      "Content-Type": "application/x-www-form-urlencoded",
      "X-CSRF-Token": csrfToken(bell),
    },
    body: new URLSearchParams({ upto }),
  }).catch((error) => console.debug("[rwfw-bell] seen failed:", error));
}

function openBell(frame) {
  const bell = frame && frame.querySelector(BELL);
  return bell && bell.open ? bell : null;
}

function reload(frame) {
  if (!frame.getAttribute("src") || openBell(frame)) return;
  Promise.resolve(frame.reload()).catch((error) => console.debug("[rwfw-bell] reload failed:", error));
}

function reloadStale(olderThan) {
  const now = Date.now();
  for (const frame of document.querySelectorAll(FRAMES)) {
    const at = loadedAt.get(frame);
    if (at !== undefined && now - at > olderThan) reload(frame);
  }
}

if (!window.__rwfwBell) {
  window.__rwfwBell = true;

  // `toggle` does not bubble: the capture phase sees it.
  document.addEventListener(
    "toggle",
    (event) => {
      const bell = event.target;
      if (bell instanceof HTMLDetailsElement && bell.matches(BELL) && bell.open) markSeen(bell);
    },
    true,
  );

  // The morph of a reload keeps the bell as the person left it, open or closed.
  document.addEventListener("turbo:before-morph-attribute", (event) => {
    if (event.target.matches && event.target.matches(BELL) && event.detail.attributeName === "open") {
      event.preventDefault();
    }
  });

  // Open, it holds the reload: stream.js tries again in a moment.
  document.addEventListener("rwfw:before-frame-reload", (event) => {
    if (event.target.matches && event.target.matches(FRAMES) && openBell(event.target)) event.preventDefault();
  });

  document.addEventListener("turbo:frame-load", (event) => {
    if (event.target.matches && event.target.matches(FRAMES)) loadedAt.set(event.target, Date.now());
  });

  // A click outside, or Escape, closes it.
  document.addEventListener("click", (event) => {
    for (const bell of document.querySelectorAll(BELL)) {
      if (bell.open && !bell.contains(event.target)) bell.open = false;
    }
  });
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    for (const bell of document.querySelectorAll(BELL)) {
      if (bell.open) {
        bell.open = false;
        const summary = bell.querySelector("summary");
        if (summary) summary.focus();
      }
    }
  });

  // The safety net.
  document.addEventListener("turbo:load", () => reloadStale(STALE_MS));
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") reloadStale(BACK_MS);
  });
}
