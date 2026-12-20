//! The client's address (R21), for the rate limits and the logs. The guide is `docs/LIMITS.md`.
//!
//! ```ignore
//! use rwfw_core::client_ip::ClientIp;
//!
//! async fn handler(ip: ClientIp) -> String {
//!     match ip.key() {
//!         Some(key) => format!("{} (key {key})", ip.addr()),
//!         None => format!("unknown client ({:?})", ip.source()),
//!     }
//! }
//! ```
//!
//! It starts from the socket's address. A socket that is not a trusted proxy is the client, and
//! the headers are ignored. Behind a trusted proxy, every `X-Forwarded-For` line is read, right
//! to left, skipping trusted proxies; the first address that is not one is the client. Every
//! address is canonical (`::ffff:10.0.0.1` is `10.0.0.1`), and an item may carry a port
//! (`1.2.3.4:5678`, `[2001:db8::1]:443`). When the client cannot be told (no socket, a trusted
//! proxy that sent no header, only proxies, an item that is not an address), it is unknown:
//! [`ClientIp::key`] is `None`, never the proxy's address.
//!
//! The trusted proxies are loopback and the private ranges by default (Rails' list);
//! `server.trusted_proxies` replaces the list, and `[]` trusts no one.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::HeaderMap;
use axum::http::request::Parts;

use crate::error::AppError;

/// Where the address of a [`ClientIp`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The socket, which is not a trusted proxy.
    Socket,
    /// The `X-Forwarded-For` of a trusted proxy.
    Forwarded,
    /// The client could not be told; [`ClientIp::key`] is `None`.
    Unknown,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Socket => "socket",
            Source::Forwarded => "forwarded",
            Source::Unknown => "unknown",
        }
    }
}

/// Why a client is unknown, for the warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unknown {
    /// The router was served without the socket's address.
    NoSocket,
    /// A trusted proxy sent no `X-Forwarded-For`: a NAT that looks like a proxy, or a proxy
    /// that does not add the header.
    ProxyWithoutHeader,
    /// Every item of the header is a trusted proxy.
    OnlyProxies,
    /// The item where the client would be is not an address.
    InvalidItem,
}

impl Unknown {
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Unknown::NoSocket => {
                "the router is served without the socket's address: serve with \
                 rwfw_core::process::run"
            }
            Unknown::ProxyWithoutHeader => {
                "a trusted proxy sent no X-Forwarded-For; if it is a NAT (rootless Docker, \
                 Kubernetes with SNAT), set server.trusted_proxies"
            }
            Unknown::OnlyProxies => "every address of X-Forwarded-For is a trusted proxy",
            Unknown::InvalidItem => "X-Forwarded-For has an item that is not an address",
        }
    }
}

/// The client's address, as an extractor. See the [module](self).
#[derive(Debug, Clone)]
pub struct ClientIp {
    addr: IpAddr,
    source: Source,
    key: Option<String>,
    pub(crate) unknown: Option<Unknown>,
}

impl ClientIp {
    /// An unknown client, as a request without the socket's address gets.
    pub fn unknown() -> Self {
        Self {
            addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            source: Source::Unknown,
            key: None,
            unknown: Some(Unknown::NoSocket),
        }
    }

    /// The address: the client's, or for an unknown client the last hop known (the proxy), or
    /// `0.0.0.0` without a socket.
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    pub fn source(&self) -> Source {
        self.source
    }

    /// The key of the limits by address: an IPv4 address as it is, an IPv6 one grouped by
    /// `limits.ipv6_prefix` (56 by default), `2001:db8:0:100::/56`. `None` for an unknown client.
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }
}

/// The marker of a server no proxy stands in front of (a desktop app's webview, a test's
/// browser): unless `server.trusted_proxies` is set, the socket is the client, loopback
/// included. [`direct`] adds it.
#[derive(Debug, Clone, Copy)]
pub struct Direct;

/// The router of a server no proxy stands in front of: `rwfw-tauri` and `TestApp::serve` serve
/// through it.
pub fn direct(router: axum::Router) -> axum::Router {
    router.layer(axum::Extension(Direct))
}

/// The trusted proxies and the IPv6 grouping, read once by the boot, with the counts `/health`
/// shows.
#[derive(Debug)]
pub(crate) struct ClientIpSettings {
    proxies: Vec<Net>,
    /// `server.trusted_proxies` was set: a [`Direct`] server keeps the list.
    explicit: bool,
    ipv6_prefix: u8,
    socket: AtomicU64,
    forwarded: AtomicU64,
    unknown: AtomicU64,
    warned_ignored: AtomicBool,
    warned_without_header: AtomicBool,
}

/// Rails' trusted proxies: loopback, the private ranges, link-local.
const DEFAULT_PROXIES: [&str; 8] = [
    "127.0.0.0/8",
    "::1/128",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "fc00::/7",
    "fe80::/10",
];

