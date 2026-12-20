//! A request to the test app, sent in memory through every layer.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use axum::body::{Body, Bytes};
use axum::http::header::{ACCEPT, CONTENT_TYPE, COOKIE, HOST, REFERER, SET_COOKIE};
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
        self.header(CONTENT_TYPE.as_str(), content_type)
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
            body,
            csrf,
            peer,
        } = self;

        let now = app.now();
        headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
        if csrf && is_mutating(&method) && !headers.contains_key(crate::csrf::CSRF_HEADER) {
            let token = {
                let mut jar = app.jar();
                match jar.get(crate::csrf::CSRF_COOKIE, now) {
                    Some(token) => token.to_string(),
                    None => {
                        let token = crate::csrf::generate_token();
                        jar.set(crate::csrf::CSRF_COOKIE, &token);
                        token
                    }
                }
            };
            headers.insert(
                crate::csrf::CSRF_HEADER,
                HeaderValue::from_str(&token).expect("a hex token is a header value"),
            );
        }
        if let Some(cookies) = app.jar().header(now) {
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

        TestResponse::new(app, method, path, parts.status, parts.headers, body).await
    }
}

impl IntoFuture for TestRequest {
    type Output = TestResponse;
    type IntoFuture = Pin<Box<dyn Future<Output = TestResponse> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

fn is_mutating(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}
