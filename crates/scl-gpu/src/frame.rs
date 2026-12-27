//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
//!
//! Adaptive pacing (`SCL_ADAPTIVE_PACING=1`) is adapted from skuza-oss/vodka
//! v0.9.0-rc.4 (`crates/larp-gpu/src/framepace.rs`, tag
//! 2c103816123d2fb1e4d79acba11674e3e5d9d4dc), GPL-3.0-or-later.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

mod adaptive;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// The present's flip event: the only blocking wait adaptive pacing replaces.
const FLIP: u32 = 2;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Final spin-wait margin before a frame-wait deadline (`1.5 ms`), absorbing
/// Windows `sleep()` timer overshoot (~0.5–1.5 ms) for smooth 30/40/60 FPS cap
/// frame pacing.
const SPIN_MARGIN: Duration = Duration::from_micros(1500);

/// Splits a wait duration into `(coarse_sleep, spin_tail)`: sleeps up to
/// [`SPIN_MARGIN`] before the deadline and spins the remaining tail.
fn sleep_spin_split(wait: Duration) -> (Duration, Duration) {
    if wait.is_zero() {
        return (Duration::ZERO, Duration::ZERO);
    }
    if wait > SPIN_MARGIN {
        (wait - SPIN_MARGIN, SPIN_MARGIN)
    } else {
        (Duration::ZERO, wait)
    }
}

/// Hybrid sleep + `SPIN_MARGIN` spin tail wait; returns immediately when
/// `wait` is zero.
fn sleep_then_spin(wait: Duration) {
    if wait.is_zero() {
        return;
    }
    let Some(deadline) = Instant::now().checked_add(wait) else {
        return;
    };
    let (coarse, _) = sleep_spin_split(wait);
    if !coarse.is_zero() {
        std::thread::sleep(coarse);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

/// Whether adaptive pacing may replace the wait for an event of `kind`: only a
/// blocking flip wait. Polls, origin and vblank waits keep the clock's timing.
fn adaptive_wait(kind: u32, poll: bool) -> bool {
    !poll && kind == FLIP
}

/// Uses the adaptive hold only when it fits the call's finite timeout; a longer
/// hold leaves the original tick wait untouched so it cannot manufacture a
/// timeout or replace a successful wait with an artificial one.
fn adaptive_hold(initial: Duration, held: Option<Duration>, limit: Duration) -> Duration {
    match held {
        Some(hold) if hold <= limit => hold,
        _ => initial,
    }
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// When the last frame began, for even pacing ([`even_pacing`]).
static LAST_BEGIN: Mutex<Option<Instant>> = Mutex::new(None);

/// `SCL_EVEN_PACING=1`: frames begin at least one interval apart, never
/// sooner to catch up (see [`wait`]). Off unless set. (Zelbrad/VIda-SCL 6426a77.)
fn even_pacing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::envshim::var("SCL_EVEN_PACING").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("frame pacing: even (a frame begins at least one interval after the last, never sooner to catch up)");
        }
        on
    })
}
/// Live `frame_rate` override from F10 (`scl_hle::settings::asking`, issue #219):
/// `(interval_us, until_frame)`. When the title commits a live `frame_rate` change,
/// its `frame_settings_apply_display_q` reads the previous value and calls
/// `SetFrameIntervalX` with the stale interval right before committing the new
/// block. Applying the new interval immediately and correcting any stale
/// `SetFrameIntervalX` during that commit window eliminates the 1-change lag.
static LIVE_OVERRIDE_US: AtomicU64 = AtomicU64::new(0);
static LIVE_OVERRIDE_UNTIL: AtomicU64 = AtomicU64::new(0);

