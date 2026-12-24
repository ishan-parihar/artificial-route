//! Last-Known-Good-Provider pins: session → provider, with a TTL.
//!
//! Ported from `../OmniRoute/open-sse/services/combo/` —
//! `sessionStickiness.ts` + `recordLkgpPin.ts` + `staleLkgpClear.ts`.
//! The TTL is the whole point of the port: a pin that outlives the provider it
//! names is a routing bug that reports itself as a 502 much later.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::contract::{ProviderId, Strng};

/// Default cached-prefix lifetime.
///
/// A row that outlives the provider's own prompt cache is a hint outranking the
/// truth: the count says "this target already holds the prefix" when it no
/// longer does, so the router would keep sending turns to a warm-from-yesterday
/// target. Ten minutes is shorter than the longest cache a provider advertises
/// (Anthropic's is five minutes, OpenAI's about an hour) and longer than the gap
/// between two turns of an interactive session, which is the window the signal
/// exists for.
pub const DEFAULT_PREFIX_TTL: Duration = Duration::from_secs(10 * 60);

/// Default pin lifetime. Long enough to cover a work session, short enough
/// that a dead provider stops being pinned within one working day.
pub const DEFAULT_LKGP_TTL: Duration = Duration::from_secs(30 * 60);

/// Default entry bound for each session table.
///
/// The tables key on a client-supplied session id, so an unbounded map is a
/// memory surface a request can grow at will: 128-byte ids at request rate
/// never hit the TTL sweep hard enough to stay small. Ten thousand live rows
/// is far past any real session count and small enough that the worst case is
/// a bounded allocation, not a leak. `ar-server` exposes the same number as
/// `AR_LKGP_MAX_ENTRIES` and passes it through [`LkgpPins::with_max_entries`].
pub const DEFAULT_MAX_ENTRIES: usize = 10_000;

/// A single pin and the instant it goes stale.
#[derive(Clone, Debug)]
struct Pin {
    provider: ProviderId,
    stored_at: Instant,
}

/// A bounded LRU table: `HashMap` for lookup, `VecDeque` of `(key, stamp)` for
/// recency, `clock` for the stamps.
///
/// The queue is *lazy*: every touch appends a fresh `(key, stamp)` pair and
/// the map entry's stamp is what makes a queued pair live, so eviction and
/// compaction skip stale pairs rather than removing them eagerly. Reads are
/// amortized O(1); the queue is compacted once it grows past twice the cap,
/// which bounds its memory by the same figure as the map.
#[derive(Debug)]
struct Lru<K, V> {
    map: HashMap<K, (V, u64)>,
    order: VecDeque<(K, u64)>,
    clock: u64,
    cap: usize,
}

