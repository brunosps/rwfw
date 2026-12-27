// A form with `data-once` goes once: a second click would drop the answer to the first, which may be the
// only page with somebody's recovery codes, or the new cookie of the session. After ten seconds the
// person may try again.
const sent = new WeakMap();

document.addEventListener("submit", (event) => {
  const form = event.target;
  if (event.defaultPrevented || !form.hasAttribute("data-once")) return;
  if (event.timeStamp - sent.get(form) < 10_000) event.preventDefault();
  else sent.set(form, event.timeStamp);
});
