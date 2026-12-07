import { Controller } from "/vendor/stimulus.min.js"

// <x-poll>: reloads the <turbo-frame> around this element every `every` milliseconds.
//
// - Nothing is requested while the tab is hidden; back on the tab, a reload that is due runs at once.
// - The next wait starts when an answer arrives, and a frame that is already loading is left alone,
//   so there is never more than one request at a time.
// - A failure keeps the content and doubles the wait, up to five minutes; a success goes back to
//   `every`.
// - The time of the last answer is kept in `data-poll-at`, which travels with Turbo's cache snapshot:
//   a page restored from history reloads at once when it is due.
// - The server stops the polling by rendering the frame without this element (`until` in the
//   component); the controller disconnects with it.
const MAX_WAIT = 5 * 60 * 1000

export default class extends Controller {
  static values = { every: Number }

  connect() {
    this.frame = this.element.closest("turbo-frame")
    if (!this.frame) {
      console.error("poll: the controller must sit inside a <turbo-frame>")
      return
    }
    if (!(this.everyValue >= 1000)) {
      console.error(`poll: <turbo-frame id="${this.frame.id}"> has an interval below one second`)
      return
    }
    this.failures = 0
    this.element.dataset.pollAt ??= String(Date.now())
    this.holdFirstLoad()

    this.listeners = [
      [this.frame, "turbo:before-fetch-response", (event) => this.response(event)],
      [this.frame, "turbo:fetch-request-error", (event) => this.failed(`the request failed: ${event.detail.error}`)],
      [this.frame, "turbo:frame-missing", (event) => this.missing(event)],
      [this.frame, "turbo:frame-load", () => this.succeeded()],
    ].map(([target, name, handler]) => {
      const listener = (event) => {
        if (event.target === this.frame) handler(event)
      }
      target.addEventListener(name, listener)
      return [target, name, listener]
    })
    const onVisibility = () => this.visibilityChanged()
    document.addEventListener("visibilitychange", onVisibility)
    this.listeners.push([document, "visibilitychange", onVisibility])

    this.wait(this.remaining)
  }

  // With content already in the page, the component renders the frame `disabled`: a frame with
  // `src` loads as soon as Turbo sees it, and a `complete` attribute from the server does not stop
  // that. Marked `complete` first, the frame stays as it is when it is turned back on, and the
  // first reload comes from the timer.
  holdFirstLoad() {
    if (!this.frame.hasAttribute("disabled")) return
    customElements.whenDefined("turbo-frame").then(() => {
      this.frame.setAttribute("complete", "")
      this.frame.removeAttribute("disabled")
    })
  }

  disconnect() {
    clearTimeout(this.timer)
    for (const [target, name, listener] of this.listeners || []) {
      target.removeEventListener(name, listener)
    }
    this.listeners = []
  }

  get delay() {
    if (this.failures === 0) return this.everyValue
    return Math.max(this.everyValue, Math.min(this.everyValue * 2 ** this.failures, MAX_WAIT))
  }

  get remaining() {
    return Number(this.element.dataset.pollAt) + this.delay - Date.now()
  }

  get paused() {
    return document.hidden || document.documentElement.hasAttribute("data-turbo-preview")
  }

  wait(ms) {
    clearTimeout(this.timer)
    if (this.paused) return
    this.timer = setTimeout(() => this.tick(), Math.max(0, ms))
  }

  tick() {
    if (this.paused) return
    // A fallback: the answer reschedules from its own time. If no answer event comes (a request
    // that Turbo cancelled), this wait still keeps the polling going.
    this.wait(this.delay)
    if (!this.frame.hasAttribute("busy")) this.frame.reload()
  }

  visibilityChanged() {
    if (document.hidden) {
      clearTimeout(this.timer)
    } else {
      this.wait(this.remaining)
    }
  }

  response(event) {
    const response = event.detail.fetchResponse
    if (response.succeeded && response.isHTML) return
    event.preventDefault()
    this.failed(`the server answered ${response.statusCode} ${response.contentType || ""}`.trim())
  }

  missing(event) {
    event.preventDefault()
    this.failed(`the response has no <turbo-frame id="${this.frame.id}">`)
  }

  succeeded() {
    this.failures = 0
    this.answered()
  }

  failed(reason) {
    this.failures += 1
    console.warn(`<x-poll id="${this.frame.id}">: ${reason}; trying again in ${Math.round(this.delay / 1000)}s`)
    this.answered()
  }

  answered() {
    if (!this.element.isConnected) return
    this.element.dataset.pollAt = String(Date.now())
    this.wait(this.delay)
  }
}