impl ClientIpSettings {
    /// From `server.trusted_proxies` (`None`: the default list) and `limits.ipv6_prefix`.
    pub(crate) fn new(proxies: Option<&[String]>, ipv6_prefix: u8) -> anyhow::Result<Self> {
        let explicit = proxies.is_some();
        let items: Vec<&str> = match proxies {
            Some(items) => items.iter().map(String::as_str).collect(),
            None => DEFAULT_PROXIES.to_vec(),
        };
        let proxies = items
            .into_iter()
            .map(|item| {
                Net::parse(item).ok_or_else(|| {
                    anyhow::anyhow!(
                        "server.trusted_proxies: `{item}` is not an IP address or a CIDR range"
                    )
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Self {
            proxies,
            explicit,
            ipv6_prefix,
            socket: AtomicU64::new(0),
            forwarded: AtomicU64::new(0),
            unknown: AtomicU64::new(0),
            warned_ignored: AtomicBool::new(false),
            warned_without_header: AtomicBool::new(false),
        })
    }

    fn trusts(&self, ip: IpAddr, direct: bool) -> bool {
        if direct && !self.explicit {
            return false;
        }
        self.proxies.iter().any(|net| net.contains(ip))
    }

    /// Whether the request came through a trusted proxy, whose `X-Forwarded-*` headers count.
    pub(crate) fn came_through_trusted_proxy(&self, extensions: &axum::http::Extensions) -> bool {
        let direct = extensions.get::<Direct>().is_some();
        extensions
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|ConnectInfo(addr)| self.trusts(addr.ip(), direct))
    }

    /// The client of a request, from its extensions (the socket's address, [`Direct`]) and its
    /// headers.
    pub(crate) fn of_request(
        &self,
        extensions: &axum::http::Extensions,
        headers: &HeaderMap,
        probe: bool,
    ) -> ClientIp {
        let peer = extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| *addr);
        let direct = extensions.get::<Direct>().is_some();
        if probe {
            return self.read(peer, headers, direct, true);
        }
        self.resolve(peer, headers, direct)
    }

    /// The client of a request: `peer` is the socket's address, when the server gave it.
    pub(crate) fn resolve(
        &self,
        peer: Option<SocketAddr>,
        headers: &HeaderMap,
        direct: bool,
    ) -> ClientIp {
        let client = self.read(peer, headers, direct, false);
        let counter = match client.source {
            Source::Socket => &self.socket,
            Source::Forwarded => &self.forwarded,
            Source::Unknown => &self.unknown,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        client
    }

    /// The client of a request. A `probe` (a request to `/health`) logs nothing: the platform
    /// sends it, from a trusted address and without the header.
    fn read(
        &self,
        peer: Option<SocketAddr>,
        headers: &HeaderMap,
        direct: bool,
        probe: bool,
    ) -> ClientIp {
        let Some(peer) = peer else {
            return ClientIp::unknown();
        };
        let peer = peer.ip().to_canonical();
        let mut lines = headers.get_all("x-forwarded-for").iter().peekable();
        if !self.trusts(peer, direct) {
            if !probe
                && lines.peek().is_some()
                && !self.warned_ignored.swap(true, Ordering::Relaxed)
            {
                tracing::warn!(
                    target: "rwfw::limits",
                    "X-Forwarded-For from {peer} ignored: the peer is not a trusted proxy \
                     (server.trusted_proxies)"
                );
            }
            return self.client(peer, Source::Socket);
        }
        // Every line, in order: HAProxy's `option forwardfor` adds a line instead of
        // appending, and the first line is the one the client wrote.
        let joined = lines
            .filter_map(|line| line.to_str().ok())
            .collect::<Vec<_>>()
            .join(",");
        let items: Vec<&str> = joined
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .collect();
        if items.is_empty() {
            if !probe && !self.warned_without_header.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    target: "rwfw::limits",
                    "the peer {peer} is a trusted proxy but sent no X-Forwarded-For; if it is a \
                     NAT, every client shares one key: set server.trusted_proxies"
                );
            }
            return unknown(peer, Unknown::ProxyWithoutHeader);
        }
        let mut last = peer;
        for item in items.iter().rev() {
            let Some(ip) = parse_item(item) else {
                return unknown(last, Unknown::InvalidItem);
            };
            if self.trusts(ip, direct) {
                last = ip;
                continue;
            }
            return self.client(ip, Source::Forwarded);
        }
        unknown(last, Unknown::OnlyProxies)
    }

    fn client(&self, addr: IpAddr, source: Source) -> ClientIp {
        ClientIp {
            addr,
            source,
            key: Some(key_of(addr, self.ipv6_prefix)),
            unknown: None,
        }
    }

