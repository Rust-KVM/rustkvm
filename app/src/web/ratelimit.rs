use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use salvo::prelude::*;

const MAX_ATTEMPTS: u32 = 5;
const BASE_WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_BACKOFF_LEVEL: u32 = 3;
const CLEANUP_INTERVAL: Duration = Duration::from_secs(5 * 60);

#[derive(Debug)]
struct Entry {
    attempts: u32,
    window_start: Instant,
    backoff_level: u32,
    locked_until: Option<Instant>,
}

#[derive(Debug, Default)]
struct State {
    entries: HashMap<IpAddr, Entry>,
    last_cleanup: Option<Instant>,
}

/// Password attempts per address: five, then a lock of 15 min, 30 min, 1 h
/// and from then on 2 h, each followed by five more attempts.
#[derive(Debug, Default)]
pub struct RateLimiter {
    state: Mutex<State>,
}

fn window_duration(backoff_level: u32) -> Duration {
    let level = backoff_level.min(MAX_BACKOFF_LEVEL);
    BASE_WINDOW * (1u32 << level)
}

impl State {
    /// Forgets an address only after it stayed quiet for the longest lock, so
    /// that waiting out a lock does not reset the backoff.
    fn cleanup(&mut self, now: Instant) {
        if self.last_cleanup.is_some_and(|prev| now.duration_since(prev) < CLEANUP_INTERVAL) {
            return;
        }
        self.last_cleanup = Some(now);
        self.entries.retain(|_, entry| {
            let quiet_since = entry.locked_until.unwrap_or(entry.window_start);
            now.duration_since(quiet_since) <= window_duration(MAX_BACKOFF_LEVEL)
        });
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts an attempt before the password is checked, so that requests sent
    /// in parallel cannot all slip through while the first is still hashing.
    /// `Err` is the number of seconds to wait.
    pub fn begin_attempt(&self, ip: IpAddr, now: Instant) -> Result<(), u64> {
        let mut state = self.state.lock();
        state.cleanup(now);

        let entry = state.entries.entry(ip).or_insert(Entry {
            attempts: 0,
            window_start: now,
            backoff_level: 0,
            locked_until: None,
        });

        if let Some(locked_until) = entry.locked_until {
            if now < locked_until {
                return Err((locked_until - now).as_secs() + 1);
            }
            entry.backoff_level = (entry.backoff_level + 1).min(MAX_BACKOFF_LEVEL);
            entry.locked_until = None;
            entry.attempts = 0;
            entry.window_start = now;
        } else if now.duration_since(entry.window_start) > window_duration(entry.backoff_level) {
            entry.attempts = 0;
            entry.window_start = now;
        }

        entry.attempts += 1;
        if entry.attempts >= MAX_ATTEMPTS {
            entry.locked_until = Some(now + window_duration(entry.backoff_level));
        }
        Ok(())
    }

    pub fn record_success(&self, ip: IpAddr) {
        self.state.lock().entries.remove(&ip);
    }
}

pub static PASSWORD_RATE_LIMITER: Lazy<RateLimiter> = Lazy::new(RateLimiter::new);

/// The address attempts are counted against. `X-Forwarded-For` is only
/// believed from a proxy on the device itself (such as `tailscale serve`), and
/// then only the entry that proxy added; anyone else could send a new address
/// with every guess.
pub fn attempt_source(peer: Option<IpAddr>, forwarded_for: Option<&str>) -> IpAddr {
    let peer = peer.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    if !peer.is_loopback() {
        return peer;
    }
    forwarded_for
        .and_then(|list| list.rsplit(',').next())
        .and_then(|last| last.trim().parse().ok())
        .unwrap_or(peer)
}

pub(super) fn client_ip(req: &Request) -> IpAddr {
    let forwarded_for =
        req.headers().get_all("x-forwarded-for").iter().next_back().and_then(|v| v.to_str().ok());
    attempt_source(req.remote_addr().ip(), forwarded_for)
}
