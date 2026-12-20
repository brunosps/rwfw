// Dev-only live reload. Loaded by base.html.j2 only when `is_development`.
// Subscribes to the server's file watcher over SSE and either hot-swaps the
// stylesheet (CSS change — no reload, keeps scroll/form state) or reloads the
// page (template/asset change). Hand-written, npm-free, no build step.
//
// The stream closes 5 s after the tab is hidden (HTTP/1.1 allows six
// connections a server, and a live page holds one too) and opens again when the
// tab comes back. The server sends a generation (its start and the changes
// since) at the opening: the page reloads only when it moved, which is also what
// happens after the dev server restarted.
(function () {
  "use strict";

  var HIDDEN_CLOSE_MS = 5000;
  var source = null;
  var generation = null;
  var hiddenTimer = null;

  function connect() {
    source = new EventSource("/__rwfw/livereload");

    source.addEventListener("generation", function (event) {
      if (generation !== null && event.data !== generation) {
        // Something changed while the tab was away, or the server restarted.
        window.location.reload();
        return;
      }
      generation = event.data;
    });

    source.onmessage = function (event) {
      if (event.lastEventId) {
        generation = event.lastEventId;
      }
      if (event.data === "css") {
        swapStylesheets();
      } else {
        reloadPage();
      }
    };

    // EventSource reconnects automatically on error; the generation decides.
  }

  function disconnect() {
    if (source) {
      source.close();
      source = null;
    }
  }

  document.addEventListener("visibilitychange", function () {
    clearTimeout(hiddenTimer);
    if (document.visibilityState === "hidden") {
      hiddenTimer = setTimeout(disconnect, HIDDEN_CLOSE_MS);
    } else if (!source) {
      connect();
    }
  });

  function swapStylesheets() {
    var links = document.querySelectorAll('link[rel="stylesheet"]');
    links.forEach(function (link) {
      var href = link.getAttribute("href");
      if (!href || href.indexOf("/assets/") === -1) {
        return; // only our own stylesheets
      }
      var fresh = link.cloneNode();
      fresh.setAttribute("href", href.split("?")[0] + "?v=" + Date.now());
      // Drop the stale sheet only once the fresh one has loaded — no FOUC.
      fresh.addEventListener("load", function () {
        link.remove();
      });
      link.parentNode.insertBefore(fresh, link.nextSibling);
    });
  }

  function reloadPage() {
    if (window.Turbo && typeof window.Turbo.visit === "function") {
      // Turbo 8 morph: replaces the body, preserving scroll where possible.
      window.Turbo.visit(window.location.href, { action: "replace" });
    } else {
      window.location.reload();
    }
  }

  connect();
})();
