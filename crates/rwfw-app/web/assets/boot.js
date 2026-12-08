// Boots Turbo + Stimulus for every page. Loaded from base.html.j2 as an
// external module so the CSP needs no 'unsafe-inline' for scripts.
//
// The framework's files import by the served path (/vendor/..., /assets/...),
// which works with and without an import map; the one the layout writes gives
// each path its version. App controllers do the same for Stimulus
// (`import { Controller } from "/vendor/stimulus.min.js"`) and import a package
// `rwfw vendor add` brought by its name (`import { Chart } from "chart.js"`).
import "/vendor/turbo.min.js"
import { Application } from "/vendor/stimulus.min.js"
import ReactiveController from "/assets/reactive.js"
import LazyController from "/assets/lazy.js"
import PollController from "/assets/poll.js"
import PrecognitionController from "/assets/precognition.js"

window.Stimulus = Application.start()
window.Stimulus.register("reactive", ReactiveController)
window.Stimulus.register("lazy", LazyController)
window.Stimulus.register("poll", PollController)
window.Stimulus.register("precognition", PrecognitionController)