    /// The counts since the boot, for `/health`.
    pub(crate) fn counts(&self) -> serde_json::Value {
        serde_json::json!({
            "socket": self.socket.load(Ordering::Relaxed),
            "forwarded": self.forwarded.load(Ordering::Relaxed),
            "unknown": self.unknown.load(Ordering::Relaxed),
        })
    }
}

fn unknown(addr: IpAddr, why: Unknown) -> ClientIp {
    ClientIp {
        addr,
        source: Source::Unknown,
        key: None,
        unknown: Some(why),
    }
}

/// An item of `X-Forwarded-For`: `ip`, `ip:port`, `[ipv6]` or `[ipv6]:port`, canonical.
fn parse_item(item: &str) -> Option<IpAddr> {
    let item = item.trim().trim_matches('"');
    let ip = item
        .parse::<IpAddr>()
        .ok()
        .or_else(|| item.parse::<SocketAddr>().ok().map(|socket| socket.ip()))
        .or_else(|| {
            item.strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|inner| inner.parse::<IpAddr>().ok())
        })?;
    Some(ip.to_canonical())
}

/// The key of an address: IPv4 as it is, IPv6 masked to `prefix` bits.
pub(crate) fn key_of(addr: IpAddr, prefix: u8) -> String {
    match addr.to_canonical() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let prefix = prefix.min(128);
            let bits = u128::from(v6);
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(prefix))
            };
            format!("{}/{prefix}", Ipv6Addr::from(bits & mask))
        }
    }
}

/// An address range: an address and how many of its leading bits must match.
#[derive(Debug, Clone, Copy)]
struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix.parse::<u8>().ok()?)),
            None => (text, None),
        };
        let addr: IpAddr = addr.parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        (prefix <= max).then_some(Self { addr, prefix })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - u32::from(self.prefix))
                };
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - u32::from(self.prefix))
                };
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

