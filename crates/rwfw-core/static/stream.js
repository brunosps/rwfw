// The live pages of rwfw (docs/STREAMS.md, `rwfw docs streams`). Every <rwfw-stream> of a
// document joins one connection to /__rwfw/stream; a `rwfw-refresh` from it makes this script GET
// the page again and apply it with Turbo's morph, keeping the field in focus and what the person
// typed. A refresh names the channels that changed (`{"c":[..]}`), or is of everything (`1`);
// when every channel that changed has a `block` here, only those blocks come and are morphed.
// A channel whose every <rwfw-stream> has a `frame` reloads that <turbo-frame src> instead, and
// the page stays (docs/STREAMS.md, "Frames").
// Protocol 1. It uses window.Turbo and never imports it, so an app without Turbo Drive keeps it
// off.

const PROTOCOL = 1;
// The slack of "changed since", as the server's.
const SLACK_MS = 2000;
// Past this, the last tokens are left out of the URL (proxies refuse long request lines).
const MAX_URL = 6 * 1024;
// A stream whose `rwfw-open` does not come in this long is held by a proxy.
const STALL_MS = 10000;
// On https, the old connection waits this long at most for the new one to open.
const SWAP_MS = 10000;
// More than `count` refreshes in `windowMs` pause them for `pauseMs`.
const BREAKER = { count: 5, windowMs: 10000, pauseMs: 30000 };
// A token of another key reloads the page at most once a tab in this long.
const KEY_RELOAD_MS = 10 * 60 * 1000;
// A form in flight holds the refresh at most this long: its `turbo:submit-end` may never come.
const SUBMIT_MS = 30000;
// The most blocks one refresh asks for, and a block's name (a MiniJinja block's).
const MAX_BLOCKS = 8;
const BLOCK_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;
// A block's morph that never ends (another listener cancelled it, its target went) stops
// protecting the fields after this.
const APPLY_MS = 5000;
// A frame's reload waits a random part of this, so that one message to many people does not
// come back as many GETs at once, and comes at most once a frame in `FRAME_EVERY_MS`.
const FRAME_SPREAD_MS = 2000;
const FRAME_EVERY_MS = 2000;
// A frame the page holds (`rwfw:before-frame-reload` cancelled) is tried again after this.
const FRAME_HELD_MS = 1000;
const STORE = "rwfw-stream:";

const LOCAL = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

function log(...args) {
  (LOCAL ? console.info : console.debug)("[rwfw-stream]", ...args);
}

// `1.<t>.<u>.<c>.<mac>`: the time of the page's request, the session's tag and the channel.
// The MAC is the server's to check.
function parseToken(token) {
  const parts = token.split(".");
  if (parts.length < 5 || parts[0] !== "1") return null;
  const t = parseInt(parts[1], 36);
  if (!Number.isFinite(t)) return null;
  return { token, t, u: parts[2], name: parts.slice(3, -1).join(".") };
}

// `ms` ± `part`.
function jitter(ms, part) {
  return Math.round(ms * (1 - part + Math.random() * 2 * part));
}

// A field whose value is not the one the HTML gave.
function dirty(element) {
  if (element instanceof HTMLInputElement) {
    if (element.type === "checkbox" || element.type === "radio") {
      return element.checked !== element.defaultChecked;
    }
    return element.value !== element.defaultValue;
  }
  if (element instanceof HTMLTextAreaElement) return element.value !== element.defaultValue;
  if (element instanceof HTMLSelectElement) {
    return Array.from(element.options).some((option) => option.selected !== option.defaultSelected);
  }
  return false;
}

// A field a refresh leaves as it is: the one in focus, one with something typed, and one that
// shows an error in a form with live validation (precognition.js), which the page's HTML does not
// know about.
function kept(element) {
  if (element === document.activeElement && element !== document.body) return true;
  if (dirty(element)) return true;
  return element.getAttribute("aria-invalid") === "true" && !!element.closest('form[data-controller~="precognition"]');
}

