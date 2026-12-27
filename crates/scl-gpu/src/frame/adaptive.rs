//! Adaptive frame pacing (`SCL_ADAPTIVE_PACING=1`; off by default).
//!
//! Where the title cannot keep the frame interval it asks for, its blocking
//! flip wait is held to an interval the scene can keep. Frames are measured as
//! they reach the wait: holding starts when the unheld cadence is clearly over
//! the title's own interval, then the interval rises on late frames and falls
//! back when the chain has slack again. A frame held to its deadline is
//! timestamped at that deadline (no accumulated credit); a late frame goes at
//! once and the next interval counts from when it went.
//!
//! The pacing is applied by replacing the frame wait duration in [`super::wait`],
//! never by adding a second wait. It is inactive for polls and origin events,
//! and stands down entirely while frame generation owns presentation.
//!
//! Source: skuza-oss/vodka v0.9.0-rc.4 (`crates/larp-gpu/src/framepace.rs`,
//! tag 2c103816123d2fb1e4d79acba11674e3e5d9d4dc), adapted for SCL.
//! License: GPL-3.0-or-later (the same license as this repository).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Whether `SCL_ADAPTIVE_PACING` enables adaptive pacing (`1` only).
fn adaptive_pacing_switch(value: &str) -> bool {
    value.trim() == "1"
}

/// Reads the opt-in switch once. Disabled unless `SCL_ADAPTIVE_PACING=1`.
pub(super) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::envshim::var("SCL_ADAPTIVE_PACING")
            .is_ok_and(|value| adaptive_pacing_switch(&value));
        if on {
            tracing::debug!(
                "adaptive pacing: on (blocking frame waits follow a cadence the scene keeps)"
            );
        }
        on
    })
}

/// Set while frame generation owns presentation and the pacer is suspended.
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// Set once the first real hold has been reported for benchmark proof.
static FIRST_HOLD_LOGGED: AtomicBool = AtomicBool::new(false);

/// Gates adaptive pacing for a wait. Frame generation takes over presentation
/// and the pacer stands down; its learned state is dropped so that turning
/// frame generation off starts again unheld and measures afresh.
pub(super) fn ready(blocking: bool, frame_generation: bool) -> bool {
    if frame_generation {
        if !SUSPENDED.swap(true, Ordering::AcqRel) {
            *pacer() = Pacer::NEW;
        }
        return false;
    }
    SUSPENDED.store(false, Ordering::Release);
    blocking
}

/// How far over the unpaced frames' mean time the interval starts, in percent.
const SPREAD_PERCENT: u32 = 3;
/// How far the interval steps up when frames come late, in tenths of a percent.
const MARGIN_MILLI: u32 = 20;
/// Frames a quick release looks at.
const QUICK_FRAMES: usize = 12;

/// Frame times kept (from a frame let go to the next one's arrival), times
/// between frames let go for engagement, recent lateness, and frames between
/// looks at starting to hold.
const NATURAL: usize = 90;
const GAPS: usize = 30;
const RECENT: usize = 20;
const LOOK: u32 = 15;
/// Late frames among the last [`RECENT`] that raise the interval.
const LATES: usize = 3;
/// Late frames among the last [`RECENT`] with which the interval still falls.
const FALL_LATES: usize = 2;
/// Late frames among the last [`RECENT`] that say the chain does not keep the
/// interval at all.
const STARVED: usize = 10;
/// Last frames whose gaps say what a starved chain does keep.
const STARVED_GAPS: usize = 10;
/// How far over what a starved chain keeps the interval is put, in thousandths.
const OVER_MILLI: u32 = 10;
/// A frame late by more than this share of the interval is a spike.
const SPIKE_MILLI: u32 = 500;
const SPIKE_APART: u32 = 45;
/// Last frame times [`usual_time`] looks at, and which one is the usual time.
const WINDOW: usize = 24;
const USUAL: usize = 5;
/// Frames after their usual time with which the interval still falls fast, and
/// with which it falls at the middle rate.
const FAR: usize = 2;
const NEAR: usize = 5;
/// Fall rates in millionths: fast, less fast after a rise, middle, and slow.
const FAST: u32 = 10_000;
const FAR_PARTS: u32 = 4_000;
const NEAR_PARTS: u32 = 1_200;
const SLOW: u32 = 500;
/// The middle and slow rates grow by themselves once more every so many frames
/// since a late one, up to [`FAR_PARTS`].
const QUICKEN: u32 = 15;
/// How far over the interval the chain is found to make its frames in for the
/// interval to go there, in thousandths.
const BEHIND_MILLI: u32 = 150;
const BEHIND_LATE_MILLI: u32 = 100;
/// Most the interval rises at once from the times frames were made in.
const BEHIND_MOST_MILLI: u32 = 30;
/// Frames after a rise before the interval falls fast again.
const REST: u32 = 45;
const REST_MOST: u32 = 90;
/// A usual time this far under the one when the interval last rose is another
/// scene.
const LIGHTER_MILLI: u32 = 250;
/// Index of the ready frames among the `QUICK_FRAMES` before a quick release.
const READY_IN: usize = 10;
/// Frames in a row after their usual time whose times say what the chain keeps.
const RUN: u32 = 6;
/// Rises closer than this many frames are one rise's.
const BURST: u32 = 45;
/// Never slower than 20 frames a second.
const MOST_US: u32 = 50_000;
/// A time over this is a load or a hitch, not the scene's.
const HITCH_US: u64 = 250_000;
/// A frame this much past its time is late.
const LATE_US: u64 = 1_000;

