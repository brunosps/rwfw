//! A request to the test app, sent in memory through every layer.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use axum::body::{Body, Bytes};
use axum::http::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST, REFERER, SET_COOKIE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request};
use tower::Service;

use super::TestApp;
use super::response::TestResponse;
use crate::view::turbo::TURBO_STREAM_CONTENT_TYPE;

/// The host every test request names.
pub(crate) const HOST_NAME: &str = "localhost";

/// A request being built; `.await` sends it.
#[must_use = "a request does nothing until it is awaited"]
pub struct TestRequest {
    app: TestApp,
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Bytes,
    csrf: bool,
    csrf_in_body: bool,
    no_host: bool,
    cookies: bool,
    multipart: Option<Multipart>,
    peer: std::net::SocketAddr,
}

/// The address a test request comes from by default: TEST-NET-1, not a trusted proxy.
const DEFAULT_PEER: [u8; 4] = [192, 0, 2, 10];

impl TestRequest {
    pub(crate) fn new(app: TestApp, method: Method, path: &str) -> Self {
        Self {
            app,
            method,
            path: path.to_string(),
            headers: HeaderMap::new(),
            body: Bytes::new(),
            csrf: true,
            csrf_in_body: false,
            no_host: false,
            cookies: true,
            multipart: None,
            peer: std::net::SocketAddr::from((DEFAULT_PEER, 40000)),
        }
    }

    /// Come from the address `ip` (`192.0.2.10` by default), as the socket the server sees.
    /// With `10.0.0.1`, a trusted proxy, and an `X-Forwarded-For` header, it goes through the
    /// proxy.
    #[track_caller]
    pub fn from_ip(mut self, ip: &str) -> Self {
        let ip: std::net::IpAddr = ip
            .parse()
            .unwrap_or_else(|error| panic!("from_ip: {ip:?} is not an IP address: {error}"));
        self.peer = std::net::SocketAddr::new(ip, 40000);
        self
    }

    /// A form body, `application/x-www-form-urlencoded`: a slice of pairs or a struct. A
    /// repeated name is a list.
    #[track_caller]
    pub fn form<T: serde::Serialize + ?Sized>(self, fields: &T) -> Self {
        let body = serde_urlencoded::to_string(fields)
            .unwrap_or_else(|error| panic!("the form fields do not encode: {error}"));
        self.body(body, "application/x-www-form-urlencoded")
    }

    /// A JSON body; it also asks for JSON back, as an API client does.
    #[track_caller]
    pub fn json<T: serde::Serialize + ?Sized>(self, value: &T) -> Self {
        let body = serde_json::to_vec(value)
            .unwrap_or_else(|error| panic!("the JSON body does not encode: {error}"));
        self.body(body, "application/json")
            .header(ACCEPT.as_str(), "application/json")
    }

    /// Any body, with its `Content-Type`.
    pub fn body(mut self, body: impl Into<Bytes>, content_type: &str) -> Self {
        self.body = body.into();
        self.multipart = None;
        self.header(CONTENT_TYPE.as_str(), content_type)
    }

    /// A `multipart/form-data` body, with its `Content-Length`, for a `storage::Form`:
    /// `.multipart(Multipart::new().text("title", "x").file("attachment", "a.pdf",
    /// "application/pdf", bytes))`. The CSRF token goes in the header, as Turbo sends it;
    /// [`csrf_in_body`](Self::csrf_in_body) sends it as a form without JavaScript does.
    pub fn multipart(mut self, multipart: Multipart) -> Self {
        self.multipart = Some(multipart);
        self
    }

    /// Send the CSRF token in the body and not in the header, as a form posted without Turbo:
    /// the first part `_csrf` of a [`multipart`](Self::multipart) body, or a `_csrf` field of a
    /// [`form`](Self::form) one. The token is the jar's, as for the header.
    pub fn csrf_in_body(mut self) -> Self {
        self.csrf_in_body = true;
        self
    }

    /// Send no `Host` header, as an HTTP/1.0 client does. By default a request names
    /// `localhost`, or the host of an absolute URL (`app.get("http://a.example.com/x")`);
    /// `.header("host", ..)` names another host.
    pub fn without_host(mut self) -> Self {
        self.no_host = true;
        self
    }