// The place of a kept field's error. The field keeps its mark, or its lack of one, so the message
// goes with it; the next validation changes both.
function errorOfKept(element) {
  const name = element.getAttribute("data-precognition-error-for");
  if (!name) return false;
  const fields = element.closest("form")?.elements || [];
  return Array.from(fields).some((field) => field.name === name && kept(field));
}

function onceATab(name) {
  try {
    if (sessionStorage.getItem(STORE + name)) return false;
    sessionStorage.setItem(STORE + name, "1");
  } catch {
    // Storage refused: do it, at worst more than once.
  }
  return true;
}

class Manager {
  constructor() {
    this.elements = new Set();
    this.scheduled = false;
    // The connection that listens, and on https the one opening to replace it.
    this.current = null;
    this.pending = null;
    // "Until this instant the page knows everything": the `since` of the next opening.
    this.watermark = 0;
    // Until when the page as a whole is current, past its tokens: blocks applied since it
    // loaded. Zero after each visit.
    this.fresh = 0;
    // The id of the refresh owed, adopted when it is applied.
    this.owed = 0;
    this.stopped = null;
    this.retryTimer = null;
    this.backoff = 1000;
    this.hide = 30;
    this.hiddenTimer = null;
    this.closedHidden = false;
    this.visiting = false;
    this.restoring = false;
    this.navigated = false;
    this.applying = false;
    this.refreshOwed = false;
    // What the owed refresh is for: some channels by name, or everything.
    this.owedAll = false;
    this.owedChannels = new Set();
    this.refreshing = false;
    // The forms in flight, with when they went: the refresh waits for them.
    this.submitting = new Map();
    // Goes up at each visit and each form sent: a refresh's answer from before is stale.
    this.generation = 0;
    this.refreshBackoff = 1000;
    this.refreshTimer = null;
    this.refreshes = [];
    this.pausedUntil = 0;
    // Each frame's reload, by its id: `{ timer, last }`; and the ones a visit put off.
    this.frames = new Map();
    this.owedFrames = new Set();
    this.warned = new Set();
    this.listen();
  }

  listen() {
    document.addEventListener("turbo:visit", (event) => {
      this.generation += 1;
      this.fresh = 0;
      this.visiting = true;
      if (!this.applying) this.navigated = true;
      this.restoring = event.detail?.action === "restore";
    });
    document.addEventListener("turbo:load", () => {
      this.visiting = false;
      this.applying = false;
      this.submitting.clear();
      this.schedule();
      if (this.refreshOwed) this.refresh();
      const frames = Array.from(this.owedFrames);
      this.owedFrames.clear();
      for (const id of frames) this.scheduleFrame(id);
    });
    // A refresh does not land on a form the person is sending: it waits for the answer.
    document.addEventListener("turbo:submit-start", (event) => {
      this.generation += 1;
      this.submitting.set(event.target, Date.now());
    });
    // The answer may not visit (a 422, a form in a frame): the owed refresh goes now.
    document.addEventListener("turbo:submit-end", (event) => {
      this.submitting.delete(event.target);
      if (this.refreshOwed) this.refresh();
    });
    document.addEventListener("turbo:before-cache", () => {
      for (const element of this.elements) {
        element.removeAttribute("connected");
        element.removeAttribute("stalled");
      }
    });
    // A stream's refresh keeps the field in focus, what the person typed and the errors of live
    // validation, and an <rwfw-upload> whole: its token, progress and message are the browser's
    // alone, and a hidden field's value is never "typed" (its value is its attribute).
    document.addEventListener("turbo:before-morph-element", (event) => {
      if (!this.applying) return;
      const element = event.target;
      if (kept(element) || errorOfKept(element) || element.localName === "rwfw-upload") event.preventDefault();
    });
    // The state of the connection is this script's, not the HTML's.
    document.addEventListener("turbo:before-morph-attribute", (event) => {
      const name = event.detail?.attributeName;
      if (event.target.localName === "rwfw-stream" && (name === "connected" || name === "stalled")) {
        event.preventDefault();
      }
    });
    document.addEventListener("visibilitychange", () => this.visibility());
    window.addEventListener("pagehide", () => {
      this.closeAll();
      this.closedHidden = true;
      this.submitting.clear();
    });
    window.addEventListener("pageshow", (event) => {
      if (event.persisted) {
        this.closedHidden = false;
        this.reopen("back");
      }
    });
  }