/// Interval to start holding at from the unheld gaps and the title's interval.
/// None while the median is within 6 % of the title's own interval.
fn engage(gaps: &[u32], title_us: u32) -> Option<u32> {
    if gaps.is_empty() {
        return None;
    }
    let mut sorted = gaps.to_vec();
    sorted.sort_unstable();
    let median = f64::from(sorted[sorted.len() / 2]);
    if median <= f64::from(title_us) * 1.06 {
        return None;
    }
    let mean = sorted.iter().map(|&us| f64::from(us)).sum::<f64>() / sorted.len() as f64;
    Some(((mean.min(median * 1.2) * (1.0 + f64::from(SPREAD_PERCENT) / 100.0)) as u32).min(MOST_US))
}

/// Interval after late frames: the margin over the current interval, and no less
/// than a little over what a starved chain keeps when that is known.
fn rise(now: u32, starved: Option<u32>) -> u32 {
    let stepped = f64::from(now) * (1.0 + f64::from(MARGIN_MILLI) / 1000.0);
    let kept = starved.map_or(0.0, |us| {
        f64::from(us) * (1.0 + f64::from(OVER_MILLI) / 1000.0)
    });
    (stepped.max(kept) as u32).min(MOST_US)
}

/// What the chain keeps from the times between the arrivals of frames after
/// their usual time: their median, ignoring hitches.
fn chain_keeps(came: &[u32]) -> Option<u32> {
    let mut sorted = came.to_vec();
    sorted.sort_unstable();
    sorted.get(sorted.len().checked_sub(1)? / 2).copied()
}

/// Lowers `now` by `parts` in a million at a frame that was not late.
fn fall(now: u32, parts: u32) -> u32 {
    (f64::from(now) * (1.0 - f64::from(parts) / 1e6)) as u32
}

/// Fall rate after `quiet` frames with none late.
fn even_quickened(parts: u32, quiet: u32) -> u32 {
    parts.saturating_mul(1 + quiet / QUICKEN).min(FAR_PARTS)
}

/// Usual time of the last [`WINDOW`] frame times `natural` (oldest first):
/// their 6th shortest, the submit thread's own work on a ready frame.
fn usual_time(natural: &[u32]) -> Option<u32> {
    let mut sorted = natural.get(natural.len().checked_sub(WINDOW)?..)?.to_vec();
    sorted.sort_unstable();
    Some(sorted[USUAL])
}

/// Smooths the usual time: down to a new window at once, up slowly.
fn usual_next(was: u32, usual: u32) -> u32 {
    if was == 0 {
        usual
    } else {
        usual.min(was + (was * 3 / 1000).max(1))
    }
}

/// Of the last [`WINDOW`] frame times: how many came clearly after `usual`,
/// and whether the last one did. Clearly after is a quarter over it, 3 ms min.
fn after_usual(natural: &[u32], usual: u32) -> (usize, bool) {
    let after = usual + (usual / 4).max(3_000);
    let window = &natural[natural.len().saturating_sub(WINDOW)..];
    (
        window.iter().filter(|&&us| us > after).count(),
        window.last().is_some_and(|&us| us > after),
    )
}

/// Whether held frames are let go at once: the last [`QUICK_FRAMES`] frame
/// times are all under half the usual time of those before them.
fn let_go(natural: &[u32]) -> bool {
    if natural.len() < QUICK_FRAMES * 3 {
        return false;
    }
    let (before, last) = natural.split_at(natural.len() - QUICK_FRAMES);
    let mut sorted = before.to_vec();
    sorted.sort_unstable();
    let slowest = last.iter().copied().max().unwrap_or(0);
    f64::from(slowest) < f64::from(sorted[sorted.len() / READY_IN]) * 0.5
}

/// Whether the adaptive interval holds frames while the title's own is
/// `title_us`: only when it is clearly longer.
fn holds(interval_us: u32, title_us: u32) -> bool {
    f64::from(interval_us) > f64::from(title_us) * 1.02
}

