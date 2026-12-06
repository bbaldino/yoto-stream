//! Clip cache and HTTP Range handling.
//!
//! A Yoto player does not download a stream in one go: it was seen (yoto-audiobookshelf-bridge
//! issue #2) sending `Range: bytes=0-0`, then `0-40959`, a probe of the last bytes, and then
//! hundreds of small consecutive ranges as its buffer drains. Every request in one playback must
//! see the *same* bytes, and must be answered fast. So a clip is generated once and kept in memory:
//!
//! - A request that starts at byte 0 (no Range, or `bytes=0-...`) generates a fresh clip if the
//!   cached one is older than `regen_after`. That is the start of a new playback.
//! - Any other request (a mid-file range, a resume after pause) reuses the cached clip.
//! - Clips not requested for `keep` are dropped.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use bytes::Bytes;
use tokio::sync::OnceCell;

type Cell = Arc<OnceCell<Bytes>>;

struct Entry {
    cell: Cell,
    created: Instant,
    last_used: Instant,
}

pub struct ClipCache {
    entries: Mutex<HashMap<String, Entry>>,
    regen_after: Duration,
    keep: Duration,
}

impl ClipCache {
    pub fn new(regen_after: Duration, keep: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            regen_after,
            keep,
        }
    }

    /// Returns the clip for `key`, generating it with `make` when needed. Concurrent requests for
    /// the same key share one generation. A failed generation is not cached.
    pub async fn get<F, Fut>(
        &self,
        key: &str,
        starts_playback: bool,
        make: F,
    ) -> Result<(Bytes, bool)>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Bytes>>,
    {
        let now = Instant::now();
        let cell = {
            let mut map = self.entries.lock().unwrap();
            map.retain(|_, e| now.duration_since(e.last_used) < self.keep);
            // A failed generation leaves the cell empty, so the next request simply retries it.
            let stale = map.get(key).is_none_or(|e| {
                starts_playback && now.duration_since(e.created) >= self.regen_after
            });
            if stale {
                map.insert(
                    key.to_string(),
                    Entry {
                        cell: Arc::new(OnceCell::new()),
                        created: now,
                        last_used: now,
                    },
                );
            }
            let e = map.get_mut(key).unwrap();
            e.last_used = now;
            e.cell.clone()
        };
        let fresh = !cell.initialized();
        let bytes = cell.get_or_try_init(make).await?.clone();
        Ok((bytes, fresh))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RangeReq {
    /// No Range header, or one we don't understand: send everything with 200.
    Full,
    /// Inclusive byte range to send with 206.
    Partial(u64, u64),
    /// Send 416.
    Unsatisfiable,
}

/// Parses a single `bytes=` range against a body of `len` bytes. Multi-range requests are
/// answered with the full body, which RFC 9110 allows.
pub fn parse_range(header: Option<&str>, len: u64) -> RangeReq {
    let Some(h) = header else {
        return RangeReq::Full;
    };
    let Some(spec) = h.trim().strip_prefix("bytes=") else {
        return RangeReq::Full;
    };
    if spec.contains(',') {
        return RangeReq::Full;
    }
    let Some((a, b)) = spec.split_once('-') else {
        return RangeReq::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    if len == 0 {
        return RangeReq::Unsatisfiable;
    }
    match (a.is_empty(), b.is_empty()) {
        // bytes=-N: the last N bytes.
        (true, false) => match b.parse::<u64>() {
            Ok(0) => RangeReq::Unsatisfiable,
            Ok(n) => RangeReq::Partial(len.saturating_sub(n), len - 1),
            Err(_) => RangeReq::Full,
        },
        // bytes=N-
        (false, true) => match a.parse::<u64>() {
            Ok(s) if s < len => RangeReq::Partial(s, len - 1),
            Ok(_) => RangeReq::Unsatisfiable,
            Err(_) => RangeReq::Full,
        },
        // bytes=N-M
        (false, false) => match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(s), Ok(e)) if s <= e && s < len => RangeReq::Partial(s, e.min(len - 1)),
            (Ok(s), Ok(e)) if s <= e => RangeReq::Unsatisfiable,
            _ => RangeReq::Full,
        },
        (true, true) => RangeReq::Full,
    }
}

/// True when a request begins a playback: no Range, or a range starting at byte 0.
pub fn starts_playback(header: Option<&str>) -> bool {
    let Some(h) = header else { return true };
    match h.trim().strip_prefix("bytes=") {
        Some(spec) => spec.trim_start().starts_with("0-"),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn ranges() {
        use RangeReq::*;
        assert_eq!(parse_range(None, 100), Full);
        assert_eq!(parse_range(Some("bytes=0-0"), 100), Partial(0, 0));
        assert_eq!(parse_range(Some("bytes=0-40959"), 100), Partial(0, 99));
        assert_eq!(parse_range(Some("bytes=10-"), 100), Partial(10, 99));
        assert_eq!(parse_range(Some("bytes=-128"), 100), Partial(0, 99));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Partial(90, 99));
        assert_eq!(parse_range(Some("bytes=100-"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=150-200"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 100), Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=5-2"), 100), Full);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), Full);
        assert_eq!(parse_range(Some("items=0-1"), 100), Full);
    }

    #[test]
    fn playback_start_detection() {
        assert!(starts_playback(None));
        assert!(starts_playback(Some("bytes=0-0")));
        assert!(starts_playback(Some("bytes=0-40959")));
        assert!(!starts_playback(Some("bytes=40960-45055")));
        assert!(!starts_playback(Some("bytes=-128")));
    }

    #[tokio::test]
    async fn reuses_within_playback_and_regenerates_after() {
        let cache = ClipCache::new(Duration::from_millis(50), Duration::from_secs(60));
        let n = AtomicUsize::new(0);
        let make = || async {
            let i = n.fetch_add(1, Ordering::SeqCst);
            Ok(Bytes::from(format!("clip{i}")))
        };
        let (a, fresh) = cache.get("k", true, make).await.unwrap();
        assert!(fresh);
        // Within regen_after, even a new playback reuses the clip.
        let (b, fresh) = cache.get("k", true, make).await.unwrap();
        assert!(!fresh);
        assert_eq!(a, b);
        tokio::time::sleep(Duration::from_millis(80)).await;
        // A mid-file range keeps the old clip however old it is.
        let (c, _) = cache.get("k", false, make).await.unwrap();
        assert_eq!(a, c);
        // A new playback after regen_after gets a fresh clip.
        let (d, fresh) = cache.get("k", true, make).await.unwrap();
        assert!(fresh);
        assert_ne!(a, d);
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn failures_are_not_cached() {
        let cache = ClipCache::new(Duration::from_secs(60), Duration::from_secs(60));
        let r = cache
            .get("k", true, || async { anyhow::bail!("boom") })
            .await;
        assert!(r.is_err());
        let (b, _) = cache
            .get("k", true, || async { Ok(Bytes::from_static(b"ok")) })
            .await
            .unwrap();
        assert_eq!(&b[..], b"ok");
    }
}
