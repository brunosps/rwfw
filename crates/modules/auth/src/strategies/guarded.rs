//! The network of an organization's provider (R36). Its address comes from a customer of the app,
//! and the server is who goes there: without a guard, it would read the machines of the inner
//! network for them.
//!
//! - `https` only, without a redirect and without a proxy;
//! - only addresses of the public network. The names are checked as they are resolved, for the
//!   connection itself, so a name that changes its address between a check and a call gains
//!   nothing. A number in the URL skips the resolver, and is checked by itself;
//! - at most 1 MiB of an answer, and 10 s for the whole call.
//!
//! On a machine declared as `development` or `test`, `http` on the same machine passes too: a
//! Keycloak of the developer's.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use anyhow::Context;
use openidconnect::reqwest;
use openidconnect::url::{Host, Url};
use openidconnect::{HttpRequest, HttpResponse};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rwfw_core::config::AppConfig;
use tokio::sync::Semaphore;

/// The most of an answer that is read: a provider's documents have some KiB.
const MOST: usize = 1024 * 1024;

/// The lookups of a name at once, in the whole process: a customer whose DNS never answers holds
/// these, and not the threads of the rest of the app.
static LOOKUPS: Semaphore = Semaphore::const_new(32);

/// The lookups at once of one customer, who then does not hold those of the others either. The
/// rest of theirs waits, for as long as a call may take to connect.
const OF_ONE: usize = 4;

/// The places of `customer`, the same ones for as long as somebody uses them.
fn places_of(customer: &str) -> Arc<Semaphore> {
    static OF: Mutex<BTreeMap<String, Weak<Semaphore>>> = Mutex::new(BTreeMap::new());
    let mut of = OF.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(places) = of.get(customer).and_then(Weak::upgrade) {
        return places;
    }
    of.retain(|_, places| places.strong_count() > 0);
    let places = Arc::new(Semaphore::new(OF_ONE));
    of.insert(customer.to_string(), Arc::downgrade(&places));
    places
}

#[derive(Clone)]
pub(super) struct Guarded {
    client: reqwest::Client,
    /// The same machine passes: a declared `development` or `test`.
    local: bool,
}

impl Guarded {
    /// `customer` is who gave the address: an organization, or its connection.
    pub(super) fn new(config: &AppConfig, customer: &str) -> anyhow::Result<Self> {
        Self::with(
            config.is_local_declared(),
            Duration::from_secs(10),
            customer,
        )
    }

    fn with(local: bool, whole: Duration, customer: &str) -> anyhow::Result<Self> {
        let places = places_of(customer);
        let client = reqwest::ClientBuilder::new()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .https_only(!local)
            .timeout(whole)
            .connect_timeout(Duration::from_secs(5))
            .dns_resolver(Arc::new(PublicOnly { local, places }))
            .build()?;
        Ok(Self { client, local })
    }

    /// Whether the app may call `url`, or send a browser there. A name passes here, and its
    /// addresses are checked when it is resolved.
    pub(super) fn check_url(&self, url: &Url) -> anyhow::Result<()> {
        let host = url.host().context("the address has no host")?;
        let this_machine = match &host {
            Host::Ipv4(ip) => ip.is_loopback(),
            Host::Ipv6(ip) => ip.is_loopback(),
            Host::Domain(name) => *name == "localhost",
        };
        match url.scheme() {
            "https" => {}
            "http" if self.local && this_machine => {}
            other => anyhow::bail!("`{other}://{host}` is not an https:// address"),
        }
        let ip = match host {
            Host::Ipv4(ip) => IpAddr::V4(ip),
            Host::Ipv6(ip) => IpAddr::V6(ip),
            Host::Domain(_) => return Ok(()),
        };
        if !passes(ip, self.local) {
            anyhow::bail!("{ip} is not an address of the public network");
        }
        Ok(())
    }