/// Hold and lateness for a frame arriving `since_us` after the previous one
/// was let go. No credit: a late frame is not held, and the next counts from it.
fn due(since_us: u64, interval_us: u32) -> (u64, u64) {
    let interval = u64::from(interval_us);
    (
        interval.saturating_sub(since_us),
        since_us.saturating_sub(interval),
    )
}

struct Pacer {
    /// Interval now, microseconds (0: not holding).
    interval_us: u32,
    /// When the last frame was let go: its schedule time when held, else when
    /// it went.
    anchor: Option<Instant>,
    /// Schedule time of the frame now held.
    target: Option<Instant>,
    /// When the last frame really went, and recent gaps between releases.
    went: Option<Instant>,
    gaps: VecDeque<u32>,
    /// Last frame times, from a release to the next arrival at the wait.
    natural: VecDeque<u32>,
    /// When the last frame came to the wait, and recent arrival gaps.
    came: Option<Instant>,
    between: VecDeque<u32>,
    /// Frames in a row that came after their usual time.
    run: u32,
    /// Whether each of the last held frames was late.
    recent: VecDeque<bool>,
    /// Frames since holding was last looked at starting.
    since_look: u32,
    /// Late frames since the interval last rose, and frames since it rose.
    lates: u32,
    since_rise: u32,
    /// Frames since the last late frame, and since the last spike.
    quiet: u32,
    since_spike: u32,
    /// Scene's least interval as far as known (0: unknown), and frames after a
    /// rise before the interval falls fast again.
    known_us: u32,
    /// Usual time frames are told by (0: too few), and its value at last rise.
    usual_us: u32,
    edge_usual_us: u32,
    wait: u32,
}

impl Pacer {
    const NEW: Pacer = Pacer {
        interval_us: 0,
        anchor: None,
        target: None,
        went: None,
        gaps: VecDeque::new(),
        natural: VecDeque::new(),
        came: None,
        between: VecDeque::new(),
        run: 0,
        recent: VecDeque::new(),
        since_look: 0,
        lates: 0,
        since_rise: u32::MAX,
        quiet: 0,
        since_spike: u32::MAX,
        known_us: 0,
        usual_us: 0,
        edge_usual_us: 0,
        wait: REST,
    };

    /// Stops holding: frames are measured again unheld.
    fn stop(&mut self) {
        self.interval_us = 0;
        self.gaps.clear();
        self.recent.clear();
        self.run = 0;
        self.since_look = 0;
    }

    /// Not holding, a frame came: start holding when the frames between looks
    /// ask for it.
    fn unheld(&mut self, title_us: u32) {
        self.since_look += 1;
        if self.since_look < LOOK || self.gaps.len() < GAPS {
            return;
        }
        self.since_look = 0;
        if let Some(interval) = engage(self.gaps.make_contiguous(), title_us)
            && holds(interval, title_us)
        {
            self.interval_us = interval;
            self.natural.clear();
            self.recent.clear();
            self.lates = 0;
            self.quiet = 0;
            self.since_rise = u32::MAX;
            self.known_us = 0;
            self.usual_us = 0;
            self.edge_usual_us = 0;
            self.wait = REST;
            tracing::debug!(interval_us = interval, "adaptive pacing: holding frames");
        }
    }