    /// Set a header, replacing one of the same name.
    #[track_caller]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        let name = HeaderName::from_bytes(name.as_bytes())
            .unwrap_or_else(|error| panic!("bad header name {name:?}: {error}"));
        let value = HeaderValue::from_str(value)
            .unwrap_or_else(|error| panic!("bad value for header {name}: {error}"));
        self.headers.insert(name, value);
        self
    }

    /// Come from `path`: the `Referer` a form's page sends, which a validation error goes
    /// back to.
    pub fn from(self, path: &str) -> Self {
        let referer = format!("http://{HOST_NAME}{path}");
        self.header(REFERER.as_str(), &referer)
    }

    /// Ask for the Turbo Frame `id`, as a link inside it does.
    pub fn turbo_frame(self, id: &str) -> Self {
        self.header("turbo-frame", id)
    }

    /// Ask for the blocks `names`, as a live page's refresh does (`stream.js`): the headers
    /// `X-Rwfw-Refresh: 1` and `X-Rwfw-Block: a b`. See [`TestResponse::block`].
    ///
    /// [`TestResponse::block`]: super::response::TestResponse::block
    pub fn blocks(self, names: &[&str]) -> Self {
        self.header("x-rwfw-refresh", "1")
            .header("x-rwfw-block", &names.join(" "))
    }

    /// Accept a turbo-stream, as Turbo does when it submits a form.
    pub fn accept_turbo_stream(self) -> Self {
        let accept = format!(
            "{}, text/html, application/xhtml+xml",
            TURBO_STREAM_CONTENT_TYPE
                .split(';')
                .next()
                .unwrap_or(TURBO_STREAM_CONTENT_TYPE)
        );
        self.header(ACCEPT.as_str(), &accept)
    }

    /// Ask for JSON.
    pub fn accept_json(self) -> Self {
        self.header(ACCEPT.as_str(), "application/json")
    }

    /// Come as a program with an API token, a [`TestToken`](super::TestToken) or its value:
    /// `Authorization: Bearer`, and neither the jar's cookies nor a CSRF token, which a program
    /// does not have. A cookie the test wants next to it goes with
    /// [`header`](Self::header)`("cookie", ..)`.
    #[track_caller]
    pub fn bearer(mut self, token: impl AsRef<str>) -> Self {
        self.csrf = false;
        self.cookies = false;
        self.header("authorization", &format!("Bearer {}", token.as_ref()))
    }

    /// Send no CSRF token. A form post then gets 403.
    pub fn without_csrf(mut self) -> Self {
        self.csrf = false;
        self
    }

    /// Send the request through the app's layers and router.
    pub async fn send(self) -> TestResponse {
        let Self {
            app,
            method,
            path,
            mut headers,
            mut body,
            csrf,
            csrf_in_body,
            no_host,
            cookies,
            multipart,
            peer,
        } = self;

        let now = app.now();
        if no_host {
            headers.remove(HOST);
        } else if !headers.contains_key(HOST) {
            // An absolute URL names its host, as a browser sends it: the host routers of
            // `RwfwApp::host` see that one, not `localhost`.
            let named = path.parse::<axum::http::Uri>().ok().and_then(|uri| {
                let host = uri.host()?.to_string();
                let host = match uri.port_u16() {
                    Some(port) => format!("{host}:{port}"),
                    None => host,
                };
                HeaderValue::from_str(&host).ok()
            });
            headers.insert(
                HOST,
                named.unwrap_or_else(|| HeaderValue::from_static(HOST_NAME)),
            );
        }
        let in_body = csrf && csrf_in_body && is_mutating(&method);
        if let Some(mut multipart) = multipart {
            if in_body {
                let token = jar_token(&app, now);
                multipart
                    .parts
                    .insert(0, Part::text(crate::csrf::CSRF_FIELD, &token));
            }
            let boundary = format!("rwfw-test-{}", uuid::Uuid::new_v4().simple());
            body = Bytes::from(multipart.encode(&boundary));
            let content_type = format!("multipart/form-data; boundary={boundary}");
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_str(&content_type).expect("a boundary is a header value"),
            );
            headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
        } else if in_body {
            let token = jar_token(&app, now);
            let field = serde_urlencoded::to_string([(crate::csrf::CSRF_FIELD, token.as_str())])
                .expect("a token encodes");
            body = if body.is_empty() {
                Bytes::from(field)
            } else {
                Bytes::from([field.as_bytes(), b"&", &body].concat())
            };
        }
        if csrf
            && !in_body
            && is_mutating(&method)
            && !headers.contains_key(crate::csrf::CSRF_HEADER)
        {
            let token = jar_token(&app, now);
            headers.insert(
                crate::csrf::CSRF_HEADER,
                HeaderValue::from_str(&token).expect("a hex token is a header value"),
            );
        }
        if cookies && let Some(cookies) = app.jar().header(now) {
            match HeaderValue::from_str(&cookies) {
                Ok(value) => {
                    headers.insert(COOKIE, value);
                }
                Err(error) => panic!("the cookies in the jar are not a header value: {error}"),
            }
        }

        let mut request = Request::builder()
            .method(method.clone())
            .uri(&path)
            .body(Body::from(body))
            .unwrap_or_else(|error| panic!("bad request {method} {path}: {error}"));
        *request.headers_mut() = headers;
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(peer));

        let response = match app.router().call(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let (parts, body) = response.into_parts();

        {
            let now = app.now();
            let mut jar = app.jar();
            for set_cookie in parts.headers.get_all(SET_COOKIE) {
                if let Ok(set_cookie) = set_cookie.to_str() {
                    jar.store(set_cookie, now);
                }
            }
        }
        let body = axum::body::to_bytes(body, usize::MAX)
            .await
            .unwrap_or_else(|error| panic!("reading the body of {method} {path}: {error}"));

        let measured = parts.extensions.get::<crate::trace::Measured>().cloned();
        TestResponse::new(
            app,
            method,
            path,
            parts.status,
            parts.headers,
            body,
            measured,
        )
        .await
    }
}