    pub(super) async fn call(&self, request: HttpRequest) -> anyhow::Result<HttpResponse> {
        let url = Url::parse(&request.uri().to_string())?;
        self.check_url(&url)?;
        let mut response = self.client.execute(request.try_into()?).await?;
        let mut answer = openidconnect::http::Response::builder().status(response.status());
        for (name, value) in response.headers() {
            answer = answer.header(name, value);
        }
        let mut body = Vec::new();
        while let Some(piece) = response.chunk().await? {
            if body.len() + piece.len() > MOST {
                anyhow::bail!("{url} answered more than {MOST} bytes");
            }
            body.extend_from_slice(&piece);
        }
        Ok(answer.body(body)?)
    }
}

/// Resolves a name and leaves out the addresses the app does not call. The connection uses these
/// very addresses.
struct PublicOnly {
    local: bool,
    places: Arc<Semaphore>,
}

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let (local, places) = (self.local, self.places.clone());
        Box::pin(async move {
            // A lookup holds a thread of the pool the passwords are checked in, and goes on after
            // the call gave up: in a task of its own, it gives the places back only at its end.
            let own = places.acquire_owned().await?;
            let place = LOOKUPS.acquire().await?;
            let host = name.as_str().to_string();
            let found = tokio::spawn(async move {
                let found = tokio::net::lookup_host((host, 0)).await;
                drop((place, own));
                found
            })
            .await??;
            let public: Vec<SocketAddr> = found
                .filter(|address| passes(address.ip(), local))
                .collect();
            if public.is_empty() {
                return Err(
                    format!("`{}` has no address of the public network", name.as_str()).into(),
                );
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

fn passes(ip: IpAddr, local: bool) -> bool {
    is_public(ip) || (local && ip.to_canonical().is_loopback())
}

/// Whether `ip` is of the public network: none of the special ranges of the IANA, and none of an
/// IPv6 form that carries an IPv4 of one.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let special = match (a, b, c) {
        // This network, private, loopback.
        (0 | 10 | 127, _, _) => true,
        // Carrier-grade NAT, where a cloud also puts its metadata.
        (100, 64..=127, _) => true,
        // Link-local: the metadata of most clouds.
        (169, 254, _) => true,
        (172, 16..=31, _) => true,
        // Protocol assignments, documentation, the old 6to4 relay, private.
        (192, 0, 0 | 2) | (192, 88, 99) | (192, 168, _) => true,
        // Benchmarks and documentation.
        (198, 18 | 19, _) | (198, 51, 100) | (203, 0, 113) => true,
        // Multicast, reserved and broadcast.
        (224.., _, _) => true,
        _ => false,
    };
    // Azure answers its machines here, by a public number.
    !special && ip != Ipv4Addr::new(168, 63, 129, 16)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let parts = ip.segments();
    let embedded = |high: u16, low: u16| {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        is_public_v4(Ipv4Addr::new(a, b, c, d))
    };
    match parts {
        // An IPv4 written as IPv6, and the NAT64 of a network that only has IPv6.
        [0, 0, 0, 0, 0, 0xffff, high, low] | [0x64, 0xff9b, 0, 0, 0, 0, high, low] => {
            embedded(high, low)
        }
        // Protocol assignments, Teredo among them, documentation and 6to4.
        [0x2001, second, ..] if second < 0x0200 || second == 0x0db8 => false,
        [0x2002, ..] => false,
        [0x3fff, second, ..] if second < 0x1000 => false,
        // The global addresses given out so far. The rest is loopback, local, multicast or of
        // nobody.
        [first, ..] => (0x2000..=0x3fff).contains(&first),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEN: Duration = Duration::from_secs(10);

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn only_the_public_network_passes() {
        for inner in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.100.100.200",
            "100.127.255.255",
            "127.0.0.1",
            "127.8.8.8",
            "168.63.129.16",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.192",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "3fff::1",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip(inner)), "{inner}");
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.0.1.1",
            "192.169.0.1",
            "198.20.0.1",
            "223.255.255.255",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2001:4860:4860::8888",
            "2606:4700:4700::1111",
            "2a00:1450:4001:80b::200e",
        ] {
            assert!(is_public(ip(public)), "{public}");
        }
    }

    #[test]
    fn a_url_with_a_number_is_checked_by_itself() {
        let server = Guarded::with(false, TEN, "test").unwrap();
        for refused in [
            "http://login.acme.com/",
            "https://127.0.0.1/",
            "https://2130706433/",
            "https://0x7f.1/",
            "https://0177.0.0.1/",
            "https://169.254.169.254/latest",
            "https://[::1]/",
            "https://[::ffff:10.0.0.1]/",
            "http://localhost:8081/",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            let url = Url::parse(refused).unwrap();
            assert!(server.check_url(&url).is_err(), "{refused}");
        }
        for passes in ["https://login.acme.com/realms/a", "https://8.8.8.8/"] {
            assert!(server.check_url(&Url::parse(passes).unwrap()).is_ok());
        }
        let developer = Guarded::with(true, TEN, "test").unwrap();
        for passes in [
            "http://localhost:8081/realms/a",
            "http://127.0.0.1:8081/",
            "http://[::1]:8081/",
        ] {
            assert!(developer.check_url(&Url::parse(passes).unwrap()).is_ok());
        }
        for refused in [
            "http://login.acme.com/",
            "http://10.0.0.1/",
            "https://10.0.0.1/",
        ] {
            assert!(
                developer.check_url(&Url::parse(refused).unwrap()).is_err(),
                "{refused}"
            );
        }
    }

    fn get(url: &str) -> HttpRequest {
        openidconnect::http::Request::builder()
            .uri(url)
            .body(Vec::new())
            .unwrap()
    }

    #[tokio::test]
    async fn a_name_that_resolves_inside_is_not_reached() {
        // `localhost` is a name: it passes the check of the URL and stops at the resolver.
        let error = Guarded::with(false, TEN, "test")
            .unwrap()
            .call(get("https://localhost:9/"))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("no address of the public network"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn the_lookups_of_one_customer_do_not_hold_the_others() {
        let held = places_of("held");
        let all = held
            .clone()
            .acquire_many_owned(OF_ONE as u32)
            .await
            .unwrap();
        let resolve = |customer: &str| {
            let places = places_of(customer);
            PublicOnly {
                local: true,
                places,
            }
            .resolve("localhost".parse().unwrap())
        };
        let waits = tokio::time::timeout(Duration::from_millis(100), resolve("held"));
        assert!(waits.await.is_err());
        assert!(resolve("other").await.is_ok());
        drop(all);
        assert!(resolve("held").await.is_ok());
        assert_eq!(held.available_permits(), OF_ONE);
    }

    #[tokio::test]
    async fn a_provider_that_never_answers_is_left() {
        // It takes the connection, and says nothing.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let guarded = Guarded::with(true, Duration::from_millis(200), "test").unwrap();
        let asked = guarded.call(get(&format!("http://{at}/")));
        let answer = tokio::time::timeout(TEN, asked).await.expect("it gives up");
        assert!(answer.is_err());
        drop(listener);
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_and_an_answer_has_an_end() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route(
                "/moved",
                axum::routing::get(|| async {
                    axum::response::Redirect::temporary("http://169.254.169.254/")
                }),
            )
            .route(
                "/endless",
                axum::routing::get(|| async {
                    let pieces = std::iter::repeat_with(|| vec![b'x'; 64 * 1024]).take(64);
                    pieces.flatten().collect::<Vec<u8>>()
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await });
        let guarded = Guarded::with(true, TEN, "test").unwrap();
        let moved = guarded.call(get(&format!("http://{at}/moved"))).await;
        assert_eq!(moved.unwrap().status(), 307);
        let endless = guarded.call(get(&format!("http://{at}/endless"))).await;
        let error = endless.unwrap_err();
        assert!(error.to_string().contains("more than"), "{error:#}");
    }
}