    /// Holding, a frame came `late_us` after its time (0: before it): adapt the
    /// interval. False when holding stopped.
    fn held(&mut self, late_us: u64, title_us: u32) -> bool {
        if let_go(self.natural.make_contiguous()) {
            let keep = self.natural.len() - QUICK_FRAMES;
            self.natural.drain(..keep);
            tracing::debug!(
                was_us = self.interval_us,
                "adaptive pacing: frames are much quicker, letting go"
            );
            self.stop();
            return false;
        }
        self.since_spike = self.since_spike.saturating_add(1);
        let spike = late_us * 1_000 > u64::from(self.interval_us) * u64::from(SPIKE_MILLI);
        let alone = spike && self.since_spike > SPIKE_APART;
        if spike {
            self.since_spike = 0;
        }
        let late = late_us > LATE_US && !alone;
        self.quiet = if late {
            0
        } else {
            self.quiet.saturating_add(1)
        };
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(late);
        self.since_rise = self.since_rise.saturating_add(1);
        let lates = self.recent.iter().filter(|&&l| l).count();
        let natural = self.natural.make_contiguous();
        let usual = usual_time(natural).map(|usual| usual_next(self.usual_us, usual));
        self.usual_us = usual.unwrap_or(0);
        let (afters, after) = usual.map_or((0, false), |usual| after_usual(natural, usual));
        self.run = if after { self.run + 1 } else { 0 };
        let keeps = (self.run >= RUN && self.between.len() == RUN as usize)
            .then(|| chain_keeps(&self.between.make_contiguous()[1..]))
            .flatten();
        let behind = if lates > 0 {
            BEHIND_LATE_MILLI
        } else {
            BEHIND_MILLI
        };
        if let Some(keeps) = keeps.filter(|&us| {
            f64::from(us) > f64::from(self.interval_us) * (1.0 + f64::from(behind) / 1000.0)
        }) {
            let most = (f64::from(self.interval_us) * (1.0 + f64::from(BEHIND_MOST_MILLI) / 1000.0))
                as u32;
            self.rose(rise(keeps, None).min(most));
            return true;
        }
        if late {
            self.lates += 1;
            if lates < LATES || self.lates < LATES as u32 {
                return true;
            }
            let starved = (lates >= STARVED && self.gaps.len() >= STARVED_GAPS).then(|| {
                let mut last: Vec<u32> =
                    self.gaps.iter().rev().take(STARVED_GAPS).copied().collect();
                last.sort_unstable();
                last[3]
            });
            self.rose(rise(self.interval_us, starved));
            return true;
        }
        if lates > FALL_LATES {
            return true;
        }
        if lates == 0 {
            self.lates = 0;
        }
        let Some(usual) = usual else { return true };
        if f64::from(usual)
            < f64::from(self.edge_usual_us) * (1.0 - f64::from(LIGHTER_MILLI) / 1000.0)
        {
            self.known_us = 0;
            self.edge_usual_us = 0;
            self.wait = REST;
            self.since_rise = u32::MAX;
        }
        let parts = if afters <= FAR && self.since_rise >= self.wait {
            FAST
        } else if afters <= FAR {
            FAR_PARTS
        } else if afters <= NEAR {
            even_quickened(NEAR_PARTS, self.quiet)
        } else {
            even_quickened(SLOW, self.quiet)
        };
        self.interval_us = fall(self.interval_us, parts);
        if !holds(self.interval_us, title_us) {
            self.stop();
            return false;
        }
        true
    }

    /// Raises the interval to `to` and records the scene's least interval.
    fn rose(&mut self, to: u32) {
        let to = to.max(self.interval_us);
        let least = (f64::from(to) / (1.0 + f64::from(MARGIN_MILLI) / 1000.0)) as u32;
        if self.since_rise > BURST {
            let near = self.known_us != 0
                && (0.8..1.05).contains(&(f64::from(least) / f64::from(self.known_us)));
            self.wait = if near {
                (self.wait * 2).min(REST_MOST)
            } else {
                REST
            };
        }
        tracing::debug!(
            interval_us = to,
            was_us = self.interval_us,
            least_us = least,
            "adaptive pacing: chain fell behind, raising interval"
        );
        self.interval_us = to;
        self.edge_usual_us = self.usual_us;
        self.known_us = least;
        self.lates = 0;
        self.run = 0;
        self.since_rise = 0;
    }

    /// A frame arrives at its blocking wait at `now`, with the title's own
    /// interval `title_us`: how long to hold it, or None when not holding.
    fn arrived(&mut self, now: Instant, title_us: u32) -> Option<Duration> {
        self.target = None;
        let anchor = self.anchor?;
        let since = now.saturating_duration_since(anchor).as_micros() as u64;
        let hitch = since > HITCH_US;
        let between = self
            .came
            .replace(now)
            .map(|came| now.saturating_duration_since(came).as_micros() as u64);
        if !hitch {
            if self.natural.len() == NATURAL {
                self.natural.pop_front();
            }
            self.natural.push_back(since as u32);
            if self.between.len() == RUN as usize {
                self.between.pop_front();
            }
            self.between
                .push_back(between.unwrap_or(since).min(HITCH_US) as u32);
        }
        if !holds(self.interval_us, title_us) {
            self.unheld(title_us);
            return None;
        } else if !hitch && !self.held(due(since, self.interval_us).1, title_us) {
            return None;
        }
        let interval = self.interval_us;
        if !holds(interval, title_us) {
            return None;
        }
        let (hold, _) = due(since, interval);
        if hold > 0 {
            self.target = Some(anchor + Duration::from_micros(u64::from(interval)));
        }
        Some(Duration::from_micros(hold))
    }

    /// Told when the frame went at `now`: the next interval counts from its
    /// schedule time when it was held on time, else from now.
    fn released(&mut self, now: Instant) {
        if let Some(went) = self.went.replace(now) {
            let gap = now.saturating_duration_since(went).as_micros() as u64;
            if gap <= HITCH_US {
                if self.gaps.len() == GAPS {
                    self.gaps.pop_front();
                }
                self.gaps.push_back(gap as u32);
            }
        }
        self.anchor = Some(match self.target.take() {
            Some(target) if now >= target && now - target < Duration::from_millis(2) => target,
            _ => now,
        });
    }
}

static PACER: Mutex<Pacer> = Mutex::new(Pacer::NEW);

