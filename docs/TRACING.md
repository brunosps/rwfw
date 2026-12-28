# Counting queries and tracing

Every request has a number. The log carries it, the jobs the request enqueues keep it, and with one line of
config the times go to a tool that speaks OpenTelemetry, such as Jaeger or Grafana Tempo. The same record counts
how many times the request went to the database.

## Counting, in the tests

```rust
app.get("/orders").await
    .assert_ok()
    .assert_queries_at_most(6)
    .assert_no_repeated_queries();
```

`assert_no_repeated_queries` fails when a statement ran 5 times or more: a query for each row of a list. The
failure lists the statements, how often each ran and the time. `queries()` gives the number.

- Every statement counts, RWFW's own too (the session, the permissions, the tenant): they all cost a trip.
  `BEGIN`, `COMMIT` and what goes through `execute_unprepared` do not count, because SeaORM does not tell of
  them.
- Two statements are the same when their text is, whatever the values, a value written in the text included.
- Up to 1000 plain jobs of a batch or of `enqueue_many_in` go in one statement. Those under a rule (`unique`,
  `debounce`, `throttle`) go in one or more for each key, and count that many times.
- What a task of the app's own (`tokio::spawn`) runs is not counted, nor what a body does after the answer
  began: a live page, a file sent in parts.
- `/health`, the static files and the live reload are not measured, and these asserts say so.

With nothing sent, the count and the number cost about 0.05 ms a request, measured on a page that takes 0.8 ms.

## Counting, in development

With `RWFW_ENV=development`, and nothing to turn on:

- the log warns, once for each route and statement, when a statement ran 5 times or more in a request or a job;
- each answer has a `Server-Timing` header with the number of queries and their time, which the browser shows in
  the timing of the request.

## The number

The lines of the log are inside `request{trace=… method=… route=…}`, in every environment, and those of a job have
the same `trace` in `job{…}`. Searching for one number shows a request and every job that came from it.

```rust
if let Some(trace) = rwfw_core::trace::current() {
    trace.id();            // "4bf92f3577b34da6a3ce929d0e0e4736"
    trace.traceparent();   // the header for a call to another service
}
```

- A job keeps the number of whoever enqueued it: each attempt, the steps of a chain, the members of a batch and
  the jobs it enqueues itself. A job of the scheduler, or of a command, starts a number of its own at its first
  attempt. `rwfw jobs show <id>` shows it, in `trace`.
- With `debounce`, and with a `throttle` that merges, the job has the number of the last call.
- `current()` is `None` in a task the app spawned.
- A `traceparent` that comes with a request is ignored: any visitor could choose the number.

## Sending

Off until the app says where:

```yaml
trace:
  endpoint: "http://localhost:4318"   # nothing leaves the process without it
  service: "my-app"                   # the executable's name, by default
  sample: 1.0                         # 0.1 sends one request in ten
  headers: {}                         # what the collector asks for; a password comes from the environment
  tenant: false                       # true sends the tenant's id too
```

The spans go to `<endpoint>/v1/traces`, as OTLP over HTTP in JSON. To see them on your machine:

```bash
docker run --rm -p 16686:16686 -p 4318:4318 jaegertracing/jaeger:latest
RWFW__TRACE__ENDPOINT=http://localhost:4318 rwfw dev   # and open http://localhost:16686
```

The tool shows the request, its queries and the jobs it enqueued on one time line.

**A header from the environment:** `RWFW__TRACE__HEADERS__X_API_KEY=…` sends `x-api-key`: a `_` in the name is a
`-`. With `http://` to another machine, the boot warns that the headers go in plain text.

### What leaves, and what does not

| Leaves | Never leaves |
|---|---|
| the method and the route's pattern (`/auth/link/{token}`) | the path with its values, and the parameters of the URL |
| the status, and whether it failed | the text of an error, which stays in the log under the same number |
| the text of each `SELECT`, `INSERT`, `UPDATE`, `DELETE` and `WITH`, with `$1` or `?` where the values go; of the other statements, the first word | the values |
| the job's name, queue, id, attempt and end | the job's args |
| the tenant's id, only with `trace.tenant: true` | the user and the address of the client |

- A value written in the text of a statement becomes `?`. When RWFW is not sure where the value ends, only the
  verb goes (`SELECT`).
- The names of the tables and of their schemas go. An app with a schema for each customer sends the customer's
  schema, with `trace.tenant` off too.
- SQLite takes a text in double quotes as a value, so there a name in double quotes goes only where a value cannot
  be: `RETURNING "id"` goes as `RETURNING ?`.
- The tenant's id may be a name. Turn `trace.tenant` on when whoever runs the tool may know who the customers
  are.

### How it is sent

- A request never waits for the collector and never fails by it. The spans wait in a queue with a ceiling and go
  out in batches, every 5 seconds or sooner.
- With the queue full or the collector down, spans are dropped, and the log says how many, at most once a minute.
  It tries again only when the collector answers 408, 429, 502, 503 or 504, or not at all, and waits what a
  `Retry-After` asks, up to 10 minutes.
- The sample is taken once, in the request, and its jobs follow it.
- Up to 200 queries of a request, or of a job, go one by one; `rwfw.db.queries` has the number of them all.
- At the shutdown, the process sends what is left, for up to 5 seconds: `stop_grace_period` counts them
  ([DISTRIBUTION.md](DISTRIBUTION.md)). A program that ends the process itself calls `rwfw_core::trace::flush`.
- A collector on the same machine is called without `HTTP_PROXY`.
- An `endpoint` that is not a URL, or a `sample` out of 0 to 1, stops the boot.

## Limits

- An app that calls `set_metric_callback` on RWFW's connection takes the place of this count, which then says 0.
- The app cannot yet add spans of its own, and calls to other services are not measured.
- There are no metrics (counters, gauges): most tools make them from the spans.
