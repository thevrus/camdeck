//! The single path to the camera: serial, rate-limited, and guarded against forbidden selectors.
//! Port of `Sources/UVCKit/UVCTransport.swift`, wrapping a [`ControlBackend`] instead of a raw USB channel.

use crate::backend::{BackendError, ControlBackend, Query, Result};
use crate::control::StandardControl;
use crate::profile::{self, DeviceProfile};
use crate::topology::{ExtensionUnit, Topology};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

/// Spacing rules for control requests. Pure (time, in seconds, is passed in), so it is unit-testable.
/// The vendor app crashed at ~400 req/s, hence a hard cap well below that.
#[derive(Clone, Debug)]
pub struct RateLimiter {
    /// Minimum gap between two requests, in seconds.
    pub min_spacing: f64,
    /// Hard cap on requests in any one-second window.
    pub max_per_second: usize,
    recent: Vec<f64>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(0.005, 100)
    }
}

impl RateLimiter {
    pub fn new(min_spacing: f64, max_per_second: usize) -> Self {
        Self { min_spacing, max_per_second: max_per_second.max(1), recent: Vec::new() }
    }

    /// Reserves a slot for a request that wants to go at `now`; returns the time it may go.
    pub fn reserve(&mut self, now: f64) -> f64 {
        let mut t = now;
        if let Some(&last) = self.recent.last() {
            t = t.max(last + self.min_spacing);
        }
        self.recent.retain(|&r| r > t - 1.0);
        if self.recent.len() >= self.max_per_second {
            t = t.max(self.recent[self.recent.len() - self.max_per_second] + 1.0);
            self.recent.retain(|&r| r > t - 1.0);
        }
        self.recent.push(t);
        t
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic in a backend call must not wedge every later request.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Clock = Box<dyn Fn() -> f64 + Send + Sync>;
type Sleeper = Box<dyn Fn(f64) + Send + Sync>;

/// Process-wide serial lock plus rate limiter: every control request of every device goes through
/// [`Scheduler::perform`], one at a time, spaced by the limiter.
pub struct Scheduler {
    limiter: Mutex<RateLimiter>,
    /// Serializes `perform` (the limiter lock alone is released before the body runs).
    serial: Mutex<()>,
    clock: Clock,
    sleep: Sleeper,
}

impl Scheduler {
    /// Real clock (seconds since first use) and real sleeping.
    pub fn new(limiter: RateLimiter) -> Self {
        static START: OnceLock<Instant> = OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        Self::with_clock(
            limiter,
            move || start.elapsed().as_secs_f64(),
            |secs| std::thread::sleep(Duration::from_secs_f64(secs)),
        )
    }

    /// Injectable clock and sleep, for tests.
    pub fn with_clock(
        limiter: RateLimiter,
        clock: impl Fn() -> f64 + Send + Sync + 'static,
        sleep: impl Fn(f64) + Send + Sync + 'static,
    ) -> Self {
        Self { limiter: Mutex::new(limiter), serial: Mutex::new(()), clock: Box::new(clock), sleep: Box::new(sleep) }
    }

    /// A scheduler that never waits, so tests stay fast.
    pub fn instant() -> Self {
        Self::with_clock(RateLimiter::new(0.0, 1_000_000), || 0.0, |_| {})
    }

    /// The process-wide scheduler every transport uses unless given another.
    pub fn shared() -> Arc<Scheduler> {
        static SHARED: LazyLock<Arc<Scheduler>> = LazyLock::new(|| Arc::new(Scheduler::new(RateLimiter::default())));
        SHARED.clone()
    }

    /// Runs `body` as one request: alone (process-wide serial lock) and after a limiter slot. For OS requests
    /// made outside a backend call (e.g. probing a device during enumeration). Grants no [`Permit`], so it
    /// cannot reach a [`ControlBackend`].
    pub fn perform<T>(&self, body: impl FnOnce() -> T) -> T {
        let _serial = lock(&self.serial);
        self.wait_turn();
        body()
    }

    /// Like [`Scheduler::perform`], and hands `body` the [`Permit`] a backend call needs. Only the transport
    /// calls this, after the forbidden-selector guard.
    pub(crate) fn perform_permitted<T>(&self, body: impl FnOnce(&Permit<'_>) -> T) -> T {
        let _serial = lock(&self.serial);
        self.wait_turn();
        body(&Permit { scheduler: self })
    }

    /// Reserves one limiter slot and sleeps until it comes. The caller holds the serial lock.
    fn wait_turn(&self) {
        let now = (self.clock)();
        let at = lock(&self.limiter).reserve(now);
        if at > now {
            (self.sleep)(at - now);
        }
    }
}

/// Proof that a backend call comes from [`Transport`]: every [`ControlBackend`] method takes one, and outside
/// this module only test builds can make one (`Permit::for_tests`, behind `cfg(test)` / the `fake` feature).
/// So the forbidden-selector guard and the scheduler cannot be bypassed through the public API.
///
/// It covers one OS request. A backend that needs several requests for one call (a read of PAN and TILT,
/// a get-then-set, a menu walk) calls [`Permit::pace`] before each request after the first, so the
/// 100 requests/s cap counts wire requests, not trait calls.
///
/// ```compile_fail
/// // Not constructible outside camdeck-core:
/// let p = camdeck_core::transport::Permit { scheduler: &camdeck_core::transport::Scheduler::instant() };
/// ```
pub struct Permit<'a> {
    scheduler: &'a Scheduler,
}

impl Permit<'_> {
    /// Waits for the next limiter slot. Call before every OS request after the first within one backend call.
    /// The serial lock is already held for the whole call, so this only spaces requests.
    pub fn pace(&self) {
        self.scheduler.wait_turn();
    }
}

#[cfg(any(test, feature = "fake"))]
impl<'a> Permit<'a> {
    /// A permit outside the transport, for backend unit tests only. `pace` reserves slots on `scheduler`.
    /// Not available in normal builds (needs `cfg(test)` or the `fake` feature).
    pub fn for_tests(scheduler: &'a Scheduler) -> Self {
        Permit { scheduler }
    }
}

/// Extension-unit selector that must never be written.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ForbiddenSelectorKey {
    /// Lowercase GUID.
    pub guid: String,
    pub selector: i64,
}

