use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) type Key = (u32, u32, u32);

const AGAIN_MS: u64 = 60_000;
const PROTECT_MS: u64 = 300_000;
pub(crate) const PROTECTED_SHARE: (usize, usize) = (3, 4);
const MOST_NAMES: usize = 65_536;

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&on) = ON.get() {
        return on;
    }
    let Some(dedicated) = crate::texheap::card_vram() else { return false };
    *ON.get_or_init(|| {
        let on = wanted(std::env::var("LARP_KEPT_AGAIN").ok().as_deref(), dedicated);
        if on {
            tracing::info!(
                "LARP_KEPT_AGAIN=1: a kept texture asked for again within {} s of its drop is protected while it is used \
                 at least every {} s (at most {} of {} of the kept textures): when it comes up to be dropped it is kept \
                 as if new and the next one goes",
                AGAIN_MS / 1000,
                PROTECT_MS / 1000,
                PROTECTED_SHARE.0,
                PROTECTED_SHARE.1
            );
        } else if crate::texheap::compacting_card(dedicated) {
            tracing::info!("LARP_KEPT_AGAIN=0: SLRU/2Q kept-mip protection disabled (FIFO/LRU)");
        }
        on
    })
}

fn wanted(var: Option<&str>, dedicated: u64) -> bool {
    crate::texheap::compacting_card(dedicated) && !var.is_some_and(|v| v.trim() == "0")
}

pub(crate) fn now_ms() -> u64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

#[derive(Default)]
pub(crate) struct Guard {
    dropped: HashMap<Key, u64>,
    protected: HashMap<Key, u64>,
    /// `protected` by last use, oldest first. At the limit, most textures found or dropped lower it by
    /// one, so the oldest name must be found without a pass over all of them: this runs under the
    /// store's lock on the title's render thread.
    by_use: BTreeSet<(u64, Key)>,
    forced: Option<bool>,
}

impl Guard {
    #[cfg(test)]
    pub(crate) fn forced(on: bool) -> Self {
        Self { forced: Some(on), ..Self::default() }
    }

    pub(crate) fn active(&self) -> bool {
        self.forced.unwrap_or_else(on)
    }

    fn protect(&mut self, name: Key, now: u64) {
        if let Some(last) = self.protected.insert(name, now) {
            self.by_use.remove(&(last, name));
        }
        self.by_use.insert((now, name));
    }

    fn unprotect(&mut self, name: Key) {
        if let Some(last) = self.protected.remove(&name) {
            self.by_use.remove(&(last, name));
        }
    }

    pub(crate) fn hold_to(&mut self, limit: usize) {
        while self.protected.len() > limit {
            let Some((_, name)) = self.by_use.pop_first() else { return };
            self.protected.remove(&name);
        }
    }

    pub(crate) fn dropped(&mut self, name: Key, now: u64) {
        add(DROPS, 1);
        self.unprotect(name);
        if self.dropped.len() >= MOST_NAMES {
            prune(&mut self.dropped, |&at| at);
        }
        self.dropped.insert(name, now);
    }

    pub(crate) fn asked(&mut self, name: Key, now: u64, limit: usize) {
        let Some(at) = self.dropped.remove(&name) else { return };
        add(AGAIN, 1);
        if now.saturating_sub(at) > AGAIN_MS {
            return;
        }
        add(AGAIN_SOON, 1);
        if self.protected.len() >= limit {
            while let Some(&(last, old)) = self.by_use.first()
                && now.saturating_sub(last) > PROTECT_MS
            {
                self.unprotect(old);
            }
        }
        if self.protected.len() < limit.min(MOST_NAMES) {
            self.protect(name, now);
        }
    }

    pub(crate) fn found(&mut self, name: Key, now: u64) {
        if self.protected.contains_key(&name) {
            self.protect(name, now);
        }
    }

    pub(crate) fn pass_over(&mut self, name: Key, bytes: u64, now: u64) -> bool {
        let Some(&last) = self.protected.get(&name) else { return false };
        if now.saturating_sub(last) > PROTECT_MS {
            self.unprotect(name);
            return false;
        }
        add(CHANCES, 1);
        add(CHANCE_BYTES, bytes);
        true
    }

