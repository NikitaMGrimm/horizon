//! The timer check's balance: how far a client's ticks are behind (positive) or ahead (negative) of the
//! server's clock, in milliseconds.
//!
//! The server adds the wall-clock time of each of its ticks, and every ServerboundClientTickEndPacket
//! takes away the length of one tick at the server's tick rate (vanilla's client ticks at that rate,
//! `TickRateManager.millisecondsPerTick`). The balance is capped at `max_lag_ms` *after* the tick's
//! packets are counted: a slow server tick that handles a second of packets at once also added that
//! second, and a quiet connection banks at most `max_lag_ms` for the burst that ends a lag spike.

use std::collections::VecDeque;

use crate::TimerConfig;

/// Wall-clock window between counted timer flags, in milliseconds (10 seconds).
const FLAG_WINDOW_MS: f64 = 10_000.0;

/// How far, in milliseconds, a client's ticks may run ahead of the best it reached in the last
/// [`DRIFT_WINDOW_S`] seconds before the excess counts ([`Drift`]).
pub const DRIFT_BANK_MS: f64 = 600.0;
/// Seconds of the client's best that [`Drift`] remembers: a dip (ticks held back by a stall or a
/// burst of loss, a frame hitch) shorter than this comes back without counting, and a deficit that
/// lasts longer (ticks a client never sent) stops being credit.
pub const DRIFT_WINDOW_S: usize = 30;
/// Milliseconds of counted excess that weigh 1 on the timer's level.
pub const DRIFT_UNIT_MS: f64 = 80.0;
/// The most one second of counted excess weighs.
pub const DRIFT_MOST_WEIGHT: f32 = 3.0;

#[derive(Clone, Debug)]
pub struct Balance {
    pub ms: f64,
    window_ms: f64,
}

impl Default for Balance {
    fn default() -> Self {
        Self {
            ms: 0.0,
            window_ms: FLAG_WINDOW_MS,
        }
    }
}

impl Balance {
    /// The start of a server tick that came `elapsed_ms` after the previous one.
    pub fn elapse(&mut self, elapsed_ms: f64, config: &TimerConfig) {
        self.ms = self.ms.min(config.max_lag_ms) + elapsed_ms;
        self.window_ms = (self.window_ms + elapsed_ms).min(FLAG_WINDOW_MS);
    }

    /// Consumes the 10-second flag window if ready, returning whether this flag should count.
    pub fn take_flag_window(&mut self) -> bool {
        if self.window_ms >= FLAG_WINDOW_MS {
            self.window_ms = 0.0;
            true
        } else {
            false
        }
    }

    /// One client tick ended, at a tick rate of `tick_rate` a second. Some(how far ahead, in ms) when the
    /// client is further ahead than the tolerance; the balance starts again from zero then, so a
    /// sustained speed-up is flagged again each time it gets that far ahead.
    pub fn tick_end(&mut self, tick_rate: f32, config: &TimerConfig) -> Option<f64> {
        self.ms -= 1000.0 / f64::from(tick_rate.max(1.0));
        if self.ms < -config.tolerance_ms {
            let ahead = -self.ms;
            self.ms = 0.0;
            return Some(ahead);
        }
        None
    }

    /// The tick rate changed or the player arrived: start again.
    pub fn reset(&mut self) {
        self.ms = 0.0;
        self.window_ms = FLAG_WINDOW_MS;
    }
}

/// The timer's acting rule: how far a client's ticks have run ahead of the server's clock over
/// time, so a client a few percent fast is counted for every second it stays fast, and one that
/// catches up after a stall is not counted at all.
///
/// `ahead` is the time the client's ticks were worth (a tick at the server's tick rate each) less
/// the time the server's clock took since the player arrived, sampled at the start of each server
/// tick, after that clock was credited: a client on time stays level (each stall or burst of loss
/// dips it and the backlog brings it back); a client that drops ticks (a frame hitch: vanilla runs
/// at most 10 a frame) sinks for good; a sped-up client climbs at its excess. The bound is the best
/// it reached in the last [`DRIFT_WINDOW_S`] seconds plus [`DRIFT_BANK_MS`], and never rises on its
/// own: whatever goes over it is counted, and the bound moves up to it. A dip shorter than the
/// window comes back under the bound; a client that pauses longer to save up for a burst finds the
/// bound pulled down into its pause.
#[derive(Clone, Debug)]
pub struct Drift {
    ahead: f64,
    bound: Option<f64>,
    /// The best `ahead` of each whole second of the server's clock in the window, newest last, and
    /// of the second under way.
    seconds: VecDeque<f64>,
    best: f64,
    /// Milliseconds of the second under way.
    second_ms: f64,
    /// Excess counted and not yet flagged, in milliseconds.
    pending: f64,
    /// Milliseconds of the server's clock since the last flag.
    since_flag_ms: f64,
}