fn pacer() -> std::sync::MutexGuard<'static, Pacer> {
    PACER.lock().unwrap_or_else(|e| e.into_inner())
}

/// A frame arrives at its blocking flip wait at `now`, with the title's
/// interval `title`: how long to hold it, or None when the title's own wait
/// should pace it.
pub(super) fn arrived(now: Instant, title: Duration) -> Option<Duration> {
    let title_us = title.as_micros().min(u128::from(u32::MAX)) as u32;
    let mut pacer = pacer();
    let held = pacer.arrived(now, title_us);
    if let Some(hold) = held
        && !hold.is_zero()
        && !FIRST_HOLD_LOGGED.swap(true, Ordering::Relaxed)
    {
        tracing::info!(
            interval_us = pacer.interval_us,
            hold_us = hold.as_micros() as u64,
            "adaptive pacing: first frame held"
        );
    }
    held
}

/// Told when the frame arrived at [`arrived`] went at `now`.
pub(super) fn released(now: Instant) {
    pacer().released(now);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_is_disabled_by_default_and_only_one_enables_it() {
        assert!(adaptive_pacing_switch("1"));
        assert!(adaptive_pacing_switch(" 1 "));
        for value in ["", "0", "off", "on", "true", "2"] {
            assert!(!adaptive_pacing_switch(value), "{value}");
        }
    }

    #[test]
    fn ready_blocks_non_blocking_waits_and_yields_to_frame_generation() {
        assert!(!ready(false, false), "polls and origin waits are not paced");
        assert!(ready(true, false), "a blocking flip wait is paced");
        assert!(!ready(true, true), "frame generation owns pacing");
        assert!(ready(true, false), "pacing resumes after frame generation");
    }

    #[test]
    fn holding_starts_only_where_the_titles_own_wait_does_not_pace() {
        let swing: Vec<u32> = (0..30).map(|i| [45_000, 17_000, 31_000][i % 3]).collect();
        assert_eq!(engage(&swing, 16_667), Some(31_930));
        assert_eq!(engage(&[16_700; 30], 16_667), None);
        assert_eq!(engage(&[33_400; 30], 33_333), None);
        let mut load = vec![16_700; 24];
        load.extend([200_000; 6]);
        assert_eq!(engage(&load, 16_667), None);
        let mut uneven = vec![30_000; 24];
        uneven.extend([200_000; 6]);
        assert_eq!(engage(&uneven, 16_667), Some(37_080));
        assert_eq!(engage(&[90_000; 30], 16_667), Some(50_000));
        assert_eq!(engage(&[], 16_667), None);
    }

    #[test]
    fn the_interval_rises_a_step_or_to_what_the_chain_keeps_and_falls_every_frame() {
        assert_eq!(rise(32_000, None), 32_640);
        assert_eq!(rise(32_000, Some(40_000)), 40_400);
        assert_eq!(rise(32_000, Some(29_000)), 32_640);
        assert_eq!(rise(49_500, Some(60_000)), 50_000);
        assert_eq!(fall(32_000, FAST), 31_680);
        assert_eq!(fall(32_000, NEAR_PARTS), 31_961);
        assert_eq!(fall(32_000, SLOW), 31_984);
        assert_eq!(
            [0, 14, 15, 45].map(|quiet| even_quickened(SLOW, quiet)),
            [500, 500, 1_000, 2_000]
        );
        assert_eq!(
            [0, 15, 1_000].map(|quiet| even_quickened(NEAR_PARTS, quiet)),
            [1_200, 2_400, 4_000]
        );
        assert!((0..59).fold(45_000, |us, _| fall(us, FAST)) < 25_000);
    }

    #[test]
    fn frames_after_their_usual_time_are_told_from_the_rest() {
        assert_eq!(usual_time(&[16_000; 23]), None);
        let mut natural: Vec<u32> = (0..24)
            .map(|i| 16_000 + [0, 900, 0, 1_800][i % 4])
            .collect();
        assert_eq!(usual_time(&natural), Some(16_000));
        assert_eq!(after_usual(&natural, 16_000), (0, false));
        natural.push(27_000);
        assert_eq!(after_usual(&natural, 16_000), (1, true));
        natural.extend([20_100, 16_500]);
        assert_eq!(
            (usual_time(&natural), after_usual(&natural, 16_000)),
            (Some(16_000), (2, false))
        );
        assert_eq!(after_usual(&[6_000, 8_900], 6_000), (0, false));
        assert_eq!(after_usual(&[6_000, 9_100], 6_000), (1, true));
        assert_eq!(usual_time(&[26_000; 24]), Some(26_000));
        assert_eq!(usual_next(0, 26_000), 26_000);
        assert_eq!(usual_next(16_000, 26_000), 16_048);
        assert_eq!(usual_next(16_000, 12_000), 12_000);
        assert_eq!(after_usual(&[26_000; 24], 16_048), (24, true));
        assert!((21_400..21_700).contains(&(0..100).fold(16_000, |us, _| usual_next(us, 26_000))));
    }

    #[test]
    fn no_credit_is_given_and_the_titles_own_wait_is_left_alone() {
        assert_eq!(due(30_000, 33_000), (3_000, 0));
        assert_eq!(due(33_000, 33_000), (0, 0));
        assert_eq!(due(45_000, 33_000), (0, 12_000));
        assert_eq!(due(21_000, 33_000).0, 12_000);
        assert!(!holds(0, 16_667));
        assert!(!holds(16_900, 16_667));
        assert!(!holds(31_000, 33_333));
        assert!(holds(33_800, 16_667));
    }

    #[test]
    fn held_frames_are_let_go_when_they_come_much_quicker() {
        let mut natural = vec![16_000; 60];
        assert!(!let_go(&natural));
        natural.extend([2_000; 11]);
        assert!(!let_go(&natural));
        natural.push(2_500);
        assert!(let_go(&natural));
        natural.push(15_000);
        assert!(!let_go(&natural));
        assert!(!let_go(&[2_000; 20]));
        let swing: Vec<u32> = (0..90)
            .map(|i| [25_000, 13_000, 45_000, 26_000, 24_000][i % 5])
            .collect();
        assert!(!let_go(&swing));
        let mut near = vec![36_000; 66];
        near.extend([16_000; 12]);
        near.extend([13_000; 12]);
        assert!(!let_go(&near));
        near.extend([2_500; 12]);
        assert!(let_go(&near[12..]));
    }

    /// The title's chain of threads: the threads before the submit thread hand
    /// a frame on when the submit thread takes the previous one, make it in
    /// `make`, and the submit thread does `own` work before arriving at the
    /// wait. The title's interval is 16.667 ms.
    struct Chain {
        start: Instant,
        unheld: bool,
        handed: f64,
        took: f64,
        went: f64,
        seed: u64,
        gaps: Vec<f64>,
        intervals: Vec<u32>,
        lates: Vec<bool>,
    }

    impl Chain {
        fn new() -> Chain {
            Chain {
                start: Instant::now(),
                unheld: false,
                handed: 0.0,
                took: 0.0,
                went: 0.0,
                seed: 0x2545_F491_4F6C_DD1D,
                gaps: Vec::new(),
                intervals: Vec::new(),
                lates: Vec::new(),
            }
        }

        fn noise(&mut self) -> f64 {
            self.seed = self
                .seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.seed >> 33) as f64 / (1u64 << 31) as f64) * 2.0 - 1.0
        }

        fn frame(&mut self, e: &mut Pacer, make: f64, own: f64) {
            let at = |us: f64| self.start + Duration::from_micros(us.round() as u64);
            self.handed = self.took + make;
            self.took = self.went.max(self.handed);
            let came = self.took + own;
            let held = if self.unheld {
                None
            } else {
                e.arrived(at(came), 16_667)
            };
            let interval = if held.is_some() { e.interval_us } else { 0 };
            let goes = match held {
                Some(held) => came + held.as_micros() as f64,
                None => came.max(self.went + 16_667.0),
            };
            e.released(at(goes));
            self.lates
                .push(interval != 0 && came > self.went + f64::from(interval) + LATE_US as f64);
            self.gaps.push(goes - self.went);
            self.intervals.push(interval);
            self.went = goes;
        }

        fn scene(
            &mut self,
            e: &mut Pacer,
            frames: usize,
            keeps: f64,
            swing: f64,
            own: f64,
            (hitch_every, hitch): (usize, f64),
        ) {
            for i in 0..frames {
                let make = keeps * (1.0 + swing * self.noise())
                    + if hitch_every != 0 && i % hitch_every == hitch_every - 1 {
                        hitch
                    } else {
                        0.0
                    };
                let own = own * (1.0 + 0.1 * self.noise());
                self.frame(e, make, own);
            }
        }

        fn last(&self, frames: usize) -> (f64, f64) {
            let gaps = &self.gaps[self.gaps.len() - frames..];
            let mut steps: Vec<f64> = gaps.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
            steps.sort_by(f64::total_cmp);
            (
                gaps.iter().sum::<f64>() / frames as f64,
                steps[steps.len() * 95 / 100],
            )
        }
    }

    const SCENES: [(f64, f64, f64); 4] = [
        (31_000.0, 0.05, 16_800.0),
        (31_000.0, 0.2, 16_800.0),
        (22_000.0, 0.1, 16_000.0),
        (27_000.0, 0.15, 6_000.0),
    ];

    #[test]
    fn the_pacer_finds_the_interval_a_scene_keeps_and_follows_it() {
        let mut c = Chain::new();
        let mut e = Pacer::NEW;
        c.scene(&mut e, 45, 31_000.0, 0.05, 16_800.0, (0, 0.0));
        assert_eq!(c.intervals[28], 0);
        assert!(
            (31_000..=33_000).contains(&e.interval_us),
            "{}",
            e.interval_us
        );
        c.scene(&mut e, 1_500, 31_000.0, 0.05, 16_800.0, (0, 0.0));
        assert!(
            c.intervals[600..]
                .iter()
                .all(|&us| (26_000..=31_000 * 110 / 100).contains(&us)),
            "{:?}",
            c.intervals[600..].iter().max()
        );
        assert!(
            (30_500.0..31_000.0 * 1.03).contains(&c.last(900).0),
            "{}",
            c.last(900).0
        );
        c.scene(&mut e, 30, 40_000.0, 0.05, 18_000.0, (0, 0.0));
        assert!(
            (39_000..=44_000).contains(&e.interval_us),
            "{}",
            e.interval_us
        );
        c.scene(&mut e, 100, 25_000.0, 0.05, 13_000.0, (0, 0.0));
        assert!(e.interval_us < 27_000, "{}", e.interval_us);
        assert!(c.intervals[1_575..].iter().all(|&us| us != 0));
        let world = c.intervals.len();
        c.scene(&mut e, 120, 2_000.0, 0.0, 2_000.0, (0, 0.0));
        let menu = &c.intervals[world..];
        assert!(
            menu[QUICK_FRAMES + 1..].iter().all(|&us| us == 0),
            "{:?}",
            &menu[..20]
        );
    }

    #[test]
    fn a_scene_that_gets_lighter_is_followed_within_seconds() {
        for (own, by) in [(11_500.0, 90), (16_000.0, 240)] {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 300, 24_000.0, 0.15, 14_000.0, (0, 0.0));
            c.scene(&mut e, 900, 38_000.0, 0.15, 16_000.0, (45, 70_000.0));
            assert!(c.last(450).0 < 39_556.0 * 1.04, "{}", c.last(450).0);
            c.scene(&mut e, by + 240, 22_000.0, 0.15, own, (0, 0.0));
            let after = c.last(240).0;
            assert!(after < 22_000.0 * 1.05, "own {own}: {after}");
            assert!(
                *c.intervals[c.intervals.len() - 240..].iter().max().unwrap() < 26_000,
                "own {own}"
            );
        }
    }

    #[test]
    fn a_steady_scene_is_held_evenly_at_the_rate_it_keeps() {
        for (keeps, swing, own) in SCENES {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 2_400, keeps, swing, own, (0, 0.0));
            let (mean, step) = c.last(1_200);
            let lates = c.lates[1_200..].iter().filter(|&&late| late).count();
            assert!(mean < keeps * 1.05, "{keeps} {swing} {own}: mean {mean}");
            let (even, few) = if swing <= 0.05 {
                (3_000.0, 17)
            } else {
                (4_000.0, 15)
            };
            assert!(step < even, "{keeps} {swing} {own}: step {step}");
            assert!(
                lates <= 1_200 * few / 100,
                "{keeps} {swing} {own}: {lates} late"
            );
        }
        let mut c = Chain::new();
        for _ in 0..600 {
            let (make, own) = (
                31_000.0 * (1.0 + 0.2 * c.noise()),
                16_800.0 * (1.0 + 0.1 * c.noise()),
            );
            c.handed = c.took + make;
            c.took = c.went.max(c.handed);
            let goes = (c.took + own).max(c.went + 16_667.0);
            c.gaps.push(goes - c.went);
            c.went = goes;
        }
        assert!(c.last(500).1 > 8_000.0, "{}", c.last(500).1);
    }

    #[test]
    fn one_hitch_does_not_raise_the_interval_for_long() {
        for (keeps, swing, own) in SCENES {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 2_400, keeps, swing, own, (0, 0.0));
            for hitch in [[90_000.0, 0.0, 0.0], [30_000.0; 3]] {
                let before = c.intervals[c.intervals.len() - 300..].iter().sum::<u32>() / 300;
                let rate = c.last(300).0;
                let from = c.intervals.len();
                for hitch in hitch {
                    c.frame(&mut e, keeps + hitch, own);
                }
                c.scene(&mut e, 450, keeps, swing, own, (0, 0.0));
                let most = *c.intervals[from..from + 300].iter().max().unwrap();
                let after = c.last(300).0;
                assert!(
                    f64::from(most) < f64::from(before) * 1.2,
                    "{keeps} {swing} {own}: {before} to {most}"
                );
                assert!(
                    after < rate * 1.03,
                    "{keeps} {swing} {own}: {rate}, {after} after"
                );
            }
        }
    }

    fn busy(c: &mut Chain, e: &mut Pacer, frames: usize, level: f64) -> f64 {
        let (mut drift, mut now, mut made) = (0.0, 0.0, 0.0);
        for i in 0..frames {
            drift = drift * 0.995 + 0.012 * c.noise();
            if i % 200 == 0 {
                now = level * c.noise();
            }
            let slow = if c.noise() > 1.0 - 2.0 / 12.0 {
                13_000.0 * (1.0 + c.noise())
            } else {
                0.0
            };
            let hitch = if level != 0.0 && i % 500 == 499 {
                120_000.0
            } else {
                0.0
            };
            let make = 27_000.0 * (1.0 + now) * (1.0 + drift + 0.18 * (c.noise() + c.noise()))
                + slow
                + hitch;
            let own = 17_000.0 * (1.0 + 0.15 * c.noise()) * (1.0 + now);
            made += make;
            c.frame(e, make, own);
        }
        made / frames as f64
    }

    #[test]
    fn a_busy_scene_is_held_near_the_rate_it_keeps_and_far_more_evenly() {
        for level in [0.0, 0.2] {
            let [unheld, held] = [true, false].map(|unheld| {
                let mut c = Chain {
                    unheld,
                    ..Chain::new()
                };
                let mut e = Pacer::NEW;
                let keeps = busy(&mut c, &mut e, 24_000, level);
                let (mean, step) = c.last(23_000);
                let lates = c.lates[1_000..].iter().filter(|&&late| late).count() as f64 / 230.0;
                let wander = c.intervals[1_000..]
                    .chunks(150)
                    .map(|w| f64::from(w.iter().max().unwrap() - w.iter().min().unwrap()))
                    .sum::<f64>()
                    / 154.0;
                println!(
                    "level {level}, unheld {unheld}: made in {keeps:.0}, a frame {mean:.0}, step p95 {step:.0}, {lates:.1} % late, wander {wander:.0}"
                );
                (mean, step, lates, wander)
            });
            assert!(held.0 < unheld.0 * 1.06, "{} of {}", held.0, unheld.0);
            assert!(held.1 < unheld.1 * 0.55, "{} of {}", held.1, unheld.1);
            assert!(held.2 < 14.0, "{}", held.2);
            assert!(
                held.3 < if level == 0.0 { 3_500.0 } else { 5_500.0 },
                "{}",
                held.3
            );
        }
    }

    #[test]
    fn the_interval_comes_down_within_seconds_of_a_heavy_scene() {
        for (to, own) in [
            (22_000.0, 11_500.0),
            (22_000.0, 16_000.0),
            (25_000.0, 14_000.0),
        ] {
            let mut c = Chain::new();
            let mut e = Pacer::NEW;
            c.scene(&mut e, 900, 38_000.0, 0.2, 17_000.0, (0, 0.0));
            c.scene(&mut e, 600, to, 0.2, own, (0, 0.0));
            let down = c.intervals[900..]
                .iter()
                .position(|&us| f64::from(us) < to * 1.08)
                .unwrap();
            assert!(down < 75, "{to} {own}: {down}");
            assert!(c.last(300).0 < to * 1.08, "{to} {own}: {}", c.last(300).0);
            assert!(c.intervals[900..].iter().all(|&us| us != 0), "{to} {own}");
        }
    }

    #[test]
    fn one_spike_does_not_hold_the_interval_up() {
        let mut e = Pacer {
            interval_us: 24_000,
            since_spike: 200,
            natural: vec![13_000; 60].into(),
            ..Pacer::NEW
        };
        assert!(e.held(139_000, 16_667));
        assert!(e.interval_us < 24_000 && e.quiet == 1 && e.recent.iter().all(|&late| !late));
        assert!(e.held(40_000, 16_667));
        assert_eq!(
            (e.quiet, e.recent.iter().filter(|&&late| late).count()),
            (0, 1)
        );
        let mut c = Chain::new();
        let mut e = Pacer::NEW;
        c.scene(&mut e, 900, 24_000.0, 0.2, 13_000.0, (0, 0.0));
        let (mut before, mut after) = (0.0, 0.0);
        let mean = |us: &[u32]| us.iter().map(|&us| f64::from(us)).sum::<f64>() / us.len() as f64;
        for _ in 0..30 {
            before += mean(&c.intervals[c.intervals.len() - 40..]);
            for make in [163_000.0, 34_000.0, 34_000.0] {
                c.frame(&mut e, make, 13_000.0);
            }
            c.scene(&mut e, 80, 24_000.0, 0.2, 13_000.0, (0, 0.0));
            after += mean(&c.intervals[c.intervals.len() - 10..]);
            c.scene(&mut e, 200, 24_000.0, 0.2, 13_000.0, (0, 0.0));
        }
        assert!(after < before * 1.03, "{before} {after}");
    }
}