    pub(crate) fn holding(&self) -> usize {
        self.protected.len()
    }
}

pub(crate) fn limit(kept: usize) -> usize {
    kept * PROTECTED_SHARE.0 / PROTECTED_SHARE.1
}

fn prune<V>(map: &mut HashMap<Key, V>, at: impl Fn(&V) -> u64) {
    let mut times: Vec<u64> = map.values().map(&at).collect();
    let mid = times.len() / 2;
    let (_, &mut cut, _) = times.select_nth_unstable(mid);
    let before = map.len();
    map.retain(|_, v| at(v) >= cut);
    if map.len() == before {
        map.clear();
    }
}

const DROPS: usize = 0;
const AGAIN: usize = 1;
const AGAIN_SOON: usize = 2;
const CHANCES: usize = 3;
const CHANCE_BYTES: usize = 4;
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
pub(crate) static HOLDING: AtomicU64 = AtomicU64::new(0);

fn add(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Relaxed);
}

pub(crate) fn second() {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    static WAS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    if !on() {
        return;
    }
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let t = last.get_or_insert_with(std::time::Instant::now);
        if t.elapsed() < std::time::Duration::from_secs(30) {
            return;
        }
        *t = std::time::Instant::now();
    }
    let c: [u64; 5] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let d: [u64; 5] = std::array::from_fn(|i| c[i] - WAS[i].swap(c[i], Relaxed));
    if c[DROPS] == 0 {
        return;
    }
    tracing::info!("{}", line(&c, &d, HOLDING.load(Relaxed)));
}

fn per_1000(n: u64, of: u64) -> f64 {
    n as f64 * 1000.0 / of.max(1) as f64
}