  add(element) {
    this.elements.add(element);
    this.schedule();
  }

  remove(element) {
    this.elements.delete(element);
    this.schedule();
  }

  // The changes of one morph or one navigation come together.
  schedule() {
    if (this.scheduled) return;
    this.scheduled = true;
    queueMicrotask(() => {
      this.scheduled = false;
      this.sync();
    });
  }

  // The newest token of each name, by name.
  tokens() {
    const byName = new Map();
    for (const element of this.elements) {
      const parsed = parseToken(element.getAttribute("channel") || "");
      if (!parsed) {
        this.warnOnce("token", "a <rwfw-stream> has no channel token: give it channel('…')");
        continue;
      }
      const known = byName.get(parsed.name);
      if (!known || parsed.t > known.t) byName.set(parsed.name, parsed);
    }
    return Array.from(byName.values()).sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  }

  warnOnce(key, message) {
    if (this.warned.has(key)) return;
    this.warned.add(key);
    console.warn(`[rwfw-stream] ${message}`);
  }

  // The prerequisites of the refresh by morph, said once in development.
  checkPage() {
    if (!LOCAL) return;
    if (!document.querySelector('meta[name="turbo-refresh-method"][content="morph"]')) {
      this.warnOnce("morph", 'the layout has no <meta name="turbo-refresh-method" content="morph">: each refresh replaces the <body> and scrolls to the top');
    }
    for (const frame of document.querySelectorAll("turbo-frame[src]")) {
      if (frame.getAttribute("refresh") !== "morph") {
        this.warnOnce("frame:" + frame.id, `<turbo-frame id="${frame.id}" src> has no refresh="morph": a refresh puts it back to the page's HTML`);
      }
    }
  }

  sync() {
    // A preview of a cached page: its elements count once the page itself loads.
    if (document.documentElement.hasAttribute("data-turbo-preview")) return;
    const tokens = this.tokens();
    if (!tokens.length) {
      this.closeAll();
      this.stopped = null;
      clearTimeout(this.retryTimer);
      return;
    }
    if (!window.Turbo) {
      this.warnOnce("turbo", "Turbo is not on this page; <x-stream> needs it (without Turbo, use the data stream: docs/STREAMS.md)");
      return;
    }
    this.checkPage();
    const names = tokens.map((token) => token.name).join(" ");
    const texts = tokens.map((token) => token.token).join(" ");
    const tags = tokens.map((token) => token.u).join(" ");
    const oldest = this.oldestOf(tokens);
    const navigated = this.navigated;
    const restoring = this.restoring;
    this.navigated = false;
    this.restoring = false;

    if (this.stopped) {
      const stop = this.stopped;
      const changed =
        stop.names !== names ||
        (stop.reason === "invalid" && stop.texts !== texts) ||
        // New tokens of the same person: the page came back signed in, by a session that has another
        // value (a confirmation, a second factor turned on).
        (stop.reason === "signed_out" && (stop.tags !== tags || stop.texts !== texts)) ||
        (stop.reason === "denied" && navigated && stop.texts !== texts);
      if (!changed) return;
      this.stopped = null;
      clearTimeout(this.retryTimer);
      this.watermark = oldest;
      this.open(tokens, restoring ? "back" : null, oldest);
      return;
    }
    const live = this.pending || this.current;
    if (!live || live.names !== names) {
      // A new page, or another set of channels: its tokens say what it knows.
      this.watermark = oldest;
      this.open(tokens, restoring ? "back" : null, oldest);
      return;
    }
    if (Math.max(oldest, this.fresh) < this.watermark - SLACK_MS) {
      // A page restored from Turbo's cache: it knows only what it knew then.
      this.watermark = oldest;
      this.open(tokens, "back", oldest);
      return;
    }
    if (live.live) this.mark(true);
  }