/// The client of every request, read once, before the routes: `build_app` serves through it. A
/// request to `/health` comes from the platform (a container's `HEALTHCHECK`, a load balancer, the
/// kubelet), from a trusted address and without `X-Forwarded-For`: it is not counted in `/health`
/// and does not warn, so the counts and the log speak of the people only.
pub(crate) async fn middleware(
    axum::extract::State(settings): axum::extract::State<Arc<ClientIpSettings>>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let probe = request.uri().path() == "/health";
    let client = settings.of_request(request.extensions(), request.headers(), probe);
    request.extensions_mut().insert(client);
    // When the request arrived, before any extractor reads the database: the `t` of the
    // channels its page signs.
    request
        .extensions_mut()
        .insert(crate::streams::Arrival::now());
    next.run(request).await
}

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<ClientIp>().cloned().ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "ClientIp needs the router RwfwApp builds: the request has no client address"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn settings(proxies: Option<&[&str]>) -> ClientIpSettings {
        let owned: Option<Vec<String>> =
            proxies.map(|items| items.iter().map(|item| item.to_string()).collect());
        ClientIpSettings::new(owned.as_deref(), 56).unwrap()
    }

    fn peer(ip: &str) -> Option<SocketAddr> {
        Some(SocketAddr::new(ip.parse().unwrap(), 40000))
    }

    fn xff(lines: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append("x-forwarded-for", HeaderValue::from_str(line).unwrap());
        }
        headers
    }

    #[test]
    fn an_untrusted_socket_is_the_client_and_its_headers_are_ignored() {
        let ip = settings(None).resolve(peer("203.0.113.7"), &xff(&["1.2.3.4"]), false);
        assert_eq!(ip.source(), Source::Socket);
        assert_eq!(ip.key(), Some("203.0.113.7"));
    }

    #[test]
    fn behind_proxies_the_first_untrusted_address_from_the_right_is_the_client() {
        let s = settings(None);
        let ip = s.resolve(
            peer("172.18.0.2"),
            &xff(&["6.6.6.6, 198.51.100.9, 10.0.0.5"]),
            false,
        );
        assert_eq!(ip.source(), Source::Forwarded);
        assert_eq!(ip.key(), Some("198.51.100.9"));
        // Two lines, in order: the client's forged line comes first.
        let ip = s.resolve(peer("10.0.0.1"), &xff(&["1.2.3.4", "198.51.100.9"]), false);
        assert_eq!(ip.key(), Some("198.51.100.9"));
    }

    #[test]
    fn items_with_ports_and_brackets_are_addresses() {
        let s = settings(None);
        for (item, key) in [
            ("203.0.113.7:51234", "203.0.113.7"),
            ("[2001:db8::1]", "2001:db8::/56"),
            ("[2001:db8::1]:443", "2001:db8::/56"),
            ("2001:db8:0:1ff::1", "2001:db8:0:100::/56"),
        ] {
            let ip = s.resolve(peer("10.0.0.1"), &xff(&[item]), false);
            assert_eq!(ip.key(), Some(key), "{item}");
        }
    }

    #[test]
    fn an_invalid_item_makes_the_client_unknown_not_the_proxy() {
        let s = settings(None);
        let ip = s.resolve(peer("10.0.0.1"), &xff(&["unknown"]), false);
        assert_eq!(ip.source(), Source::Unknown);
        assert_eq!(ip.key(), None);
        assert_eq!(ip.addr(), "10.0.0.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn a_trusted_socket_without_the_header_or_only_proxies_is_unknown() {
        let s = settings(None);
        assert_eq!(
            s.resolve(peer("172.18.0.1"), &HeaderMap::new(), false)
                .key(),
            None
        );
        assert_eq!(
            s.resolve(peer("10.0.0.1"), &xff(&["10.0.0.9, 192.168.1.1"]), false)
                .key(),
            None
        );
        assert_eq!(
            s.resolve(None, &HeaderMap::new(), false).source(),
            Source::Unknown
        );
    }

    #[test]
    fn mapped_ipv4_addresses_are_ipv4() {
        let s = settings(None);
        // The socket of a proxy on a dual-stack listener.
        let ip = s.resolve(
            peer("::ffff:10.0.0.1"),
            &xff(&["::ffff:203.0.113.7"]),
            false,
        );
        assert_eq!(ip.source(), Source::Forwarded);
        assert_eq!(ip.key(), Some("203.0.113.7"));
    }

    #[test]
    fn an_empty_list_trusts_no_one() {
        let s = settings(Some(&[]));
        let ip = s.resolve(peer("127.0.0.1"), &xff(&["203.0.113.7"]), false);
        assert_eq!(ip.source(), Source::Socket);
        assert_eq!(ip.key(), Some("127.0.0.1"));
    }

    #[test]
    fn a_list_replaces_the_default_and_refuses_what_is_not_a_range() {
        let s = settings(Some(&["203.0.113.0/24"]));
        let ip = s.resolve(peer("203.0.113.40"), &xff(&["198.51.100.1"]), false);
        assert_eq!(ip.key(), Some("198.51.100.1"));
        // A private address is no longer a proxy.
        assert_eq!(
            s.resolve(peer("10.0.0.1"), &xff(&["198.51.100.1"]), false)
                .key(),
            Some("10.0.0.1")
        );
        let error = ClientIpSettings::new(Some(&["10.0.0.0/40".to_string()]), 56).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`10.0.0.0/40` is not an IP address"),
            "{error}"
        );
    }

    #[test]
    fn ipv6_is_grouped_by_the_prefix() {
        let addr: IpAddr = "2001:db8:aaaa:bbcc::1".parse().unwrap();
        assert_eq!(key_of(addr, 64), "2001:db8:aaaa:bbcc::/64");
        assert_eq!(key_of(addr, 56), "2001:db8:aaaa:bb00::/56");
        assert_eq!(key_of(addr, 128), "2001:db8:aaaa:bbcc::1/128");
    }

    #[test]
    fn a_direct_server_takes_the_socket_unless_the_list_is_set() {
        let ip = settings(None).resolve(peer("127.0.0.1"), &xff(&["203.0.113.7"]), true);
        assert_eq!(ip.source(), Source::Socket);
        assert_eq!(ip.key(), Some("127.0.0.1"));
        let ip =
            settings(Some(&["127.0.0.1"])).resolve(peer("127.0.0.1"), &xff(&["203.0.113.7"]), true);
        assert_eq!(ip.key(), Some("203.0.113.7"));
    }

    #[test]
    fn the_counts_follow_the_sources() {
        let s = settings(None);
        s.resolve(peer("203.0.113.7"), &HeaderMap::new(), false);
        s.resolve(None, &HeaderMap::new(), false);
        assert_eq!(
            s.counts(),
            serde_json::json!({"socket": 1, "forwarded": 0, "unknown": 1})
        );
    }

    #[test]
    fn a_health_probe_is_not_counted_nor_warned_about() {
        let s = settings(None);
        let mut extensions = axum::http::Extensions::new();
        extensions.insert(ConnectInfo(peer("127.0.0.1").unwrap()));
        let ip = s.of_request(&extensions, &HeaderMap::new(), true);
        assert_eq!(ip.source(), Source::Unknown);
        assert!(!s.warned_without_header.load(Ordering::Relaxed));
        assert_eq!(
            s.counts(),
            serde_json::json!({"socket": 0, "forwarded": 0, "unknown": 0})
        );
        s.of_request(&extensions, &HeaderMap::new(), false);
        assert!(s.warned_without_header.load(Ordering::Relaxed));
        assert_eq!(
            s.counts(),
            serde_json::json!({"socket": 0, "forwarded": 0, "unknown": 1})
        );
    }
}