impl<K, V> Lru<K, V>
where
    K: Eq + std::hash::Hash + Clone,
{
    fn with_cap(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            clock: 0,
            cap: cap.max(1),
        }
    }

    /// Reads `key`, marking it most-recently-used.
    fn get(&mut self, key: &K) -> Option<&mut V> {
        if !self.map.contains_key(key) {
            return None;
        }
        self.clock += 1;
        let stamp = self.clock;
        if let Some(entry) = self.map.get_mut(key) {
            entry.1 = stamp;
        }
        self.order.push_back((key.clone(), stamp));
        self.compact_if_needed();
        self.map.get_mut(key).map(|(value, _)| value)
    }

    /// Inserts or replaces `key`, marking it most-recently-used and evicting
    /// the least-recently-used entry when the table is full.
    fn insert(&mut self, key: K, value: V) {
        self.clock += 1;
        let stamp = self.clock;
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), (value, stamp));
        } else {
            while self.map.len() >= self.cap {
                self.evict_one();
            }
            self.map.insert(key.clone(), (value, stamp));
        }
        self.order.push_back((key, stamp));
        self.compact_if_needed();
    }

    /// Drops `key`; its queued recency pairs go stale and are skipped lazily.
    fn remove(&mut self, key: &K) {
        self.map.remove(key);
    }

    /// Live entry count.
    fn len(&self) -> usize {
        self.map.len()
    }

    /// Retains entries matching `f`, for the TTL sweep. Queued pairs for
    /// dropped keys go stale and are skipped lazily, same as [`Self::remove`].
    fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(|key, (value, _)| f(key, value));
    }

    /// Raises or lowers the bound, evicting immediately when the table is
    /// already over it. A cap of `0` floors at 1: an empty-forever table
    /// would make the feature silently dead rather than bounded.
    fn set_cap(&mut self, cap: usize) {
        self.cap = cap.max(1);
        while self.map.len() > self.cap {
            self.evict_one();
        }
    }

    /// Drops the least-recently-used live entry.
    ///
    /// Pops queue pairs until one still matches its map stamp; pairs whose
    /// key was removed or re-stamped since they were queued are skipped. The
    /// fallback arm is unreachable while the queue mirrors the map, but a
    /// table that cannot evict is worse than one that evicts arbitrarily.
    fn evict_one(&mut self) {
        while let Some((key, stamp)) = self.order.pop_front() {
            match self.map.get(&key) {
                Some((_, current)) if *current == stamp => {
                    self.map.remove(&key);
                    return;
                }
                _ => {}
            }
        }
        if let Some(key) = self.map.keys().next().cloned() {
            self.map.remove(&key);
        }
    }

    /// Rebuilds the queue without its dead pairs once it has grown past twice
    /// the cap. Amortized: each compaction is paid for by the reads that made
    /// the queue long.
    fn compact_if_needed(&mut self) {
        if self.order.len() <= self.cap.saturating_mul(2) + 64 {
            return;
        }
        let map = &self.map;
        self.order
            .retain(|(key, stamp)| map.get(key).is_some_and(|(_, current)| current == stamp));
    }
}

/// Session-keyed last-known-good providers.
///
/// Cheap to share: one `Mutex<HashMap>` behind an `&self` borrow, so the
/// router can hold it without an `Arc` per pin. Pins are swept on write, not
/// on a background timer — a `HashMap` this small does not need a janitor
/// task, and sweeping on write keeps the map bounded by traffic.
#[derive(Debug)]
pub struct LkgpPins {
    pins: Mutex<Lru<Strng, Pin>>,
    ttl: Duration,
}

impl LkgpPins {
    /// Builds an empty pin table with an explicit TTL and the default entry
    /// bound, [`DEFAULT_MAX_ENTRIES`].
    #[must_use]
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            pins: Mutex::new(Lru::with_cap(DEFAULT_MAX_ENTRIES)),
            ttl,
        }
    }

    /// Builds an empty pin table with [`DEFAULT_LKGP_TTL`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_ttl(DEFAULT_LKGP_TTL)
    }

    /// Overrides the entry bound, evicting immediately if already over it.
    ///
    /// Consuming-builder shape so the bound is set before the table is shared:
    /// a `&self` setter would need the lock on a table that may already serve
    /// requests, and the cap is a boot-time decision, not a runtime one.
    #[must_use]
    pub fn with_max_entries(self, max_entries: usize) -> Self {
        if let Ok(mut pins) = self.pins.lock() {
            pins.set_cap(max_entries);
        }
        self
    }

    /// Records `provider` as the last known good for `session`.
    ///
    /// Called on success only (`staleLkgpClear`'s counterpart). Any previous
    /// pin is overwritten, the map is swept first, and a table at its entry
    /// bound evicts its least-recently-used pin — so a burst of new sessions
    /// can neither leak expired entries nor grow the table without limit.
    pub fn record(&self, session: &str, provider: &ProviderId) {
        let Ok(mut pins) = self.pins.lock() else {
            // A poisoned pin table costs stickiness, not correctness: the
            // request that hit it already succeeded. Skip rather than panic a
            // live request.
            tracing::warn!("lkgp pin table poisoned, skipping record");
            return;
        };
        sweep(&mut pins, self.ttl);
        pins.insert(
            Strng::from(session),
            Pin {
                provider: provider.clone(),
                stored_at: Instant::now(),
            },
        );
    }

    /// Returns the live pin for `session`, sweeping expired entries and
    /// marking the hit most-recently-used.
    ///
    /// A poisoned table reads as "no pin", which degrades `Lkgp` to `Priority`.
    #[must_use]
    pub fn get(&self, session: &str) -> Option<ProviderId> {
        let mut pins = self.pins.lock().ok()?;
        sweep(&mut pins, self.ttl);
        pins.get(&Strng::from(session))
            .map(|p| p.provider.clone())
    }

    /// Drops the pin for `session`. Called when the pinned provider fails, so a
    /// single bad turn does not strand the session on a dead provider.
    pub fn clear(&self, session: &str) {
        if let Ok(mut pins) = self.pins.lock() {
            pins.remove(&Strng::from(session));
        }
    }

    /// Number of live pins, for `/metrics` and tests.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pins.lock().map_or(0, |mut p| {
            sweep(&mut p, self.ttl);
            p.len()
        })
    }

    /// Whether the pin table holds no live pins.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A cached-prefix count and the instant it goes stale.