  // What the page's tokens say it knows. A token of a channel that only reloads frames may live
  // in a frame older than the page (a permanent one): it counts only when there is no other.
  oldestOf(tokens) {
    const page = tokens.filter((token) => !this.frameOnly(token.name));
    if (page.length) return Math.min(...page.map((token) => token.t));
    return Math.max(Math.min(...tokens.map((token) => token.t)), this.watermark);
  }

  // Whether every <rwfw-stream> of a channel has a `frame`.
  frameOnly(name) {
    let found = false;
    for (const element of this.elements) {
      const parsed = parseToken(element.getAttribute("channel") || "");
      if (!parsed || parsed.name !== name) continue;
      if (!element.getAttribute("frame")) return false;
      found = true;
    }
    return found;
  }

  // The frames a channel reloads: every <rwfw-stream> of it has a `frame` whose
  // <turbo-frame src> is on the page. Otherwise null: the page refreshes.
  framesFor(name) {
    const ids = new Set();
    for (const element of this.elements) {
      const parsed = parseToken(element.getAttribute("channel") || "");
      if (!parsed || parsed.name !== name) continue;
      const id = element.getAttribute("frame");
      if (!id) return null;
      if (!this.reloadable(document.getElementById(id))) {
        if (LOCAL) this.warnOnce("frame:" + id, `<rwfw-stream frame="${id}"> has no <turbo-frame id="${id}" src> on the page: the page refreshes instead`);
        return null;
      }
      ids.add(id);
    }
    return ids.size ? Array.from(ids) : null;
  }

  reloadable(frame) {
    return !!frame && frame.localName === "turbo-frame" && frame.hasAttribute("src");
  }

  // Reload the frames of a batch, and give back what is left for the page, or null. A refresh
  // of everything is the page's, and also reloads the permanent frames, which neither the morph
  // nor the visit touch.
  reloadFrames(batch) {
    if (batch.all) {
      const ids = new Set();
      for (const element of this.elements) {
        const id = element.getAttribute("frame");
        if (id) ids.add(id);
      }
      for (const id of ids) {
        const frame = document.getElementById(id);
        if (this.reloadable(frame) && frame.closest("[data-turbo-permanent]")) this.scheduleFrame(id);
      }
      return batch;
    }
    const rest = [];
    for (const name of batch.channels) {
      const ids = this.framesFor(name);
      if (ids) for (const id of ids) this.scheduleFrame(id);
      else rest.push(name);
    }
    return rest.length ? { all: false, channels: rest } : null;
  }

  // A frame's reload after a random part of `FRAME_SPREAD_MS`, at most one a frame in
  // `FRAME_EVERY_MS`; the messages meanwhile join it.
  scheduleFrame(id) {
    let entry = this.frames.get(id);
    if (!entry) {
      entry = { timer: 0, last: 0 };
      this.frames.set(id, entry);
    }
    if (entry.timer) return;
    const wait = Math.max(Math.random() * FRAME_SPREAD_MS, entry.last + FRAME_EVERY_MS - Date.now());
    entry.timer = setTimeout(() => {
      entry.timer = 0;
      this.reloadFrame(id, entry);
    }, wait);
  }

  reloadFrame(id, entry) {
    // A visit in course: after it, on the page it brings.
    if (this.visiting) {
      this.owedFrames.add(id);
      return;
    }
    const frame = document.getElementById(id);
    if (!this.reloadable(frame)) return;
    // The page may hold it (a menu open over it): it tries again in a moment.
    const go = frame.dispatchEvent(new CustomEvent("rwfw:before-frame-reload", { bubbles: true, cancelable: true }));
    if (!go) {
      entry.timer = setTimeout(() => {
        entry.timer = 0;
        this.reloadFrame(id, entry);
      }, FRAME_HELD_MS);
      return;
    }
    entry.last = Date.now();
    Promise.resolve(frame.reload()).catch((error) => log("a frame's reload failed:", id, error));
  }

  // Open the same channels again: `back` (the tab came back) or `retry`.
  reopen(reason) {
    const tokens = this.tokens();
    if (!tokens.length || !window.Turbo) return;
    // Closed with the hidden tab: it opens when the tab comes back.
    if (this.closedHidden && reason !== "back") return;
    this.open(tokens, reason, this.watermark || Math.min(...tokens.map((token) => token.t)));
  }