/// Applies a live `frame_rate` cap from the layer's F10 settings menu immediately
/// and shields the clock against the title's stale `SetFrameIntervalX` calls
/// emitted during the same settings commit (#219).
pub fn apply_live_fps(fps: Option<u32>) {
    let Some(fps) = fps.filter(|&f| f > 0) else {
        LIVE_OVERRIDE_US.store(0, Ordering::Relaxed);
        LIVE_OVERRIDE_UNTIL.store(0, Ordering::Relaxed);
        return;
    };
    let us = (1_000_000u64 + u64::from(fps) / 2) / u64::from(fps);
    let until = FRAME.load(Ordering::Relaxed).saturating_add(4);
    LIVE_OVERRIDE_US.store(us, Ordering::Relaxed);
    LIVE_OVERRIDE_UNTIL.store(until, Ordering::Release);
    let interval = Duration::from_micros(us);
    tracing::info!(
        fps,
        ?interval,
        "frame interval: applied live frame_rate setting"
    );
    set_clock_interval(interval);
}

fn set_clock_interval(interval: Duration) {
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
}

fn effective_interval_us(asked_us: u32) -> Duration {
    let override_us = LIVE_OVERRIDE_US.load(Ordering::Relaxed);
    if override_us != 0
        && FRAME.load(Ordering::Relaxed) <= LIVE_OVERRIDE_UNTIL.load(Ordering::Acquire)
    {
        return Duration::from_micros(override_us);
    }
    if override_us != 0 {
        LIVE_OVERRIDE_US.store(0, Ordering::Relaxed);
    }
    match asked_us {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    }
}

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let interval = effective_interval_us(length);
    tracing::info!(
        ?interval,
        asked_us = length,
        "frame interval: asked by the title"
    );
    set_clock_interval(interval);
    S_OK
}

/// The clock's interval now (a sixtieth before the title set one).
fn clock_interval() -> Duration {
    clock().as_ref().map_or(SIXTIETH, |c| c.interval)
}

/// `SCL_PRESENT_PACING=1|on`: the layer's own swap chain presents are held to
/// one frame interval after the previous one, and a late frame counts from
/// when it came, so it is never caught up in a burst (PengVIn's present
/// cadence). Off unless set.
fn present_pacing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::envshim::var("SCL_PRESENT_PACING")
            .is_ok_and(|v| present_pacing_switch(&v));
        if on {
            tracing::info!(
                "present pacing: presents at least one frame interval apart, never sooner to catch up"
            );
        }
        on
    })
}

/// The values that turn present pacing on (`1` or `on`, case-insensitive).
fn present_pacing_switch(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on")
}

/// The cadence of the layer's presents: each is authorised at least one
/// interval after the previous one. An early present waits for its deadline
/// and is timestamped at the effective time the wait ended, so wakeup
/// overshoot is carried into the next interval instead of caught up. A late
/// one is authorised when it came, and the next counts from there (no burst
/// to catch up). The clock is passed in, so tests can move it by hand.
#[derive(Default)]
pub(crate) struct PresentCadence {
    last: Option<Instant>,
}

impl PresentCadence {
    /// Authorises a present arriving at `now`, sleeping while it is early
    /// through `sleep`, which returns the effective time after the wait;
    /// returns that timestamp. The first present is authorised at once.
    pub(crate) fn authorize(
        &mut self,
        now: Instant,
        interval: Duration,
        mut sleep: impl FnMut(Instant) -> Instant,
    ) -> Instant {
        let deadline = match self.last {
            Some(last) => last.checked_add(interval).unwrap_or(now),
            None => now,
        };
        let at = if now < deadline {
            sleep(deadline).max(deadline)
        } else {
            now
        };
        self.last = Some(at);
        at
    }
}

static PRESENT_CADENCE: Mutex<PresentCadence> = Mutex::new(PresentCadence { last: None });

