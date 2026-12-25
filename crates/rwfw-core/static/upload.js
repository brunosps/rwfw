// The direct upload of rwfw (docs/specs/r27-storage.md, section 10). For each file: a ticket from
// the app (POST, JSON), then the file to the ticket's URL (XMLHttpRequest, the only one that tells
// the progress of a send), then the ticket's token in a hidden field of the form.
// The listeners are on the document, so a visit of Turbo leaves them working. It uses window.Turbo
// only through the events, and never imports it.

const SELECTOR = "rwfw-upload";
const SOON_MS = 60000;
const LOCAL = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

// The headers a browser sets by itself (Fetch, "forbidden request-header name"): setting them
// does nothing but a console error. `proxy-` and `sec-` are prefixes.
const FORBIDDEN = new Set([
  "accept-charset",
  "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method",
  "connection",
  "content-length",
  "cookie",
  "cookie2",
  "date",
  "dnt",
  "expect",
  "host",
  "keep-alive",
  "origin",
  "referer",
  "set-cookie",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "via",
]);

class UploadError extends Error {}

// The messages of the data-* of the component, for a copy of its template that has none.
const TEXTS = {
  empty: "The file is empty.",
  failed: "The upload failed. Try again.",
  uploading: "Uploading…",
  busy: "Wait for the upload to finish.",
};
const textOf = (el, name) => el.dataset[name] || TEXTS[name];

const states = new WeakMap();
const pending = new WeakMap(); // form -> { submitter }: a save clicked while uploading

function stateOf(el) {
  let state = states.get(el);
  if (!state) {
    state = { gen: 0, busy: false, failed: false, xhr: null, control: null };
    states.set(el, state);
  }
  return state;
}

const fileInput = (el) => el.querySelector('input[type="file"]');
const progressOf = (el) => el.querySelector("progress");
const outputOf = (el) => el.querySelector("output");
const tokensOf = (el) => el.querySelectorAll("input[data-rwfw-upload-token]");

function say(el, text) {
  const output = outputOf(el);
  if (output) output.textContent = text;
}

function csrfToken(el) {
  const meta = document.querySelector('meta[name="csrf-token"]');
  if (meta && meta.content) return meta.content;
  if (LOCAL) console.warn('[rwfw-upload] the layout has no <meta name="csrf-token">: the upload reads the token of its form');
  const form = el.closest("form");
  const field = form && form.querySelector('input[name="_csrf"]');
  return field ? field.value : "";
}

// The first message of `{"errors": {"file": [..]}}`, or "".
function fileError(text) {
  try {
    const message = JSON.parse(text).errors.file[0];
    return typeof message === "string" ? message : "";
  } catch {
    return "";
  }
}

function clearTokens(el) {
  const multiple = fileInput(el).multiple;
  for (const field of tokensOf(el)) {
    if (multiple) field.remove();
    else field.value = "";
  }
}

function addToken(el, token) {
  const input = fileInput(el);
  if (!input.multiple) {
    tokensOf(el)[0].value = token;
    return;
  }
  const field = document.createElement("input");
  field.type = "hidden";
  field.name = el.dataset.name;
  field.value = token;
  field.setAttribute("data-rwfw-upload-token", "");
  el.append(field);
}

async function requestTicket(el, file, signal) {
  const failed = new UploadError(textOf(el, "failed"));
  let response;
  try {
    response = await fetch(el.dataset.url, {
      method: "POST",
      credentials: "same-origin",
      signal,
      headers: {
        "Content-Type": "application/json",
        Accept: "application/json",
        "X-CSRF-Token": csrfToken(el),
      },
      body: JSON.stringify({
        filename: file.name,
        content_type: file.type || "application/octet-stream",
        byte_size: file.size,
      }),
    });
  } catch (error) {
    if (signal.aborted) throw error;
    throw failed;
  }
  if (response.ok) {
    let ticket;
    try {
      ticket = await response.json();
    } catch (error) {
      if (signal.aborted) throw error;
      throw failed;
    }
    if (!ticket || typeof ticket.url !== "string" || typeof ticket.token !== "string") throw failed;
    return ticket;
  }
  if (response.status >= 400 && response.status < 500) {
    let text = "";
    try {
      text = await response.text();
    } catch (error) {
      if (signal.aborted) throw error;
    }
    throw new UploadError(fileError(text) || textOf(el, "failed"));
  }
  throw failed;
}

const expiresSoon = (ticket) => Date.parse(ticket.expires_at) - Date.now() < SOON_MS;

function send(el, state, ticket, file, onProgress) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    state.xhr = xhr;
    xhr.open(ticket.method || "PUT", ticket.url);
    for (const [name, value] of Object.entries(ticket.headers || {})) {
      const lower = name.toLowerCase();
      if (FORBIDDEN.has(lower) || lower.startsWith("proxy-") || lower.startsWith("sec-")) continue;
      try {
        xhr.setRequestHeader(name, value);
      } catch (error) {
        if (LOCAL) console.warn("[rwfw-upload] header skipped:", name, error);
      }
    }
    xhr.upload.onprogress = (event) => {
      if (event.lengthComputable) onProgress(event.loaded / event.total);
    };
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) resolve();
      else reject(new UploadError(fileError(xhr.responseText) || textOf(el, "failed")));
    };
    xhr.onerror = xhr.ontimeout = () => reject(new UploadError(textOf(el, "failed")));
    xhr.onabort = () => reject(new DOMException("aborted", "AbortError"));
    xhr.send(file);
  });
}