  open(tokens, reason, since) {
    clearTimeout(this.retryTimer);
    const params = new URLSearchParams();
    const used = [];
    for (const token of tokens) {
      params.append("c", token.token);
      if (params.toString().length > MAX_URL && used.length) {
        params.delete("c");
        for (const kept of used) params.append("c", kept.token);
        console.warn(`[rwfw-stream] the stream's URL is over ${MAX_URL} bytes: ${tokens.length - used.length} channels are left out`);
        break;
      }
      used.push(token);
    }
    if (since) params.set("since", String(since));
    if (reason) params.set("r", reason);
    const connection = {
      source: new EventSource(`/__rwfw/stream?${params}`),
      names: tokens.map((token) => token.name).join(" "),
      texts: tokens.map((token) => token.token).join(" "),
      tags: tokens.map((token) => token.u).join(" "),
      live: false,
      openedAt: 0,
      stall: 0,
      swap: 0,
    };
    connection.stall = setTimeout(() => this.stall(connection), STALL_MS);
    if (location.protocol === "https:" && this.current) {
      // HTTP/2: the new one opens before the old one goes; a newer set replaces a pending one.
      if (this.pending) this.close(this.pending);
      this.pending = connection;
      const old = this.current;
      connection.swap = setTimeout(() => {
        if (this.current === old && this.pending) {
          this.close(old);
          this.current = null;
        }
      }, SWAP_MS);
    } else {
      // HTTP/1.1 has six connections a server: the old one goes first.
      this.closeAll();
      this.current = connection;
    }
    const source = connection.source;
    source.addEventListener("rwfw-open", (event) => this.opened(connection, event));
    source.addEventListener("rwfw-refresh", (event) => this.refreshEvent(connection, event));
    source.addEventListener("rwfw-tick", (event) => this.tick(connection, event));
    source.addEventListener("rwfw-stop", (event) => this.stop(connection, event));
    source.addEventListener("error", () => this.failed(connection));
  }

  known(connection) {
    return connection === this.current || connection === this.pending;
  }

  opened(connection, event) {
    if (!this.known(connection)) return;
    clearTimeout(connection.stall);
    let data = {};
    try {
      data = JSON.parse(event.data);
    } catch {
      // A proxy's page: treated as a failure below.
    }
    if (data.v !== PROTOCOL) {
      // Another version of the server: the page reloads for its script, once a tab.
      this.close(connection);
      if (onceATab(`v${data.v}`)) location.reload();
      else console.error(`[rwfw-stream] the server speaks protocol ${data.v}, this script ${PROTOCOL}`);
      return;
    }
    if (typeof data.hide === "number") this.hide = data.hide;
    connection.live = true;
    connection.openedAt = Date.now();
    if (connection === this.pending) {
      clearTimeout(connection.swap);
      if (this.current) this.close(this.current);
      this.current = connection;
      this.pending = null;
    }
    this.adopt(event.lastEventId);
    this.mark(true);
  }

  // The id of an event in sync moves the watermark, unless a refresh is owed.
  adopt(id) {
    const at = Number(id);
    if (!id || !Number.isFinite(at) || this.refreshOwed || this.refreshing) return;
    this.watermark = Math.max(this.watermark, at);
  }

  refreshEvent(connection, event) {
    if (!this.known(connection)) return;
    const page = this.reloadFrames(this.batchOf(event.data));
    if (!page) {
      // Only frames: their reloads are on their way, and the page knows the rest.
      this.adopt(event.lastEventId);
      return;
    }
    const at = Number(event.lastEventId);
    if (Number.isFinite(at)) this.owed = Math.max(this.owed, at);
    this.oweAgain(page);
    this.refresh();
  }

  // A refresh's channels. `1`, and any data this script does not read, is everything.
  batchOf(data) {
    let channels = null;
    try {
      const parsed = JSON.parse(data);
      if (parsed && Array.isArray(parsed.c) && parsed.c.every((name) => typeof name === "string")) {
        channels = parsed.c;
      }
    } catch {
      // Not JSON: everything.
    }
    if (!channels || !channels.length) return { all: true, channels: [] };
    return { all: false, channels };
  }