#[derive(Clone, Copy, Debug)]
struct Prefix {
    tokens: u32,
    stored_at: Instant,
}

/// Session-keyed cached-prefix counts, per `(provider, model)`.
///
/// The table behind `Strategy::CacheOptimized`: a strategy that ranks on
/// "which target already holds this conversation's prefix" has nothing to rank
/// on until a reply reports the count, and a reply reports it exactly once — so
/// the count is written where the usage is read and looked up where the chain is
/// built. Three components rather than [`LkgpPins`]'s one because the count is
/// per target: two providers cache the same prefix independently, and the whole
/// question `cache-optimized` asks is which of them holds it.
///
/// Same shape and same reason as the pin table: one `Mutex<HashMap>` behind an
/// `&self` borrow, swept on access rather than by a janitor task.
#[derive(Debug)]
pub struct PrefixPins {
    prefixes: Mutex<Lru<(Strng, Strng, Strng), Prefix>>,
    ttl: Duration,
}

impl PrefixPins {
    /// Builds an empty table with an explicit TTL and the default entry
    /// bound, [`DEFAULT_MAX_ENTRIES`].
    #[must_use]
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            prefixes: Mutex::new(Lru::with_cap(DEFAULT_MAX_ENTRIES)),
            ttl,
        }
    }

    /// Builds an empty table with [`DEFAULT_PREFIX_TTL`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_ttl(DEFAULT_PREFIX_TTL)
    }

    /// Overrides the entry bound — see [`LkgpPins::with_max_entries`].
    #[must_use]
    pub fn with_max_entries(self, max_entries: usize) -> Self {
        if let Ok(mut prefixes) = self.prefixes.lock() {
            prefixes.set_cap(max_entries);
        }
        self
    }

    /// Records the prefix length `provider`'s reply reported for `session`.
    ///
    /// A zero is the absence of a signal, not a fact: no dialect spells "nothing
    /// was cached" as a number, so a provider that reports no cached count
    /// leaves whatever row is already there alone and the default rank stays
    /// neutral. Overwrites a previous count for the same triple, sweeps the
    /// map first, and evicts the least-recently-used row at the entry bound —
    /// so a burst of new sessions can neither leak expired entries nor grow
    /// the table without limit.
    pub fn record(&self, session: &str, provider: &ProviderId, model: &str, tokens: u32) {
        if tokens == 0 {
            return;
        }
        let Ok(mut prefixes) = self.prefixes.lock() else {
            // Same contract as the pin table: a poisoned table costs the
            // `cache-optimized` ranking, never correctness.
            tracing::warn!("cached-prefix table poisoned, skipping record");
            return;
        };
        sweep_prefixes(&mut prefixes, self.ttl);
        prefixes.insert(
            (
                Strng::from(session),
                Strng::from(provider.as_str()),
                Strng::from(model),
            ),
            Prefix {
                tokens,
                stored_at: Instant::now(),
            },
        );
    }

    /// The live cached-prefix count for this session on `provider:model`.
    ///
    /// Zero when there is no live row, which is what a candidate that never had
    /// a cached prefix reports anyway — so an unknown session degrades
    /// `cache-optimized` to its affinity fallback rather than mis-ranking. A
    /// hit marks the row most-recently-used.
    #[must_use]
    pub fn cached_prefix(&self, session: &str, provider: &ProviderId, model: &str) -> u32 {
        // A poisoned table reads as "no count", which degrades the ranking
        // exactly as an empty table does.
        let Some(mut prefixes) = self.prefixes.lock().ok() else {
            return 0;
        };
        sweep_prefixes(&mut prefixes, self.ttl);
        prefixes
            .get(&(
                Strng::from(session),
                Strng::from(provider.as_str()),
                Strng::from(model),
            ))
            .map_or(0, |p| p.tokens)
    }

    /// Number of live rows, for tests.
    #[must_use]
    pub fn len(&self) -> usize {
        self.prefixes.lock().map_or(0, |mut p| {
            sweep_prefixes(&mut p, self.ttl);
            p.len()
        })
    }

    /// Whether the table holds no live rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for PrefixPins {
    fn default() -> Self {
        Self::new()
    }
}