impl Default for Drift {
    fn default() -> Self {
        Self {
            ahead: 0.0,
            bound: None,
            seconds: VecDeque::new(),
            best: f64::NEG_INFINITY,
            second_ms: 0.0,
            pending: 0.0,
            since_flag_ms: 1000.0,
        }
    }
}

impl Drift {
    /// One client tick ended, at the server's tick rate of `tick_rate` a second.
    pub fn tick_end(&mut self, tick_rate: f32) {
        let ms = 1000.0 / f64::from(tick_rate).max(1.0);
        if ms.is_finite() {
            self.ahead += ms;
        }
    }

    /// The start of a server tick that came `elapsed_ms` after the previous one. Some(excess, in
    /// milliseconds) at most once a second of the clock, when some was counted since the last.
    pub fn elapse(&mut self, elapsed_ms: f64) -> Option<f64> {
        let ms = if elapsed_ms.is_finite() && elapsed_ms > 0.0 {
            elapsed_ms
        } else {
            0.0
        };
        self.ahead -= ms;
        self.best = self.best.max(self.ahead);
        self.second_ms += ms;
        if self.second_ms >= 1000.0 {
            let whole = (self.second_ms / 1000.0).floor();
            self.second_ms -= whole * 1000.0;
            // A server tick that took seconds fills each of them with where it ended.
            for _ in 0..(whole as usize).min(DRIFT_WINDOW_S) {
                self.seconds.push_back(self.best);
                if self.seconds.len() > DRIFT_WINDOW_S {
                    self.seconds.pop_front();
                }
                self.best = self.ahead;
            }
        }
        let recent = self.seconds.iter().fold(self.best, |a, &b| a.max(b));
        let bound = self.bound.map_or(self.ahead + DRIFT_BANK_MS, |b| {
            b.min(recent + DRIFT_BANK_MS)
        });
        if self.ahead > bound {
            self.pending += self.ahead - bound;
            self.bound = Some(self.ahead);
        } else {
            self.bound = Some(bound);
        }
        self.since_flag_ms = (self.since_flag_ms + ms).min(1000.0);
        if self.pending > 0.0 && self.since_flag_ms >= 1000.0 {
            self.since_flag_ms = 0.0;
            return Some(std::mem::take(&mut self.pending));
        }
        None
    }

    /// The weight `excess` milliseconds put on the timer's level: one for each [`DRIFT_UNIT_MS`],
    /// at most [`DRIFT_MOST_WEIGHT`].
    pub fn weight(excess: f64) -> f32 {
        ((excess / DRIFT_UNIT_MS) as f32).clamp(0.0, DRIFT_MOST_WEIGHT)
    }