  // The owed refresh's batch, taken: a refresh owed with no channel is of everything.
  takeBatch() {
    const batch = { all: this.owedAll || !this.owedChannels.size, channels: Array.from(this.owedChannels) };
    this.owedAll = false;
    this.owedChannels = new Set();
    return batch;
  }

  // Add a batch to the refresh owed; one that did not apply is owed again.
  oweAgain(batch) {
    this.refreshOwed = true;
    if (batch.all) this.owedAll = true;
    else for (const name of batch.channels) this.owedChannels.add(name);
  }

  // The blocks a batch's refresh can ask for: each channel of the batch has <rwfw-stream>s here,
  // all with a `block` whose element is on the page, up to 8 names. Otherwise null: the page.
  blocksFor(batch) {
    if (batch.all || !batch.channels.length) return null;
    const names = new Set();
    for (const channel of batch.channels) {
      let found = false;
      for (const element of this.elements) {
        const parsed = parseToken(element.getAttribute("channel") || "");
        if (!parsed || parsed.name !== channel) continue;
        const block = element.getAttribute("block");
        if (!block || !BLOCK_NAME.test(block) || !document.getElementById(block)) return null;
        names.add(block);
        found = true;
      }
      if (!found) return null;
    }
    return names.size <= MAX_BLOCKS ? Array.from(names) : null;
  }

  // The blocks of an answer, each a <turbo-stream> that morphs its element; null when one is
  // not one element with its name as id, on this page.
  streamsOf(html, asked) {
    const answer = new DOMParser().parseFromString(html, "text/html");
    const streams = [];
    for (const template of answer.querySelectorAll("template[data-rwfw-block]")) {
      const name = template.getAttribute("data-rwfw-block");
      if (!BLOCK_NAME.test(name) || !asked.includes(name) || !document.getElementById(name)) return null;
      const nodes = Array.from(template.content.childNodes);
      const element = template.content.firstElementChild;
      const alone =
        template.content.childElementCount === 1 &&
        nodes.every((node) => node === element || (node.nodeType === Node.TEXT_NODE && !node.textContent.trim()));
      if (!alone || element.id !== name || element.localName === "script") return null;
      // A <turbo-stream> would run the block's scripts, which the page's morph leaves inert.
      for (const script of element.querySelectorAll("script")) script.remove();
      const stream = document.createElement("turbo-stream");
      stream.setAttribute("action", "replace");
      stream.setAttribute("method", "morph");
      stream.setAttribute("target", name);
      const content = document.createElement("template");
      content.content.append(document.importNode(element, true));
      stream.append(content);
      streams.push(stream);
    }
    return streams.length ? streams : null;
  }

  // Morph each block, protecting the field in focus and what was typed as the page's refresh
  // does; resolves when every one is done.
  applyBlocks(streams) {
    return Promise.all(
      streams.map(
        (stream) =>
          new Promise((resolve) => {
            const cap = setTimeout(() => {
              this.applying = false;
              resolve();
            }, APPLY_MS);
            stream.addEventListener(
              "turbo:before-stream-render",
              (event) => {
                const render = event.detail.render;
                event.detail.render = async (element) => {
                  this.applying = true;
                  try {
                    await render(element);
                  } finally {
                    this.applying = false;
                    clearTimeout(cap);
                    resolve();
                  }
                };
              },
              { once: true },
            );
            document.body.append(stream);
          }),
      ),
    );
  }

  // Whether a form is in flight; one past `SUBMIT_MS` no longer counts.
  sending(now) {
    for (const [form, at] of this.submitting) {
      if (now - at >= SUBMIT_MS) this.submitting.delete(form);
    }
    return this.submitting.size > 0;
  }

  tick(connection, event) {
    if (!this.known(connection)) return;
    this.adopt(event.lastEventId);
  }