impl Default for LkgpPins {
    fn default() -> Self {
        Self::new()
    }
}

/// Drops every prefix row older than `ttl`.
fn sweep_prefixes(prefixes: &mut Lru<(Strng, Strng, Strng), Prefix>, ttl: Duration) {
    let now = Instant::now();
    prefixes.retain(|_, p| now.saturating_duration_since(p.stored_at) < ttl);
}

/// Drops every pin older than `ttl`.
///
/// `Instant::elapsed` cannot go backwards, so `checked_sub` is only ever
/// `Some` — but the API forces the check and `map_or(0, ...)` keeps that from
/// silently pinning a stale entry.
fn sweep(pins: &mut Lru<Strng, Pin>, ttl: Duration) {
    let now = Instant::now();
    pins.retain(|_, p| now.saturating_duration_since(p.stored_at) < ttl);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{LkgpPins, PrefixPins};
    use crate::contract::ProviderId;

    #[test]
    fn returns_pinned_provider_after_record() {
        let pins = LkgpPins::new();
        pins.record("s1", &ProviderId::new("groq"));
        assert_eq!(
            pins.get("s1").map(|p| p.as_str().to_owned()),
            Some("groq".to_owned())
        );
    }

    #[test]
    fn returns_none_when_session_unseen() {
        let pins = LkgpPins::new();
        assert!(pins.get("nope").is_none());
    }

    #[test]
    fn expires_pin_after_ttl() {
        let pins = LkgpPins::with_ttl(Duration::from_nanos(1));
        pins.record("s1", &ProviderId::new("groq"));
        std::thread::sleep(Duration::from_millis(2));
        assert!(pins.get("s1").is_none());
    }

    #[test]
    fn clears_pin_on_demand() {
        let pins = LkgpPins::new();
        pins.record("s1", &ProviderId::new("groq"));
        pins.clear("s1");
        assert!(pins.get("s1").is_none());
    }

    #[test]
    fn counts_only_live_pins() {
        let pins = LkgpPins::with_ttl(Duration::from_nanos(1));
        pins.record("s1", &ProviderId::new("groq"));
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(pins.len(), 0);
    }

    #[test]
    fn records_the_cached_prefix_for_one_target() {
        let prefixes = PrefixPins::new();
        prefixes.record("s1", &ProviderId::new("anthropic"), "opus", 9_000);
        assert_eq!(
            prefixes.cached_prefix("s1", &ProviderId::new("anthropic"), "opus"),
            9_000
        );
    }

    #[test]
    fn two_providers_of_one_session_are_separate_rows() {
        let prefixes = PrefixPins::new();
        prefixes.record("s1", &ProviderId::new("anthropic"), "opus", 9_000);
        prefixes.record("s1", &ProviderId::new("openai"), "gpt", 40);
        let warm = ProviderId::new("anthropic");
        let cold = ProviderId::new("openai");
        assert_eq!(prefixes.cached_prefix("s1", &warm, "opus"), 9_000);
        assert_eq!(prefixes.cached_prefix("s1", &cold, "gpt"), 40);
        // A target that never served this session has no count at all.
        assert_eq!(prefixes.cached_prefix("s1", &cold, "opus"), 0);
    }

    #[test]
    fn a_zero_reported_leaves_the_live_row_alone() {
        let prefixes = PrefixPins::new();
        prefixes.record("s1", &ProviderId::new("anthropic"), "opus", 9_000);
        // A reply that reports no cached count is the absence of a signal, so
        // it must not erase the count a warmer reply earned.
        prefixes.record("s1", &ProviderId::new("anthropic"), "opus", 0);
        assert_eq!(
            prefixes.cached_prefix("s1", &ProviderId::new("anthropic"), "opus"),
            9_000
        );
    }

    #[test]
    fn a_count_outliving_the_window_stops_ranking() {
        let prefixes = PrefixPins::with_ttl(Duration::from_nanos(1));
        prefixes.record("s1", &ProviderId::new("anthropic"), "opus", 9_000);
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(
            prefixes.cached_prefix("s1", &ProviderId::new("anthropic"), "opus"),
            0
        );
        assert!(prefixes.is_empty());
    }

    #[test]
    fn lkgp_caps_at_the_entry_bound_and_keeps_the_hottest() {
        let pins = LkgpPins::new();
        for i in 0..10_000 {
            pins.record(&format!("s{i}"), &ProviderId::new("groq"));
        }
        // Touch `s0` so it is the hottest row before the flood: the cap must
        // evict the coldest entries, not the first-written ones.
        assert!(pins.get("s0").is_some());
        for i in 10_000..12_000 {
            pins.record(&format!("s{i}"), &ProviderId::new("groq"));
        }
        assert_eq!(pins.len(), 10_000);
        // The touched row survived; the oldest untouched ones did not.
        assert!(pins.get("s0").is_some());
        assert!(pins.get("s1").is_none());
        assert!(pins.get("s11999").is_some());
    }

    #[test]
    fn prefix_caps_at_the_entry_bound_and_keeps_the_hottest() {
        let prefixes = PrefixPins::new();
        for i in 0..10_000 {
            prefixes.record(&format!("s{i}"), &ProviderId::new("anthropic"), "opus", 9_000);
        }
        assert_eq!(
            prefixes.cached_prefix("s0", &ProviderId::new("anthropic"), "opus"),
            9_000
        );
        for i in 10_000..12_000 {
            prefixes.record(
                &format!("s{i}"),
                &ProviderId::new("anthropic"),
                "opus",
                9_000,
            );
        }
        assert_eq!(prefixes.len(), 10_000);
        assert_eq!(
            prefixes.cached_prefix("s0", &ProviderId::new("anthropic"), "opus"),
            9_000
        );
        assert_eq!(
            prefixes.cached_prefix("s1", &ProviderId::new("anthropic"), "opus"),
            0
        );
        assert_eq!(
            prefixes.cached_prefix("s11999", &ProviderId::new("anthropic"), "opus"),
            9_000
        );
    }

    #[test]
    fn max_entries_overrides_the_default_bound() {
        let pins = LkgpPins::new().with_max_entries(3);
        for i in 0..5 {
            pins.record(&format!("s{i}"), &ProviderId::new("groq"));
        }
        assert_eq!(pins.len(), 3);
        assert!(pins.get("s0").is_none());
        assert!(pins.get("s4").is_some());
    }
}