impl ForbiddenSelectorKey {
    pub fn new(guid: &str, selector: i64) -> Self {
        Self { guid: guid.to_lowercase(), selector }
    }
}

/// XU GUID and mode-switch selector of `Insta360LinkDriver.forbiddenSelectors` (a code driver in Swift,
/// so it is not in a profile JSON; the bundled Link profile lists the same pair).
pub const INSTA360_LINK_XU_GUID: &str = "faf1672d-b71b-4793-8c91-7b1c9b7f95f8";
pub const INSTA360_LINK_MODE_SWITCH_SELECTOR: i64 = 17;

/// Every forbidden selector the given profiles declare, resolved to GUIDs.
pub fn forbidden_from_profiles(profiles: &[DeviceProfile]) -> HashSet<ForbiddenSelectorKey> {
    profiles
        .iter()
        .flat_map(|p| p.forbidden_selectors.iter().map(|f| ForbiddenSelectorKey::new(&p.guid_for(&f.unit), f.selector)))
        .collect()
}

/// Union of every forbidden selector from the bundled profiles and the Insta360 code driver
/// (Swift `DriverRegistry.allForbiddenSelectors`, minus user profiles; add those with
/// [`forbidden_from_profiles`]).
pub fn all_forbidden_selectors() -> &'static HashSet<ForbiddenSelectorKey> {
    static ALL: LazyLock<HashSet<ForbiddenSelectorKey>> = LazyLock::new(|| {
        let mut s = forbidden_from_profiles(profile::bundled());
        s.insert(ForbiddenSelectorKey::new(INSTA360_LINK_XU_GUID, INSTA360_LINK_MODE_SWITCH_SELECTOR));
        s
    });
    &ALL
}

/// Refuses (unit, selector) if it is an extension-unit selector on the list. Ids that are not
/// extension units (camera terminal, processing unit) always pass.
pub fn guard_write(topology: &Topology, forbidden: &HashSet<ForbiddenSelectorKey>, unit: u8, selector: u8) -> Result<()> {
    let Some(xu) = topology.extension_unit(unit) else { return Ok(()) };
    if forbidden.contains(&ForbiddenSelectorKey::new(&xu.guid, i64::from(selector))) {
        return Err(BackendError::Forbidden(format!("{} selector {selector}", xu.guid)));
    }
    Ok(())
}

/// A reentrant lock (Swift uses `NSRecursiveLock`): a thread inside [`Transport::with_rmw_lock`] may call
/// [`Transport::read_modify_write`] (which takes the same lock) without deadlocking.
#[derive(Default)]
struct RmwLock {
    inner: Mutex<()>,
    owner: Mutex<Option<ThreadId>>,
}

impl RmwLock {
    fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = thread::current().id();
        if *lock(&self.owner) == Some(me) {
            return f();
        }
        let _held = lock(&self.inner);
        *lock(&self.owner) = Some(me);
        // Clears the owner even if `f` panics, before `_held` is released.
        struct Release<'a>(&'a Mutex<Option<ThreadId>>);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                *lock(self.0) = None;
            }
        }
        let _release = Release(&self.owner);
        f()
    }
}

pub struct Transport<B: ControlBackend> {
    topology: Topology,
    forbidden: HashSet<ForbiddenSelectorKey>,
    backend: B,
    scheduler: Arc<Scheduler>,
    /// Held across a read-modify-write so two writers cannot interleave. Reentrant.
    rmw_lock: RmwLock,
    /// GET_LEN answers keyed by (unit, selector); fixed per device, so asked once.
    lengths: Mutex<HashMap<(u8, u8), usize>>,
}

