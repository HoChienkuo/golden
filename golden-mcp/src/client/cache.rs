//! Freshness-bounded storage for results the server marked cacheable.
//!
//! A result carries `ttlMs`, a hint analogous to HTTP `max-age`: it stays fresh
//! until `received + ttl`, and `0` means immediately stale. Freshness is checked
//! when the value is wanted, never on a timer — the specification asks clients
//! not to turn a TTL into a polling interval.
//!
//! Each cache belongs to one [`Client`](super::Client), which is bound to one
//! transport and therefore one authorization context. That is what makes
//! `cacheScope: "private"` safe to honor here: the hint forbids sharing across
//! authorization contexts, and nothing in this module is reachable from another
//! client. `"public"` needs no special treatment either, since a private cache
//! is always a permitted place to keep a public result.
//!
//! Call results are deliberately not cached. A retry carrying `inputResponses`
//! or `requestState` depends on inputs outside the cache key, so the
//! specification forbids caching it; caching only listings and discovery keeps
//! that rule true by construction.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The longest freshness honored, however large a server's hint is.
///
/// `ttlMs` is an unbounded `u64`, and adding an absurd one to a monotonic clock
/// can overflow. A day is far longer than any listing is worth keeping, so
/// clamping bounds the arithmetic without changing realistic behavior.
const MAX_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// When a result arriving now stops being fresh, or `None` to not cache it.
///
/// A hint of `0` — including an absent one, which defaults to `0` — yields
/// `None`: the result is immediately stale, so storing it would only ever be
/// read back as a miss.
pub(crate) fn expiry(ttl_ms: u64) -> Option<Instant> {
    if ttl_ms == 0 {
        return None;
    }
    let ttl = Duration::from_millis(ttl_ms).min(MAX_TTL);
    Instant::now().checked_add(ttl)
}

/// One cached result and the moment it goes stale.
struct Entry<T> {
    value: T,
    expires_at: Instant,
}

/// A single result held until its freshness hint runs out.
///
/// A miss and an expired entry are the same thing to the caller: both mean
/// "fetch it again". Expired entries are left in place until the next store
/// overwrites them, so no cleanup pass is needed.
pub(crate) struct Cache<T> {
    entry: Mutex<Option<Entry<T>>>,
}

impl<T: Clone> Cache<T> {
    /// An empty cache.
    pub(crate) fn new() -> Self {
        Self {
            entry: Mutex::new(None),
        }
    }

    /// The stored result, but only while it is still fresh.
    pub(crate) fn load(&self) -> Option<T> {
        let guard = self.lock();
        let entry = guard.as_ref()?;
        // Strictly before the deadline: at `expires_at` the hint has run out.
        (Instant::now() < entry.expires_at).then(|| entry.value.clone())
    }

    /// Keeps `value` until `expires_at`.
    pub(crate) fn store(&self, value: T, expires_at: Instant) {
        *self.lock() = Some(Entry { value, expires_at });
    }

    /// Drops the result, so the next read fetches again.
    pub(crate) fn clear(&self) {
        *self.lock() = None;
    }
}

impl<T> Cache<T> {
    /// Locks the entry, tolerating a panic in another holder.
    ///
    /// A poisoned lock means some other thread panicked mid-update; the entry is
    /// still structurally sound, and losing the whole cache would be a worse
    /// answer than reading it.
    fn lock(&self) -> MutexGuard<'_, Option<Entry<T>>> {
        self.entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_hint_is_not_cached_at_all() {
        assert!(expiry(0).is_none(), "immediately stale means do not store");
    }

    #[test]
    fn a_positive_hint_lands_in_the_future() {
        let at = expiry(60_000).expect("a positive hint is cacheable");
        assert!(at > Instant::now());
    }

    #[test]
    fn an_absurd_hint_is_clamped_instead_of_overflowing() {
        let at = expiry(u64::MAX).expect("clamping keeps it cacheable");
        assert!(at <= Instant::now() + MAX_TTL);
    }

    #[test]
    fn an_empty_cache_misses() {
        let cache: Cache<String> = Cache::new();
        assert!(cache.load().is_none());
    }

    #[test]
    fn a_stored_value_reads_back_until_it_expires() {
        let cache = Cache::new();
        cache.store("tools".to_owned(), Instant::now() + Duration::from_secs(60));
        assert_eq!(cache.load().as_deref(), Some("tools"));
    }

    #[test]
    fn an_expired_value_misses() {
        let cache = Cache::new();
        // A deadline already past: the entry exists but is no longer fresh.
        cache.store("tools".to_owned(), Instant::now() - Duration::from_secs(1));
        assert!(cache.load().is_none());
    }

    #[test]
    fn clearing_forces_the_next_read_to_fetch() {
        let cache = Cache::new();
        cache.store("tools".to_owned(), Instant::now() + Duration::from_secs(60));
        cache.clear();
        assert!(cache.load().is_none());
    }

    #[test]
    fn a_store_replaces_the_previous_entry() {
        let cache = Cache::new();
        cache.store("old".to_owned(), Instant::now() + Duration::from_secs(60));
        cache.store("new".to_owned(), Instant::now() + Duration::from_secs(60));
        assert_eq!(cache.load().as_deref(), Some("new"));
    }
}