impl IntoFuture for TestRequest {
    type Output = TestResponse;
    type IntoFuture = Pin<Box<dyn Future<Output = TestResponse> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

/// The jar's CSRF token, made and kept when it has none.
fn jar_token(app: &TestApp, now: chrono::DateTime<chrono::Utc>) -> String {
    let mut jar = app.jar();
    match jar.get(crate::csrf::CSRF_COOKIE, now) {
        Some(token) => token.to_string(),
        None => {
            let token = crate::csrf::generate_token();
            jar.set(crate::csrf::CSRF_COOKIE, &token);
            token
        }
    }
}

/// A `multipart/form-data` body for [`TestRequest::multipart`], its parts in order.
#[derive(Clone, Debug, Default)]
pub struct Multipart {
    parts: Vec<Part>,
}

#[derive(Clone, Debug)]
struct Part {
    name: String,
    filename: Option<String>,
    content_type: Option<String>,
    bytes: Bytes,
}

impl Part {
    fn text(name: &str, value: &str) -> Self {
        Self {
            name: name.to_string(),
            filename: None,
            content_type: None,
            bytes: Bytes::copy_from_slice(value.as_bytes()),
        }
    }
}

impl Multipart {
    pub fn new() -> Self {
        Self::default()
    }

    /// A text field.
    pub fn text(mut self, name: &str, value: &str) -> Self {
        self.parts.push(Part::text(name, value));
        self
    }

    /// A file, with its name and type as a browser sends them.
    pub fn file(
        mut self,
        name: &str,
        filename: &str,
        content_type: &str,
        bytes: impl Into<Bytes>,
    ) -> Self {
        self.parts.push(Part {
            name: name.to_string(),
            filename: Some(filename.to_string()),
            content_type: Some(content_type.to_string()),
            bytes: bytes.into(),
        });
        self
    }

    /// A file input left empty, as a browser sends it: an empty name, `octet-stream`, no byte.
    pub fn no_file(self, name: &str) -> Self {
        self.file(name, "", "application/octet-stream", Bytes::new())
    }

    /// The body, with the escapes browsers write in names (`%22`, `%0D`, `%0A`).
    fn encode(&self, boundary: &str) -> Vec<u8> {
        let escape = |value: &str| {
            value
                .replace('"', "%22")
                .replace('\r', "%0D")
                .replace('\n', "%0A")
        };
        let mut out = Vec::new();
        for part in &self.parts {
            out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            let mut disposition = format!("form-data; name=\"{}\"", escape(&part.name));
            if let Some(filename) = &part.filename {
                disposition.push_str(&format!("; filename=\"{}\"", escape(filename)));
            }
            out.extend_from_slice(format!("Content-Disposition: {disposition}\r\n").as_bytes());
            if let Some(content_type) = &part.content_type {
                out.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
            }
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(&part.bytes);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        out
    }
}

fn is_mutating(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}