    /// The tick rate changed or the player arrived: start again.
    pub fn reset(&mut self) {
        *self = Self {
            since_flag_ms: self.since_flag_ms,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `seconds` of server ticks of `server_ms` each, with `per_tick` client ticks handled in each.
    fn run(b: &mut Balance, server_ms: f64, per_tick: f64, seconds: f64) -> usize {
        run_at(b, 20.0, server_ms, per_tick, seconds)
    }

    /// [`run`] at the tick rate `rate` (`/tick rate`), which the client's ticks follow.
    fn run_at(b: &mut Balance, rate: f32, server_ms: f64, per_tick: f64, seconds: f64) -> usize {
        let c = TimerConfig::default();
        let mut owed = 0.0;
        let mut flags = 0;
        for _ in 0..(seconds * 1000.0 / server_ms) as usize {
            b.elapse(server_ms, &c);
            owed += per_tick;
            while owed >= 1.0 {
                owed -= 1.0;
                flags += usize::from(b.tick_end(rate, &c).is_some());
            }
        }
        flags
    }

    /// At another tick rate a vanilla client ticks at the rate the server sent it, and each of its
    /// ticks is worth `1000 / rate` ms: never flagged on time, flagged again and again 1.5 times as fast.
    #[test]
    fn the_balance_follows_the_tick_rate() {
        for rate in [10.0_f32, 60.0] {
            let tick_ms = 1000.0 / f64::from(rate);
            assert_eq!(
                run_at(&mut Balance::default(), rate, tick_ms, 1.0, 600.0),
                0,
                "on time at {rate}"
            );
            // Half a tick ahead every server tick: 75 flags in a minute at 10 a second, 94 at 60.
            let flags = run_at(&mut Balance::default(), rate, tick_ms, 1.5, 60.0);
            assert!(flags >= 50, "1.5 times as fast at {rate}: {flags} flags");
        }
        // The rate counts: at 10 a second, a client sending 20 ticks a second is twice as fast.
        assert!(run_at(&mut Balance::default(), 10.0, 100.0, 2.0, 60.0) >= 50);
    }

    #[test]
    fn a_vanilla_client_is_never_flagged() {
        let mut b = Balance::default();
        assert_eq!(run(&mut b, 50.0, 1.0, 600.0), 0);
        // A server that runs at 10 ticks a second handles two client ticks in each.
        assert_eq!(run(&mut b, 100.0, 2.0, 600.0), 0);
    }

    #[test]
    fn a_slow_server_tick_with_its_backlog_is_not_flagged() {
        let (mut b, c) = (Balance::default(), TimerConfig::default());
        b.elapse(3000.0, &c);
        for _ in 0..60 {
            assert_eq!(b.tick_end(20.0, &c), None);
        }
    }

    #[test]
    fn a_short_network_stall_is_not_flagged() {
        let (mut b, c) = (Balance::default(), TimerConfig::default());
        // 800 ms with nothing arriving, then the 16 ticks sent meanwhile.
        for _ in 0..16 {
            b.elapse(50.0, &c);
        }
        b.elapse(50.0, &c);
        for _ in 0..17 {
            assert_eq!(b.tick_end(20.0, &c), None);
        }
    }

    /// A quiet connection banks at most `max_lag_ms` (1000) and the tick that ends the stall: with
    /// the tolerance (300), the ticks sent during a stall of up to 1.35 s are not flagged, and those
    /// of a longer one are (docs/anticheat.md, the timer row).
    #[test]
    fn a_stall_banks_at_most_max_lag_ms() {
        let flagged = |ticks: usize| {
            let (mut b, c) = (Balance::default(), TimerConfig::default());
            // `ticks` server ticks with nothing arriving, then the client ticks sent meanwhile.
            for _ in 0..ticks {
                b.elapse(50.0, &c);
            }
            (0..ticks).any(|_| b.tick_end(20.0, &c).is_some())
        };
        assert!(!flagged(26), "a 1.3 s stall");
        assert!(flagged(28), "a 1.4 s stall");
    }

    #[test]
    fn a_sped_up_client_is_flagged_again_and_again() {
        let mut b = Balance::default();
        // 10 % faster: 5 ms ahead each tick, 300 ms after 3 s, so close to 20 flags a minute.
        let flags = run(&mut b, 50.0, 1.1, 60.0);
        assert!((15..=20).contains(&flags), "{flags}");
        // Twice as fast: a flag every 7 ticks.
        assert!(run(&mut Balance::default(), 50.0, 2.0, 10.0) >= 25);
    }

    #[test]
    fn a_pause_cant_be_saved_for_a_burst() {
        let (mut b, c) = (Balance::default(), TimerConfig::default());
        for _ in 0..200 {
            b.elapse(50.0, &c);
        }
        let flagged = (0..60).any(|_| b.tick_end(20.0, &c).is_some());
        assert!(flagged);
    }

    /// Hears a client through a connection: `send(t)` is when the client sent its tick that was due
    /// at `t` ms (None: never sent), `delay(t)` how long the tick sent at `t` takes to arrive. The
    /// server ticks every 50 ms. Returns the excess counted.
    fn heard(
        seconds: f64,
        mut send: impl FnMut(f64) -> Option<f64>,
        mut delay: impl FnMut(f64) -> f64,
    ) -> f64 {
        let mut d = Drift::default();
        let mut arrivals: Vec<f64> = Vec::new();
        let mut due = 0.0;
        while due < seconds * 1000.0 {
            if let Some(at) = send(due) {
                arrivals.push(at + delay(at).max(0.0));
            }
            due += 50.0;
        }
        arrivals.sort_by(f64::total_cmp);
        let (mut next, mut excess) = (0, 0.0);
        let mut now = 0.0;
        while now < seconds * 1000.0 + 10_000.0 {
            now += 50.0;
            excess += d.elapse(50.0).unwrap_or(0.0);
            while next < arrivals.len() && arrivals[next] <= now {
                d.tick_end(20.0);
                next += 1;
            }
        }
        excess
    }

    /// An honest client is never counted however its ticks reach the server: any steady latency
    /// from 20 to 300 ms with jitter, a route that changes from one to another, stalls of up to
    /// 20 s with the backlog at once, a client frozen 2 s that then catches up (or drops the
    /// ticks, as vanilla does), and bursts of loss every few seconds.
    #[test]
    fn an_honest_client_is_never_counted() {
        let mut seed = 7_u64;
        let rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for base in [20.0, 80.0, 150.0, 300.0] {
            let mut r = rand;
            let jitter = move |_| base + r() * base;
            assert_eq!(heard(300.0, Some, jitter), 0.0, "{base} ms");
        }
        // 300 ms for a minute, then 20 ms.
        assert_eq!(
            heard(180.0, Some, |t| if t < 60_000.0 { 300.0 } else { 20.0 }),
            0.0
        );
        // Stalls of 2 to 20 s: everything sent during one arrives at its end.
        for stall in [2_000.0, 5_000.0, 20_000.0] {
            let delay = |t: f64| {
                let start = 30_000.0;
                if (start..start + stall).contains(&t) {
                    start + stall - t + 40.0
                } else {
                    40.0
                }
            };
            assert_eq!(heard(120.0, Some, delay), 0.0, "{stall} ms stall");
        }
        // A client frozen for 2 s: it sends nothing, then everything it owes at once, or vanilla's
        // 10 ticks and drops the rest.
        for catch_up in [true, false] {
            let send = |t: f64| {
                if (40_000.0..42_000.0).contains(&t) {
                    (catch_up || t >= 41_500.0).then_some(42_000.0)
                } else {
                    Some(t)
                }
            };
            assert_eq!(heard(120.0, send, |_| 60.0), 0.0, "catch up {catch_up}");
        }
        // A burst of loss every 5 s: up to 1.2 s of retransmission, then the backlog.
        let mut r = rand;
        let mut until = 0.0;
        let loss = move |t: f64| {
            if t % 5_000.0 < 50.0 {
                until = t + r() * 1_200.0;
            }
            if t < until { until - t + 50.0 } else { 50.0 }
        };
        assert_eq!(heard(600.0, Some, loss), 0.0, "loss");
    }

    /// A sped-up client is counted for its whole excess beyond the bank, and one that stops for
    /// longer than the window to save up for a burst is counted for most of the burst.
    #[test]
    fn a_sped_up_client_is_counted_for_its_excess() {
        for factor in [1.03, 1.1, 1.5] {
            let excess = heard(120.0, |t| Some(t / factor), |_| 80.0);
            // The 120 s of ticks were sent in 120 / `factor` s: the rest, less the bank.
            let expected = 120_000.0 * (1.0 - 1.0 / factor) - DRIFT_BANK_MS;
            assert!(
                (excess - expected).abs() < 200.0,
                "{factor}: {excess} of {expected}"
            );
        }
        // Silent for 40 s, then twice as fast for 40 s: the bound follows the best of the last
        // 30 s down into the silence, so most of what the burst makes up counts.
        let send = |t: f64| {
            if t < 10_000.0 {
                Some(t)
            } else if t < 50_000.0 {
                None
            } else {
                Some(50_000.0 + (t - 50_000.0) / 2.0)
            }
        };
        let excess = heard(130.0, send, |_| 50.0);
        assert!((20_000.0..27_000.0).contains(&excess), "{excess}");
    }
}