  stop(connection, event) {
    if (!this.known(connection)) return;
    let data = {};
    try {
      data = JSON.parse(event.data);
    } catch {
      data = { reason: "renew", retry: 1000 };
    }
    log("stopped:", data.reason, data);
    if (connection === this.current && this.pending) {
      // The old set stopped while the new one opens.
      this.close(connection);
      this.current = null;
      return;
    }
    this.closeAll();
    this.stopped = { reason: data.reason, names: connection.names, texts: connection.texts, tags: connection.tags };
    const retry = Number(data.retry) || 1000;
    switch (data.reason) {
      case "invalid":
        if (data.key) this.keyReload();
        else console.error("[rwfw-stream] the server refused the stream's tokens or origin; it stays closed until they change");
        break;
      case "full":
      case "renew":
        this.retryTimer = setTimeout(() => {
          this.stopped = null;
          this.reopen("retry");
        }, retry);
        break;
      default:
        // `signed_out` waits for another session, `denied` for a navigation.
        break;
    }
  }

  // Tokens of another key (the secret changed, or a restart without one): new tokens come with
  // the page, at most once a tab in ten minutes.
  keyReload() {
    let last = 0;
    try {
      last = Number(sessionStorage.getItem(STORE + "key")) || 0;
      if (Date.now() - last < KEY_RELOAD_MS) {
        console.error("[rwfw-stream] the stream's tokens are of another key again; no reload for 10 minutes");
        return;
      }
      sessionStorage.setItem(STORE + "key", String(Date.now()));
    } catch {
      // Storage refused: reload anyway.
    }
    this.reloadFrames({ all: true, channels: [] });
    this.refreshOwed = true;
    this.refresh();
  }

  failed(connection) {
    if (!this.known(connection)) return;
    const lived = connection.openedAt ? Date.now() - connection.openedAt : 0;
    this.close(connection);
    if (connection === this.pending) this.pending = null;
    else this.current = null;
    // The new set, still opening, takes over from the old one that failed.
    if (this.pending) return;
    // A new set that failed tries again; the old one listens meanwhile.
    if (!this.current) this.mark(false);
    // It reconnects itself, so the browser does not send a Last-Event-ID this script does not
    // control.
    if (lived >= 60000) this.backoff = 1000;
    const wait = jitter(this.backoff, 0.3);
    this.backoff = Math.min(this.backoff * 2, 30000);
    clearTimeout(this.retryTimer);
    this.retryTimer = setTimeout(() => this.reopen("retry"), wait);
  }

  stall(connection) {
    if (!this.known(connection) || connection.live) return;
    console.warn("[rwfw-stream] the stream did not open in 10 s; a proxy may hold it (docs/STREAMS.md, \"Proxies\")");
    for (const element of this.elements) element.setAttribute("stalled", "");
    this.failed(connection);
  }

  close(connection) {
    clearTimeout(connection.stall);
    clearTimeout(connection.swap);
    connection.source.close();
  }

  closeAll() {
    if (this.current) this.close(this.current);
    if (this.pending) this.close(this.pending);
    this.current = null;
    this.pending = null;
    this.mark(false);
  }

  mark(connected) {
    for (const element of this.elements) {
      if (connected) {
        element.setAttribute("connected", "");
        element.removeAttribute("stalled");
      } else {
        element.removeAttribute("connected");
      }
    }
  }

  visibility() {
    clearTimeout(this.hiddenTimer);
    if (document.visibilityState === "hidden") {
      // Closed tabs do not count against the six connections of HTTP/1.1.
      this.hiddenTimer = setTimeout(() => {
        if (this.current || this.pending) {
          this.closeAll();
          this.closedHidden = true;
        }
      }, this.hide * 1000);
      return;
    }
    if (this.closedHidden) {
      this.closedHidden = false;
      this.reopen("back");
    } else if (this.stopped?.reason === "full") {
      this.stopped = null;
      this.reopen("retry");
    }
  }