/// Waits out the present cadence when `SCL_PRESENT_PACING=1|on`: the layer's
/// swap chain Present is not authorised less than the effective frame interval
/// after the last one. Called by `Host::present` just before the layer's own
/// Present; frame generation's pacer owns its presents and does not come here.
pub(crate) fn pace_present() {
    if !present_pacing() || adaptive::asked() {
        // Adaptive pacing owns the frame cadence while enabled; a present
        // cadence on top of it would be a second wait for the same frame.
        return;
    }
    // The effective interval `set_interval` / `apply_live_fps` left in the clock.
    let interval = clock_interval();
    let mut cadence = PRESENT_CADENCE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    cadence.authorize(now, interval, |deadline| {
        let wait = deadline.saturating_duration_since(Instant::now());
        sleep_then_spin(wait);
        Instant::now()
    });
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: SIXTIETH,
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    scl_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A poll: its time is up before the clock's next tick can come.
    let poll = limit < clock_interval();
    let _timed = crate::framewaits::call(if poll {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    let even = origin && !adaptive::asked() && even_pacing() && limit >= clock_interval();
    if even {
        // Even pacing (`SCL_EVEN_PACING=1`): a frame begins one interval after the last one
        // began, or at once if it is late, but never sooner. On the grid a late frame is
        // followed by one begun at once to catch up (presents 14 ms apart after 45 ms ones at a
        // 33 ms cap), which frame generation shows as a judder.
        let begun = *LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        wait = begun.map_or(Duration::ZERO, |b| {
            (b + clock_interval()).saturating_duration_since(now)
        });
    } else if limit >= wait && tick > last(kind).load(Ordering::Relaxed) + 1 {
        tick -= 1;
        wait = Duration::ZERO;
    }
    // Adaptive pacing (`SCL_ADAPTIVE_PACING=1`): the blocking flip wait is
    // held to a cadence the scene keeps, replacing the tick wait below rather
    // than adding to it. Polls and origin waits keep their own timing, and
    // frame generation owns presentation while it runs.
    let paced = adaptive_wait(kind, poll)
        && adaptive::asked()
        && adaptive::ready(true, crate::framegen::running().is_some());
    if paced {
        let held = adaptive::arrived(Instant::now(), clock_interval());
        wait = adaptive_hold(wait, held, limit);
    }
    let wait_us = wait.min(limit).as_micros() as u64;
    crate::framewaits::slept(wait_us);
    crate::host::note_hitch_us(crate::host::HITCH_FRAME_WAIT, wait_us);
    let hr = if wait > limit {
        sleep_then_spin(limit);
        TIMEOUT
    } else {
        sleep_then_spin(wait);
        last(kind).fetch_max(tick, Ordering::Relaxed);
        if even {
            // The begin kept on the even schedule when on time (the sleep's few hundred
            // microseconds over do not add up), moved to now when late.
            let now = Instant::now();
            let mut begun = LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
            let target = begun.map_or(now, |b| b + clock_interval());
            *begun = Some(
                if now.saturating_duration_since(target) < Duration::from_millis(2) {
                    target
                } else {
                    now
                },
            );
        }
        S_OK
    };
    if paced && hr == S_OK {
        adaptive::released(Instant::now());
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        scl_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::cardmem::pressure_tick(frame);
        crate::stall::start();
        // Before the title reads its controls for the frame: AMD's
        // Anti-Lag 2 may hold it back here.
        #[cfg(windows)]
        crate::antilag::frame_begins();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleep_spin_split_keeps_zero_overhead_and_caps_spin_tail_at_1500us() {
        assert_eq!(
            sleep_spin_split(Duration::ZERO),
            (Duration::ZERO, Duration::ZERO)
        );
        assert_eq!(
            sleep_spin_split(Duration::from_micros(500)),
            (Duration::ZERO, Duration::from_micros(500))
        );
        assert_eq!(
            sleep_spin_split(Duration::from_micros(1500)),
            (Duration::ZERO, Duration::from_micros(1500))
        );
        assert_eq!(
            sleep_spin_split(Duration::from_micros(1501)),
            (Duration::from_micros(1), Duration::from_micros(1500))
        );
        assert_eq!(
            sleep_spin_split(SIXTIETH),
            (
                Duration::from_micros(16_667 - 1500),
                Duration::from_micros(1500)
            )
        );

        let t0 = Instant::now();
        sleep_then_spin(Duration::ZERO);
        assert!(t0.elapsed() < Duration::from_millis(5));

        sleep_then_spin(Duration::MAX);
    }

    #[test]
    fn live_fps_override_absorbs_stale_title_set_interval_during_commit() {
        let saved_frame = FRAME.load(Ordering::Relaxed);
        FRAME.store(100, Ordering::Relaxed);

        // Live 30 -> 60 change: stale 33.333ms from the title during commit is overridden to 16.667ms.
        apply_live_fps(Some(60));
        assert_eq!(effective_interval_us(33_333), Duration::from_micros(16_667));
        // Live 60 -> 30 change: stale 16.667ms is overridden to 33.333ms.
        apply_live_fps(Some(30));
        assert_eq!(effective_interval_us(16_667), Duration::from_micros(33_333));
        // Once the commit window passes, the title's own SetFrameIntervalX takes effect normally.
        FRAME.store(105, Ordering::Relaxed);
        assert_eq!(effective_interval_us(25_000), Duration::from_micros(25_000));

        apply_live_fps(None);
        FRAME.store(saved_frame, Ordering::Relaxed);
    }

    #[test]
    fn present_pacing_accepts_one_or_on() {
        assert!(present_pacing_switch("1"));
        assert!(present_pacing_switch(" on "));
        assert!(present_pacing_switch("ON"));
        assert!(!present_pacing_switch("0"));
        assert!(!present_pacing_switch("off"));
        assert!(!present_pacing_switch(""));
    }

    #[test]
    fn adaptive_pacing_holds_only_blocking_flip_waits() {
        assert!(
            adaptive_wait(FLIP, false),
            "the blocking flip wait is paced"
        );
        assert!(!adaptive_wait(FLIP, true), "a flip poll is not paced");
        assert!(
            !adaptive_wait(ORIGIN, false),
            "the origin wait is not paced"
        );
        assert!(
            !adaptive_wait(1, false),
            "the vblank wait is not paced in addition to the flip"
        );
    }

    #[test]
    fn adaptive_hold_past_the_call_timeout_keeps_the_initial_wait() {
        let initial = Duration::from_millis(10);
        let limit = Duration::from_millis(25);
        assert_eq!(
            adaptive_hold(initial, Some(Duration::from_millis(30)), limit),
            initial,
            "a hold longer than the finite timeout keeps the initial wait"
        );
        assert_eq!(
            adaptive_hold(initial, Some(Duration::from_millis(20)), limit),
            Duration::from_millis(20),
            "a hold within the timeout is used"
        );
        assert_eq!(
            adaptive_hold(initial, Some(limit), limit),
            limit,
            "a hold equal to the timeout is used"
        );
        assert_eq!(
            adaptive_hold(initial, None, limit),
            initial,
            "without a hold the initial wait is kept"
        );
        assert_eq!(
            adaptive_hold(
                Duration::from_millis(30),
                Some(Duration::from_millis(40)),
                limit
            ),
            Duration::from_millis(30),
            "the original timeout path is preserved when the hold does not fit"
        );
    }

    #[test]
    fn presents_go_a_frame_interval_apart_and_a_late_one_counts_from_when_it_came() {
        let interval = Duration::from_micros(16_667);
        let t0 = Instant::now();
        let mut cadence = PresentCadence::default();
        let first = cadence.authorize(t0, interval, |_| panic!("the first present does not wait"));
        assert_eq!(first, t0, "the first present is authorised at once");

        // (case, arrives after the present before, authorised after it)
        let cases = [
            ("early: at its deadline", Duration::from_millis(5), interval),
            ("on its deadline", interval, interval),
            (
                "late: when it came",
                Duration::from_millis(50),
                Duration::from_millis(50),
            ),
            (
                "the next counts from the late one",
                Duration::from_millis(1),
                interval,
            ),
        ];
        let mut last = first;
        for (case, arrives, want) in cases {
            let arrived = last + arrives;
            let mut slept = None;
            let at = cadence.authorize(arrived, interval, |deadline| {
                slept = Some(deadline);
                deadline
            });
            assert_eq!(at - last, want, "{case}");
            assert_eq!(
                slept,
                (want > arrives).then_some(last + want),
                "{case}: slept only up to the deadline"
            );
            last = at;
        }
    }

    #[test]
    fn a_long_stall_is_not_caught_up_in_a_burst() {
        let interval = Duration::from_micros(16_667);
        let t0 = Instant::now();
        let mut cadence = PresentCadence::default();
        cadence.authorize(t0, interval, |_| panic!("the first present does not wait"));
        let late = t0 + Duration::from_millis(100);
        assert_eq!(
            cadence.authorize(late, interval, |_| panic!("a late present does not wait")),
            late,
            "a late present is authorised when it came"
        );
        for step in 1..=2u32 {
            let gap = interval * step;
            let arrived = late + Duration::from_millis(u64::from(step));
            let mut slept = None;
            let at = cadence.authorize(arrived, interval, |deadline| {
                slept = Some(deadline);
                deadline
            });
            assert_eq!(
                at - late,
                gap,
                "each following present keeps a full interval after the late one"
            );
            assert_eq!(slept, Some(late + gap), "slept to its deadline");
        }
    }

    #[test]
    fn present_cadence_follows_the_current_interval() {
        let t0 = Instant::now();
        let mut cadence = PresentCadence::default();
        cadence.authorize(t0, Duration::from_millis(16), |_| {
            panic!("the first present does not wait")
        });
        let at = cadence.authorize(
            t0 + Duration::from_millis(5),
            Duration::from_millis(33),
            |deadline| deadline,
        );
        assert_eq!(
            at - t0,
            Duration::from_millis(33),
            "a new frame interval applies to the next present"
        );
    }

    #[test]
    fn a_late_wakeup_counts_from_after_the_wait_and_never_shortens_the_next_gap() {
        let interval = Duration::from_millis(17);
        let overshoot = Duration::from_millis(5);
        let t0 = Instant::now();
        let mut cadence = PresentCadence::default();
        assert_eq!(
            cadence.authorize(t0, interval, |_| {
                panic!("the first present does not wait")
            }),
            t0,
            "the first present is authorised at once"
        );

        // A present 5ms after the first waits for the 17ms deadline, but the
        // wait wakes 5ms late. It is timestamped at t0 + 22ms, not t0 + 17ms.
        let mut slept = None;
        let second = cadence.authorize(t0 + Duration::from_millis(5), interval, |deadline| {
            slept = Some(deadline);
            deadline + overshoot
        });
        assert_eq!(
            slept,
            Some(t0 + interval),
            "the early present sleeps to its deadline"
        );
        assert_eq!(
            second,
            t0 + interval + overshoot,
            "the present is timestamped after the wait, not at its missed deadline"
        );

        // The next present arrives 5ms after that effective wake (t0 + 27ms).
        // Its deadline is a full 17ms after t0 + 22ms (t0 + 39ms), not t0 + 34ms.
        let third_arrived = second + Duration::from_millis(5);
        let mut slept = None;
        let third = cadence.authorize(third_arrived, interval, |deadline| {
            slept = Some(deadline);
            deadline
        });
        assert_eq!(
            slept,
            Some(second + interval),
            "the next present waits a full interval from the effective wake time"
        );
        assert_eq!(
            third - second,
            interval,
            "a 5ms wakeup overshoot leaves a 17ms gap, never 12ms"
        );
    }
}
