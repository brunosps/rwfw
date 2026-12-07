import { Controller } from "/vendor/stimulus.min.js"

// <x-lazy>: a <turbo-frame loading="lazy"> whose skeleton gives way to the `error` slot when the
// load fails. Without this, an error that is not HTML (rwfw's AppError answers JSON) leaves the
// skeleton on screen for good, and HTML without the frame shows Turbo's "Content missing".
// A failure after the first load, such as a reload during a page morph, keeps what is there.
export default class extends Controller {
  static targets = ["error"]

  connect() {
    this.listeners = [
      ["turbo:before-fetch-response", (event) => this.response(event)],
      ["turbo:fetch-request-error", (event) => this.failed(`the request failed: ${event.detail.error}`)],
      ["turbo:frame-missing", (event) => this.missing(event)],
    ].map(([name, handler]) => {
      const listener = (event) => {
        if (event.target === this.element) handler(event)
      }
      this.element.addEventListener(name, listener)
      return [name, listener]
    })
  }

  disconnect() {
    for (const [name, listener] of this.listeners) this.element.removeEventListener(name, listener)
  }

  response(event) {
    const response = event.detail.fetchResponse
    if (response.succeeded && response.isHTML) return
    event.preventDefault()
    this.failed(`the server answered ${response.statusCode} ${response.contentType || ""}`.trim())
  }

  missing(event) {
    event.preventDefault()
    this.failed(`the response has no <turbo-frame id="${this.element.id}">`)
  }

  failed(reason) {
    console.error(`<x-lazy id="${this.element.id}">: ${reason}`)
    if (this.hasErrorTarget) {
      this.element.replaceChildren(this.errorTarget.content.cloneNode(true))
    }
  }
}