  // GET the page and apply it, after the visit and the forms in course; a failure keeps the page
  // and tries again.
  async refresh() {
    clearTimeout(this.refreshTimer);
    if (this.visiting || this.refreshing) {
      this.refreshOwed = true;
      return;
    }
    const now = Date.now();
    if (this.sending(now)) {
      this.refreshOwed = true;
      const oldest = Math.min(...this.submitting.values());
      this.refreshTimer = setTimeout(() => this.refresh(), oldest + SUBMIT_MS - now);
      return;
    }
    if (now < this.pausedUntil) {
      this.refreshTimer = setTimeout(() => this.refresh(), this.pausedUntil - now);
      return;
    }
    this.refreshes = this.refreshes.filter((at) => now - at < BREAKER.windowMs);
    if (this.refreshes.length >= BREAKER.count) {
      this.pausedUntil = now + BREAKER.pauseMs;
      console.warn("[rwfw-stream] more than 5 refreshes in 10 s: they pause for 30 s. A GET may publish on a channel this page listens to; GET does not publish (docs/STREAMS.md)");
      this.refreshTimer = setTimeout(() => this.refresh(), BREAKER.pauseMs);
      return;
    }
    this.refreshes.push(now);
    this.refreshOwed = false;
    this.refreshing = true;
    const owed = this.owed;
    const batch = this.takeBatch();
    const blocks = this.blocksFor(batch);
    const generation = this.generation;
    let again = false;
    try {
      const headers = { Accept: "text/html, application/xhtml+xml", "X-Rwfw-Refresh": "1" };
      if (blocks) headers["X-Rwfw-Block"] = blocks.join(" ");
      // The key of the flash this page showed: the server shows it again (docs/STREAMS.md).
      const flash = document.querySelector("rwfw-stream[flash]")?.getAttribute("flash");
      if (flash) headers["X-Rwfw-Flash"] = flash;
      const response = await fetch(location.href, { headers, credentials: "same-origin" });
      if (response.status >= 500) throw new Error(`HTTP ${response.status}`);
      const html = await response.text();
      this.refreshBackoff = 1000;
      if (this.visiting || this.generation !== generation) {
        // The person went somewhere or sent a form meanwhile: that page is newer, and the
        // refresh is still owed on it.
        this.oweAgain(batch);
        again = !this.visiting;
        return;
      }
      if (blocks && response.headers.has("X-Rwfw-Block")) {
        const streams = response.redirected ? null : this.streamsOf(html, blocks);
        if (!streams) {
          if (LOCAL) console.warn("[rwfw-stream] the blocks of a refresh are not one element each with the block's name as id; the page refreshes whole (docs/STREAMS.md, \"Blocks\")");
          this.oweAgain({ all: true, channels: [] });
          again = true;
          return;
        }
        await this.applyBlocks(streams);
        this.watermark = Math.max(this.watermark, owed);
        this.fresh = Math.max(this.fresh, owed);
        again = this.refreshOwed;
        return;
      }
      this.applying = true;
      this.watermark = Math.max(this.watermark, owed);
      window.Turbo.visit(response.url, {
        action: "replace",
        shouldCacheSnapshot: false,
        response: { statusCode: response.status, redirected: response.redirected, responseHTML: html },
      });
    } catch (error) {
      log("the refresh failed; the page stays and tries again:", error);
      this.oweAgain(batch);
      this.refreshTimer = setTimeout(() => this.refresh(), jitter(this.refreshBackoff, 0.3));
      this.refreshBackoff = Math.min(this.refreshBackoff * 2, 30000);
    } finally {
      this.refreshing = false;
      // Owed again: the answer was stale, the blocks did not fit, or another came meanwhile. A `return` in the `try` comes through here too.
      if (again) this.refresh();
    }
  }
}

// One manager a document, whichever version of this script loaded first.
function manager() {
  if (!window.__rwfwStreams) window.__rwfwStreams = new Manager();
  return window.__rwfwStreams;
}

class RwfwStream extends HTMLElement {
  static get observedAttributes() {
    return ["channel"];
  }

  // No constructor: Turbo's snapshots clone the element, and a clone must not register.
  connectedCallback() {
    manager().add(this);
  }

  disconnectedCallback() {
    manager().remove(this);
  }

  attributeChangedCallback(_name, before, after) {
    if (this.isConnected && before !== null && before !== after) manager().schedule();
  }
}

if (!customElements.get("rwfw-stream")) customElements.define("rwfw-stream", RwfwStream);
