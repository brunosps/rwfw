import { Controller } from "/vendor/stimulus.min.js"

// <form data-controller="precognition">: live validation. The form sends itself with
// `Precognition: true` and the route's #[input] answers with the validation alone (204, or 422
// with the errors); the handler does not run. See docs/FRONTEND.md, "Live validation".
//
// - A field is validated when the user leaves it changed (its `change` event; for a select, a
//   checkbox or a radio, as soon as it changes). While a field shows an error, typing in it
//   validates again after a short wait, so the error goes as soon as it is fixed.
// - Only the fields the user touched are validated (`Precognition-Validate-Only`), and only they
//   show errors. A field that came back from the server with an error (aria-invalid) is touched.
// - The whole form goes, like the submit, without its files. One request at a time: a new one
//   cancels the one before.
// - The error goes in the element marked `data-precognition-error-for="<field name>"` (its
//   `[data-precognition-message]`, or itself), which is hidden when empty. The field gets
//   `aria-invalid`, and its classes swap between `data-invalid-class` and `data-valid-class`.
// - A route that does not answer as precognitive (no #[input]) turns the controller off for the
//   form, with an error in the console.
// - The submit is not touched: it goes as without the controller.
const RETRY_WAIT = 400

export default class extends Controller {
  connect() {
    const method = (this.element.getAttribute("method") || "get").toLowerCase()
    if (method === "get" || method === "dialog") {
      console.error("precognition: the form must post to an #[input] route")
      return
    }
    this.touched = new Set()
    for (const field of this.element.elements) {
      if (field.name && field.getAttribute("aria-invalid") === "true") this.touched.add(field.name)
    }
    this.listeners = [
      ["change", (event) => this.changed(event)],
      ["input", (event) => this.typed(event)],
      ["submit", () => this.cancel()],
    ].map(([name, handler]) => {
      this.element.addEventListener(name, handler)
      return [name, handler]
    })
  }

  disconnect() {
    this.cancel()
    for (const [name, handler] of this.listeners || []) {
      this.element.removeEventListener(name, handler)
    }
    this.listeners = []
  }

  changed(event) {
    const name = this.nameOf(event.target)
    if (!name) return
    this.touched.add(name)
    this.validate()
  }

  typed(event) {
    const name = this.nameOf(event.target)
    if (!name || !this.showsError(name)) return
    // The error may have come after connect, in a page that refreshed in place.
    this.touched.add(name)
    clearTimeout(this.timer)
    this.timer = setTimeout(() => this.validate(), RETRY_WAIT)
  }

  nameOf(field) {
    if (this.off || !field || !field.name || field.form !== this.element) return null
    if (field.type === "file" || field.type === "hidden" || field.type === "submit") return null
    return field.name
  }

  showsError(name) {
    return this.fields(name).some((field) => field.getAttribute("aria-invalid") === "true")
  }

  cancel() {
    clearTimeout(this.timer)
    this.request?.abort()
    this.request = null
  }

  async validate() {
    if (this.off || this.touched.size === 0) return
    this.cancel()
    const request = new AbortController()
    this.request = request
    const only = [...this.touched]

    const body = new URLSearchParams()
    for (const [name, value] of new FormData(this.element)) {
      if (typeof value === "string") body.append(name, value)
    }
    const headers = {
      Precognition: "true",
      "Precognition-Validate-Only": only.join(","),
      Accept: "application/json",
    }
    const token = document.querySelector('meta[name="csrf-token"]')?.content
    if (token) headers["X-CSRF-Token"] = token

    let response
    try {
      response = await fetch(this.url, {
        method: "POST",
        headers,
        body,
        credentials: "same-origin",
        redirect: "manual",
        signal: request.signal,
      })
    } catch (error) {
      if (error.name !== "AbortError") console.warn(`precognition: the request failed: ${error}`)
      return
    }
    if (request !== this.request) return

    if (response.headers.get("Precognition") !== "true") {
      this.request = null
      // A success or the 415 of Form/Json: the route has no #[input]. Anything else (the login,
      // an error page) is left alone.
      if (response.ok || response.status === 415) {
        console.error(
          `precognition: ${this.url} did not answer as precognitive; the route needs ` +
            "an #[input], or the form should not have data-controller=\"precognition\"",
        )
        this.off = true
      }
      return
    }
    let errors = null
    if (response.status === 204) {
      errors = {}
    } else if (response.status === 422) {
      try {
        errors = (await response.json()).errors || {}
      } catch {
        return
      }
    }
    // A newer request may have started while the body was read.
    if (request !== this.request) return
    this.request = null
    if (errors) this.show(only, errors)
  }

  show(names, errors) {
    for (const name of names) {
      const message = firstMessage(errors, name)
      for (const field of this.fields(name)) {
        if (message) field.setAttribute("aria-invalid", "true")
        else field.removeAttribute("aria-invalid")
        swap(field, message ? field.dataset.validClass : field.dataset.invalidClass,
          message ? field.dataset.invalidClass : field.dataset.validClass)
      }
      const place = this.element.querySelector(`[data-precognition-error-for="${CSS.escape(name)}"]`)
      if (place) {
        const text = place.querySelector("[data-precognition-message]") || place
        text.textContent = message || ""
        place.hidden = !message
      }
    }
  }

  // The form's `action`, read from the attribute: a field named "action" hides the property.
  get url() {
    return new URL(this.element.getAttribute("action") || window.location.href, window.location.href).href
  }

  fields(name) {
    return [...this.element.elements].filter((field) => field.name === name)
  }
}

// The first message for `name`, else for a field inside it (`author.name`, `tags[0]`).
function firstMessage(errors, name) {
  const first = (messages) => (Array.isArray(messages) ? messages[0] : messages) || null
  if (first(errors[name])) return String(first(errors[name]))
  for (const [field, messages] of Object.entries(errors)) {
    const inside = field.startsWith(name) && [".", "["].includes(field.charAt(name.length))
    if (inside && first(messages)) return String(first(messages))
  }
  return null
}

function swap(field, from, to) {
  const split = (classes) => (classes || "").split(/\s+/).filter(Boolean)
  field.classList.remove(...split(from))
  field.classList.add(...split(to))
}
