//! Abuse limits for the unauthenticated endpoints: who the client is (its IP address), and a
//! per-client rate limiter.
//!
//! **The client's address.** By default it is the TCP peer. Behind a reverse proxy every peer is
//! the proxy, so all clients would share one budget; the operator can name a header the proxy
//! sets (`--client-ip-header CF-Connecting-IP`). That header is trusted **only** if the server
//! can be reached through the proxy alone (a firewall or a tunnel): anyone who can reach the
//! server directly can put any address in it. A missing, repeated or unparsable header falls
//! back to the peer. IPv6 clients are keyed by their /64, since one host usually holds a whole
//! /64.
//!
//! **Rate limits** are token buckets per client key, in memory, bounded in size.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// The key a client is limited by: its IPv4 address or its IPv6 /64.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientKey(IpAddr);

impl ClientKey {
    pub fn new(ip: IpAddr) -> Self {
        Self(match ip {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => {
                    let s = v6.segments();
                    IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
                }
            },
            v4 => v4,
        })
    }

    pub fn ip(&self) -> IpAddr {
        self.0
    }
}

/// How the client's address is found.
#[derive(Debug, Clone, Default)]
pub struct ClientIp {
    header: Option<HeaderName>,
}

impl ClientIp {
    /// `header`: the proxy's client-address header, or `None` for the TCP peer only.
    pub fn new(header: Option<&str>) -> Result<Self, String> {
        let header = header
            .map(|h| {
                HeaderName::try_from(h.trim())
                    .map_err(|_| format!("--client-ip-header `{h}` is not a header name"))
            })
            .transpose()?;
        if header
            .as_ref()
            .is_some_and(|h| h == header::HOST || h == header::AUTHORIZATION || h == header::COOKIE)
        {
            return Err("--client-ip-header cannot be Host, Authorization or Cookie".into());
        }
        Ok(Self { header })
    }

    /// The key of a request: the configured header's address if it has exactly one valid one,
    /// else the TCP peer (unspecified when even that is unknown, as in a unit test).
    pub fn key(&self, headers: &HeaderMap, peer: Option<&ConnectInfo<SocketAddr>>) -> ClientKey {
        let from_header = self.header.as_ref().and_then(|name| {
            let values: Vec<&HeaderValue> = headers.get_all(name).iter().collect();
            match values.as_slice() {
                [v] => v.to_str().ok()?.trim().parse::<IpAddr>().ok(),
                _ => None,
            }
        });
        let ip = from_header
            .or_else(|| peer.map(|c| c.0.ip()))
            .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
        ClientKey::new(ip)
    }
}

/// A token-bucket rate: `burst` requests at once, refilled at `per` for each request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rate {
    pub burst: u32,
    pub per: Duration,
}

impl Rate {
    pub const fn new(burst: u32, per: Duration) -> Self {
        Self { burst, per }
    }
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

/// Most clients tracked per limiter; past it, full buckets (idle clients) are dropped first.
const MAX_KEYS: usize = 100_000;

/// A per-client token-bucket limiter.
#[derive(Debug)]
pub struct Limiter {
    rate: Rate,
    buckets: Mutex<HashMap<ClientKey, Bucket>>,
}

impl Limiter {
    pub fn new(rate: Rate) -> Self {
        Self {
            rate,
            buckets: Mutex::default(),
        }
    }

    fn refill(&self, b: &mut Bucket, now: Instant) {
        let per = self.rate.per.as_secs_f64().max(1e-9);
        let gained = now.saturating_duration_since(b.at).as_secs_f64() / per;
        b.tokens = (b.tokens + gained).min(f64::from(self.rate.burst));
        b.at = now;
    }

    /// Takes one request from `key`'s budget. `Err` carries the seconds until one is free.
    pub fn check(&self, key: ClientKey) -> Result<(), u64> {
        self.check_at(key, Instant::now())
    }

    pub fn check_at(&self, key: ClientKey, now: Instant) -> Result<(), u64> {
        let mut m = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if m.len() >= MAX_KEYS && !m.contains_key(&key) {
            let burst = f64::from(self.rate.burst);
            let mut full = Vec::new();
            for (k, b) in m.iter_mut() {
                self.refill(b, now);
                if b.tokens >= burst {
                    full.push(*k);
                }
            }
            for k in full {
                m.remove(&k);
            }
            if m.len() >= MAX_KEYS {
                // Every tracked client is busy: forget them all rather than grow without bound.
                m.clear();
            }
        }
        let b = m.entry(key).or_insert(Bucket {
            tokens: f64::from(self.rate.burst),
            at: now,
        });
        self.refill(b, now);
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            Ok(())
        } else {
            let wait = (1.0 - b.tokens) * self.rate.per.as_secs_f64();
            Err(wait.ceil().max(1.0) as u64)
        }
    }
}

/// 429 with `Retry-After`, as JSON (`{"code": "rate_limited", ...}`) or an OAuth error body.
pub fn too_many(retry_after: u64, oauth: bool) -> Response {
    let body = if oauth {
        json!({ "error": "slow_down", "error_description": "too many requests; retry later" })
    } else {
        json!({ "code": "rate_limited", "error": "too many requests; retry later" })
    };
    let mut res = (StatusCode::TOO_MANY_REQUESTS, axum::Json(body)).into_response();
    if let Ok(v) = HeaderValue::from_str(&retry_after.to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, v);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_group_ipv6_by_64_and_unmap_ipv4() {
        let a = ClientKey::new("2001:db8:1:2:aaaa::1".parse().unwrap());
        let b = ClientKey::new("2001:db8:1:2:bbbb::9".parse().unwrap());
        let c = ClientKey::new("2001:db8:1:3::1".parse().unwrap());
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(
            ClientKey::new("::ffff:10.0.0.1".parse().unwrap()),
            ClientKey::new("10.0.0.1".parse().unwrap())
        );
    }

    #[test]
    fn the_header_is_used_only_when_configured_and_single() {
        let peer = ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 5000)));
        let mut h = HeaderMap::new();
        h.insert("cf-connecting-ip", HeaderValue::from_static("203.0.113.7"));
        let off = ClientIp::new(None).unwrap();
        assert_eq!(off.key(&h, Some(&peer)).ip(), peer.0.ip());
        let on = ClientIp::new(Some("CF-Connecting-IP")).unwrap();
        assert_eq!(
            on.key(&h, Some(&peer)).ip(),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
        h.append("cf-connecting-ip", HeaderValue::from_static("198.51.100.1"));
        assert_eq!(on.key(&h, Some(&peer)).ip(), peer.0.ip(), "repeated");
        let mut bad = HeaderMap::new();
        bad.insert("cf-connecting-ip", HeaderValue::from_static("not-an-ip"));
        assert_eq!(on.key(&bad, Some(&peer)).ip(), peer.0.ip());
        assert!(ClientIp::new(Some("Host")).is_err());
        assert!(ClientIp::new(Some("bad header")).is_err());
    }

    #[test]
    fn buckets_refill() {
        let l = Limiter::new(Rate::new(2, Duration::from_secs(10)));
        let k = ClientKey::new("10.0.0.1".parse().unwrap());
        let other = ClientKey::new("10.0.0.2".parse().unwrap());
        let t = Instant::now();
        assert!(l.check_at(k, t).is_ok());
        assert!(l.check_at(k, t).is_ok());
        assert_eq!(l.check_at(k, t), Err(10));
        assert!(l.check_at(other, t).is_ok(), "per client");
        assert!(l.check_at(k, t + Duration::from_secs(10)).is_ok());
        assert!(l.check_at(k, t + Duration::from_secs(10)).is_err());
    }
}