impl<B: ControlBackend> Transport<B> {
    /// Default forbidden list ([`all_forbidden_selectors`]) and the shared scheduler.
    pub fn new(backend: B, topology: Topology) -> Self {
        Self::with_options(backend, topology, all_forbidden_selectors().clone(), Scheduler::shared())
    }

    /// `forbidden` adds to [`all_forbidden_selectors`]; it can never remove a bundled or built-in key.
    pub fn with_options(
        backend: B,
        topology: Topology,
        mut forbidden: HashSet<ForbiddenSelectorKey>,
        scheduler: Arc<Scheduler>,
    ) -> Self {
        forbidden.extend(all_forbidden_selectors().iter().cloned());
        Self { topology, forbidden, backend, scheduler, rmw_lock: RmwLock::default(), lengths: Mutex::new(HashMap::new()) }
    }

    pub fn topology(&self) -> &Topology {
        &self.topology
    }

    pub fn forbidden(&self) -> &HashSet<ForbiddenSelectorKey> {
        &self.forbidden
    }

    /// The wrapped backend, for inspection only (diagnostics such as the Windows XU-to-KS-node map). It
    /// cannot issue requests: every [`ControlBackend`] method needs a [`Permit`], and backends expose no
    /// public method that reaches the device (part of the backend contract, see [`crate::backend`]).
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Errors with `Forbidden` if (unit, selector) is an extension-unit selector on the list.
    pub fn guard_write(&self, unit: u8, selector: u8) -> Result<()> {
        guard_write(&self.topology, &self.forbidden, unit, selector)
    }

    fn unit(&self, id: u8) -> Result<&ExtensionUnit> {
        self.topology.extension_unit(id).ok_or_else(|| BackendError::NoUnit(format!("extension unit {id}")))
    }

    pub fn standard_get(&self, control: &StandardControl, query: Query) -> Result<Vec<i64>> {
        self.scheduler.perform_permitted(|p| self.backend.standard_get(p, control, query))
    }

    pub fn standard_set(&self, control: &StandardControl, values: &[i64]) -> Result<()> {
        self.scheduler.perform_permitted(|p| self.backend.standard_set(p, control, values))
    }

    pub fn xu_get(&self, unit: u8, selector: u8, query: Query, len: usize) -> Result<Vec<u8>> {
        let xu = self.unit(unit)?;
        self.scheduler.perform_permitted(|p| self.backend.xu_get(p, xu, selector, query, len))
    }

    /// SET_CUR. Refuses forbidden extension-unit selectors before anything reaches the backend.
    pub fn xu_set(&self, unit: u8, selector: u8, data: &[u8]) -> Result<()> {
        self.guard_write(unit, selector)?;
        let xu = self.unit(unit)?;
        self.scheduler.perform_permitted(|p| self.backend.xu_set(p, xu, selector, data))
    }

    /// GET_LEN (u16 LE), cached per (unit, selector).
    pub fn xu_len(&self, unit: u8, selector: u8) -> Result<usize> {
        if let Some(&n) = lock(&self.lengths).get(&(unit, selector)) {
            return Ok(n);
        }
        let b = self.xu_get(unit, selector, Query::Len, 2)?;
        if b.len() < 2 {
            return Err(BackendError::ShortRead { expected: 2, got: b.len() });
        }
        let n = usize::from(b[0]) | usize::from(b[1]) << 8;
        lock(&self.lengths).insert((unit, selector), n);
        Ok(n)
    }

    /// Reads `len` bytes, lets `modify` change them, writes them back, all under one lock.
    /// The guard runs before the read, so a forbidden selector is not even read. A short read is an
    /// error, so a device-sized buffer never goes back truncated.
    pub fn read_modify_write(
        &self,
        unit: u8,
        selector: u8,
        len: usize,
        modify: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    ) -> Result<()> {
        self.guard_write(unit, selector)?;
        self.with_rmw_lock(|| {
            let cur = self.xu_get(unit, selector, Query::Cur, len)?;
            if cur.len() != len {
                return Err(BackendError::ShortRead { expected: len, got: cur.len() });
            }
            let data = modify(&cur)?;
            self.xu_set(unit, selector, &data)
        })
    }

    /// Runs `f` holding the read-modify-write lock, for callers composing their own read-modify-write
    /// (Swift `withRMWLock`). The lock is reentrant, like Swift's `NSRecursiveLock`: `f` may call
    /// [`Transport::read_modify_write`] or nest `with_rmw_lock`. Every request inside still goes through the
    /// guard and the scheduler.
    pub fn with_rmw_lock<T>(&self, f: impl FnOnce() -> T) -> T {
        self.rmw_lock.run(f)
    }
}