fn line(c: &[u64; 5], d: &[u64; 5], holding: u64) -> String {
    format!(
        "kept textures asked again (LARP_KEPT_AGAIN=1): the last 30 s: drops {}, asked again {} ({:.1} per 1000 drops; \
         within {} s {}), drops passed over (protected) {} ({} MB kept); the run: drops {}, asked again {} ({:.1} per \
         1000), passed over {} ({} MB); textures protected now {holding}",
        d[DROPS],
        d[AGAIN],
        per_1000(d[AGAIN], d[DROPS]),
        AGAIN_MS / 1000,
        d[AGAIN_SOON],
        d[CHANCES],
        d[CHANCE_BYTES] >> 20,
        c[DROPS],
        c[AGAIN],
        per_1000(c[AGAIN], c[DROPS]),
        c[CHANCES],
        c[CHANCE_BYTES] >> 20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Key = (1, 2, 0);
    const B: Key = (3, 4, 1);

    #[test]
    fn a_texture_asked_again_soon_is_protected_while_used() {
        let mut g = Guard::default();
        g.dropped(A, 1_000);
        g.asked(A, 5_000, 10);
        assert_eq!(g.holding(), 1);
        assert!(g.pass_over(A, 1 << 20, 6_000));
        assert!(g.pass_over(A, 1 << 20, 7_000), "protected, not a one-time chance");
        g.found(A, 100_000);
        assert!(g.pass_over(A, 0, 100_000 + PROTECT_MS));
        assert!(!g.pass_over(A, 0, 100_001 + PROTECT_MS));
        assert_eq!(g.holding(), 0);
    }

    #[test]
    fn a_late_re_ask_or_one_never_dropped_earns_nothing() {
        let mut g = Guard::default();
        g.dropped(A, 0);
        g.asked(A, AGAIN_MS + 1, 10);
        assert!(!g.pass_over(A, 0, AGAIN_MS + 2));
        g.asked(B, 10, 10);
        assert!(!g.pass_over(B, 0, 11));
    }

    #[test]
    fn the_protected_names_are_bounded_and_a_drop_ends_protection() {
        let mut g = Guard::default();
        for i in 0..5u32 {
            g.dropped((i, 0, 0), 0);
            g.asked((i, 0, 0), 10, 3);
        }
        assert_eq!(g.holding(), 3);
        assert!(!g.pass_over((4, 0, 0), 0, 20), "past the limit: not protected");
        g.dropped((0, 0, 0), 30);
        assert_eq!(g.holding(), 2);
        assert_eq!(limit(4), 3);
        assert_eq!(limit(1), 0);
    }

    #[test]
    fn a_cycle_larger_than_the_cache_keeps_its_protected_part() {
        fn run(protect: bool) -> (u64, u64) {
            let mut g = Guard::default();
            let mut kept: std::collections::VecDeque<Key> = std::collections::VecDeque::new();
            let (mut misses, mut asks) = (0u64, 0u64);
            let mut now = 0;
            for _round in 0..50 {
                for i in 0..6u32 {
                    now += 100;
                    let k = (i, 0, 0);
                    asks += 1;
                    if let Some(p) = kept.iter().position(|&x| x == k) {
                        kept.remove(p);
                        g.found(k, now);
                    } else {
                        misses += 1;
                        g.asked(k, now, limit(4));
                    }
                    kept.push_back(k);
                    let mut passes = 0;
                    while kept.len() > 4 {
                        let oldest = kept.pop_front().unwrap();
                        if protect && passes < kept.len() + 1 && g.pass_over(oldest, 0, now) {
                            kept.push_back(oldest);
                            passes += 1;
                            continue;
                        }
                        g.dropped(oldest, now);
                    }
                }
            }
            (misses, asks)
        }
        let (lru, asks) = run(false);
        let (guarded, _) = run(true);
        assert_eq!(lru, asks, "oldest first misses every ask of a cycle past the cache");
        assert!(guarded * 10 < lru * 6, "protection keeps part of the cycle: {guarded} of {asks} missed");
    }

    #[test]
    fn only_a_card_under_ten_gib_protects_and_zero_turns_it_off() {
        assert!(!wanted(None, 32 << 30));
        assert!(!wanted(None, 10 << 30));
        assert!(!wanted(Some("1"), 24 << 30));
        assert!(!wanted(None, 0));
        assert!(wanted(None, (10 << 30) - 1));
        assert!(wanted(Some("1"), 6 << 30));
        assert!(!wanted(Some("0"), 6 << 30));
        assert!(!wanted(Some(" 0 "), 8 << 30));
    }

    #[test]
    fn protections_past_the_share_of_a_shrunk_store_go_least_recently_used_first() {
        let mut g = Guard::forced(true);
        for i in 0..6u32 {
            g.dropped((i, 0, 0), 0);
            g.asked((i, 0, 0), 10 + u64::from(i), limit(8));
        }
        assert_eq!(g.holding(), 6);
        g.found((0, 0, 0), 100);
        g.hold_to(limit(4));
        assert_eq!(g.holding(), 3);
        assert!(g.pass_over((0, 0, 0), 0, 101), "the one found last stays");
        assert!(g.pass_over((5, 0, 0), 0, 101));
        assert!(g.pass_over((4, 0, 0), 0, 101));
        assert!(!g.pass_over((1, 0, 0), 0, 101));
        g.hold_to(limit(1));
        assert_eq!(g.holding(), 0);
        assert!(Guard::forced(true).active());
        assert!(!Guard::forced(false).active());
    }

    /// What the guard protects, worked out the plain way: every name looked at and sorted each time.
    #[derive(Default)]
    struct Plain {
        dropped: HashMap<Key, u64>,
        protected: HashMap<Key, u64>,
        expired: usize,
    }

    impl Plain {
        fn hold_to(&mut self, limit: usize) {
            let mut by_use: Vec<(u64, Key)> = self.protected.iter().map(|(&name, &last)| (last, name)).collect();
            by_use.sort_unstable();
            for (_, name) in by_use.into_iter().take(self.protected.len().saturating_sub(limit)) {
                self.protected.remove(&name);
            }
        }

        fn asked(&mut self, name: Key, now: u64, limit: usize) {
            let Some(at) = self.dropped.remove(&name) else { return };
            if now.saturating_sub(at) > AGAIN_MS {
                return;
            }
            if self.protected.len() >= limit {
                let before = self.protected.len();
                self.protected.retain(|_, &mut last| now.saturating_sub(last) <= PROTECT_MS);
                self.expired += before - self.protected.len();
            }
            if self.protected.len() < limit {
                self.protected.insert(name, now);
            }
        }
    }

    #[test]
    fn the_guard_protects_the_same_names_as_sorting_them_all_each_time() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let (mut g, mut plain) = (Guard::forced(true), Plain::default());
        let (mut now, mut held, mut expired) = (0, 0, 0);
        for _ in 0..200_000 {
            // Several steps share a millisecond, as a burst of textures in one frame does; a few are long apart.
            now += [0, 0, 0, 1, 40, 9_000][random(6) as usize];
            let name = (random(60) as u32, random(2) as u32, 0);
            match random(5) {
                0 | 1 => {
                    let limit = random(50) as usize;
                    g.asked(name, now, limit);
                    plain.asked(name, now, limit);
                }
                2 => {
                    g.dropped(name, now);
                    plain.protected.remove(&name);
                    plain.dropped.insert(name, now);
                }
                3 => {
                    g.found(name, now);
                    if let Some(last) = plain.protected.get_mut(&name) {
                        *last = now;
                    }
                    let last = plain.protected.get(&name).copied();
                    let kept = last.is_some_and(|last| now.saturating_sub(last) <= PROTECT_MS);
                    assert_eq!(g.pass_over(name, 0, now), kept);
                }
                _ => {
                    let old = (random(60) as u32, random(2) as u32, 0);
                    let last = plain.protected.get(&old).copied();
                    let kept = last.is_some_and(|last| now.saturating_sub(last) <= PROTECT_MS);
                    if last.is_some() && !kept {
                        plain.protected.remove(&old);
                        expired += 1;
                    }
                    assert_eq!(g.pass_over(old, 0, now), kept);
                    let limit = random(50) as usize;
                    held += usize::from(plain.protected.len() > limit);
                    g.hold_to(limit);
                    plain.hold_to(limit);
                }
            }
            assert_eq!(g.protected, plain.protected);
            assert_eq!(g.by_use, plain.protected.iter().map(|(&name, &last)| (last, name)).collect());
        }
        assert!(held > 1_000 && expired > 10, "too few steps reached: {held} held, {expired} expired");
        assert!(plain.expired > 10, "too few expired at the limit: {}", plain.expired);
    }

    #[test]
    #[ignore = "timing"]
    fn holding_one_name_over_the_limit_does_not_cost_a_pass_over_all_of_them() {
        const NAMES: u32 = 7_500;
        let mut g = Guard::forced(true);
        for i in 0..NAMES {
            g.dropped((i, 0, 0), 0);
            g.asked((i, 0, 0), u64::from(i % 1_000), usize::MAX);
        }
        let start = std::time::Instant::now();
        for left in (0..NAMES as usize).rev() {
            g.hold_to(left);
        }
        let each = start.elapsed() / NAMES;
        println!("{each:?} for each name let go, from {NAMES} protected");
        assert_eq!(g.holding(), 0);
        assert!(each < std::time::Duration::from_micros(20), "{each:?}");
    }

    #[test]
    fn the_table_is_pruned_to_its_newer_half() {
        let mut m: HashMap<Key, u64> = (0..10u32).map(|i| ((i, 0, 0), u64::from(i))).collect();
        prune(&mut m, |&at| at);
        assert_eq!(m.len(), 5);
        assert!(m.values().all(|&at| at > 4));
    }

    #[test]
    fn the_line_gives_the_rate_per_1000_drops() {
        let c = [1000, 300, 250, 40, 80 << 20];
        let l = line(&c, &c, 12);
        assert!(l.contains("drops 1000, asked again 300 (300.0 per 1000 drops; within 60 s 250)"), "{l}");
        assert!(l.contains("drops passed over (protected) 40 (80 MB kept)"), "{l}");
        assert!(l.ends_with("textures protected now 12"), "{l}");
    }
}