// Stops what runs, silently: the run that finds its generation gone says nothing.
function cancel(el) {
  const state = stateOf(el);
  state.gen += 1;
  state.busy = false;
  if (state.control) state.control.abort();
  if (state.xhr) state.xhr.abort();
  state.control = state.xhr = null;
  el.removeAttribute("aria-busy");
  const progress = progressOf(el);
  if (progress) progress.hidden = true;
}

function formBusy(form) {
  return [...form.querySelectorAll(SELECTOR)].some((el) => stateOf(el).busy);
}

function formFailed(form) {
  return [...form.querySelectorAll(SELECTOR)].some((el) => stateOf(el).failed && fileInput(el).multiple);
}

// The last upload ended well: the save that was clicked goes out, with the same button.
function flush(form) {
  if (!form || !pending.has(form) || formBusy(form)) return;
  const { submitter } = pending.get(form);
  pending.delete(form);
  if (!form.isConnected || formFailed(form)) return;
  form.requestSubmit(submitter && submitter.form === form ? submitter : null);
}

async function run(el, input) {
  cancel(el);
  const state = stateOf(el);
  const gen = state.gen;
  const form = el.closest("form");
  state.failed = false;
  clearTokens(el);
  say(el, "");

  const files = [...input.files];
  if (files.length === 0) return;

  state.busy = true;
  el.setAttribute("aria-busy", "true");
  const progress = progressOf(el);
  const names = [];
  try {
    for (const file of files) {
      if (file.size === 0) throw new UploadError(textOf(el, "empty"));
      say(el, `${textOf(el, "uploading")} ${file.name}`);
      if (progress) {
        progress.removeAttribute("value"); // indeterminate until the first byte
        progress.hidden = false;
      }
      state.control = new AbortController();
      let ticket = await requestTicket(el, file, state.control.signal);
      // A ticket that dies before the send ends is of no use: ask for another, twice at most.
      for (let again = 0; again < 2 && expiresSoon(ticket); again += 1) {
        ticket = await requestTicket(el, file, state.control.signal);
      }
      if (state.gen !== gen) return;
      await send(el, state, ticket, file, (fraction) => {
        if (progress && state.gen === gen) progress.value = Math.round(fraction * 100);
      });
      if (state.gen !== gen) return;
      addToken(el, ticket.token);
      names.push(file.name);
    }
  } catch (error) {
    if (state.gen !== gen) return;
    if (!(error instanceof UploadError) && LOCAL) console.warn("[rwfw-upload]", error);
    cancel(el);
    state.failed = true;
    clearTokens(el);
    input.value = "";
    say(el, error instanceof UploadError ? error.message : textOf(el, "failed"));
    if (form) pending.delete(form);
    return;
  }
  cancel(el);
  say(el, names.join(", "));
  flush(form);
}

if (!window.__rwfwUpload) {
  window.__rwfwUpload = true;

  document.addEventListener("change", (event) => {
    const input = event.target;
    if (!(input instanceof HTMLInputElement) || input.type !== "file") return;
    const el = input.closest(SELECTOR);
    if (el) run(el, input);
  });

  // The capture phase: Turbo looks at `defaultPrevented` after it.
  document.addEventListener(
    "submit",
    (event) => {
      const form = event.target;
      if (!(form instanceof HTMLFormElement)) return;
      const uploads = [...form.querySelectorAll(SELECTOR)];
      const busy = uploads.filter((el) => stateOf(el).busy);
      if (busy.length > 0) {
        event.preventDefault();
        pending.set(form, { submitter: event.submitter });
        say(busy[0], textOf(busy[0], "busy"));
      } else if (formFailed(form)) {
        // The error stays on the screen: the person chooses the files again.
        event.preventDefault();
      }
    },
    true,
  );

  // The page goes to Turbo's cache clean: no progress, no busy, no message.
  document.addEventListener("turbo:before-cache", () => {
    for (const el of document.querySelectorAll(SELECTOR)) {
      const state = stateOf(el);
      if (state.busy) {
        cancel(el);
        clearTokens(el);
        fileInput(el).value = "";
        const form = el.closest("form");
        if (form) pending.delete(form);
      }
      state.failed = false;
      el.removeAttribute("aria-busy");
      const progress = progressOf(el);
      if (progress) {
        progress.hidden = true;
        progress.value = 0;
      }
      say(el, "");
    }
  });

  // A file chosen before the module loaded (a slow page, a back with the file kept).
  for (const input of document.querySelectorAll(`${SELECTOR} input[type="file"]`)) {
    if (input.files && input.files.length > 0) run(input.closest(SELECTOR), input);
  }
}
