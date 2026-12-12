//! The `movement` check's rules on the replay's ticks ([`Replay::judge_movement`]): what a client
//! may only do with a modified game, measured against what vanilla's movement made of its own keys.
//!
//! - **Ahead**: each judged tick with a direction key held that the client went farther across
//!   than the replay, by at least [`MIN_AHEAD`], adds that much. The replay goes on from where the client said, so a client that
//!   lies a little each tick (a few percent of speed, no slowdown while using an item or in a
//!   cobweb, more speed on ice, soul sand or honey, a hop or a strafe faster than vanilla's) is
//!   never far off on any one tick, and is counted here for every tick it keeps it up.
//! - **Push**: a push the server sent (ClientboundSetEntityMotionPacket, an explosion's knockback)
//!   that the client's next tick took less than [`TAKEN`] of, along the push.
//! - **Step**: a tick on the ground, with no push, that climbed more than vanilla's step (0.6
//!   blocks) above where the replay ended.
//! - **Unsent**: more than [`UNSENT_TICKS`] client ticks without a position. Vanilla's client sends
//!   one at least every 20 ticks (`LocalPlayer.sendPosition`'s reminder), standing still or not: a
//!   client that holds its moves back to send them later (a blink) goes longer.
//!
//! Only ticks the replay can judge count: none excused or in the drift after an excuse, none in
//! water, gliding, swimming, flying or riding, none in the first [`WARMUP`] ticks of a replay
//! started again from lost history (the ground and sneak it started from are guesses), and none in
//! or just after a burst of ticks heard together with an item in use (the replay can't tell which
//! of them the server's use slowed).
use super::record::Change;
use super::{Over, Played, Replay};

/// The least a tick must go farther across than the replay to count as ahead, in blocks (a tenth
/// of a block a second): below it is float noise.
pub const MIN_AHEAD: f64 = 0.005;
/// The least push, in blocks a tick, that is judged.
pub const MIN_PUSH: f64 = 0.1;
/// The least share of a push along itself that a client takes.
pub const TAKEN: f64 = 0.6;
/// The most a tick ending on the ground may climb above the replay (vanilla's step is 0.6).
pub const STEP: f64 = 0.65;
/// The most client ticks in a row without a position.
pub const UNSENT_TICKS: u32 = 25;
/// The most one catch-up weighs.
pub const MOST_WEIGHT: f32 = 4.0;
/// The ticks at the start of a replay that aren't judged.
pub const WARMUP: u8 = 40;
/// The ticks after a burst with an item in use that aren't judged.
const AFTER_USE: u8 = 20;

/// What the replay keeps for the rules.
#[derive(Clone, Debug, Default)]
pub struct Movement {
    warmup: u8,
    /// The push the next tick takes, if one came since the last tick played.
    push: Option<[f64; 3]>,
    /// Client ticks since the last one with a position.
    unsent: u32,
    /// Ticks still unjudged after a burst with an item in use (what it left the replay's velocity
    /// off by dies out).
    unsure: u8,
}

/// What a catch-up's ticks came to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MovementOver {
    /// Blocks gone farther across than the replay, and on how many ticks.
    pub ahead: f64,
    pub ahead_ticks: u32,
    /// Pushes taken less than [`TAKEN`], and the least share taken.
    pub pushes: u32,
    pub taken: f64,
    /// Ticks that stepped higher than [`STEP`].
    pub steps: u32,
    /// Runs of [`UNSENT_TICKS`] ticks without a position.
    pub unsent: u32,
    /// The tick that went farthest ahead, or the last one that broke another rule.
    pub worst: Option<Played>,
}

impl MovementOver {
    /// Whether any rule counted.
    pub fn counted(&self) -> bool {
        *self != Self::default()
    }

    /// What it weighs on the check's level: 2 for each rule broken, and the blocks ahead when the
    /// speed rule acts (`speed_acts`), at most [`MOST_WEIGHT`].
    pub fn weight(&self, speed_acts: bool) -> f32 {
        let broken = self.pushes + self.steps + self.unsent;
        let ahead = if speed_acts { self.ahead as f32 } else { 0.0 };
        (ahead + 2.0 * broken as f32).min(MOST_WEIGHT)
    }

    /// What the log says of it.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.ahead_ticks > 0 {
            let ticks = if self.ahead_ticks == 1 {
                "tick"
            } else {
                "ticks"
            };
            parts.push(format!(
                "went {:.3} blocks farther across than its keys allow ({} {ticks})",
                self.ahead, self.ahead_ticks
            ));
        }
        if self.pushes > 0 {
            parts.push(format!(
                "took {:.0}% of the server's push ({} pushes)",
                self.taken * 100.0,
                self.pushes
            ));
        }
        if self.steps > 0 {
            parts.push(format!(
                "stepped up higher than a step ({} ticks)",
                self.steps
            ));
        }
        if self.unsent > 0 {
            parts.push(format!(
                "sent no position for {UNSENT_TICKS} ticks ({} times)",
                self.unsent
            ));
        }
        parts.join(", ")
    }
}

impl Movement {
    /// A replay started again from history the record no longer kept: what the client keeps that
    /// no move shows (the ground under it, its sneak) is unknown for a while.
    pub fn lost_history() -> Self {
        Self {
            warmup: WARMUP,
            ..Self::default()
        }
    }

    /// A change of the server's reaches the replay, with the body's velocity before it.
    pub fn pushed(&mut self, change: Change, before: horizon_core::geometry::Vec3) {
        let push = match change {
            Change::Velocity(v) => [v[0] - before.x, v[1] - before.y, v[2] - before.z],
            Change::Knockback(k) => k,
            _ => return,
        };
        let sum = self
            .push
            .map_or(push, |p| [p[0] + push[0], p[1] + push[1], p[2] + push[2]]);
        self.push = Some(sum);
    }
}

fn across(v: [f64; 3]) -> f64 {
    v[0].hypot(v[2])
}

/// How much farther across than the replay the client went on `p`.
fn ahead(p: &Played) -> f64 {
    let replay = [p.client[0] - p.off[0], 0.0, p.client[2] - p.off[2]];
    across(p.client) - across(replay)
}

impl Replay {
    /// The rules on a tick just played. `judged`: not excused, nor in the drift after an excuse;
    /// `burst`: one of several ticks heard together.
    pub(super) fn judge_movement(
        &mut self,
        played: &Played,
        has_position: bool,
        judged: bool,
        burst: bool,
        over: &mut Over,
    ) {
        const EXCLUDED: u8 =
            Played::WATER | Played::GLIDING | Played::SWIMMING | Played::FLYING | Played::RIDING;
        let m = &mut self.movement;
        let out = &mut over.movement;
        m.unsent = if has_position { 0 } else { m.unsent + 1 };
        if m.unsent > UNSENT_TICKS {
            m.unsent = 0;
            out.unsent += 1;
            out.worst = Some(*played);
        }
        let push = m.push.take();
        if m.warmup > 0 {
            m.warmup -= 1;
            return;
        }
        if burst && (self.using.is_some() || self.use_window > 0) {
            m.unsure = AFTER_USE;
        }
        if m.unsure > 0 {
            m.unsure -= 1;
            return;
        }
        if !judged || !has_position || played.state & EXCLUDED != 0 {
            return;
        }
        let client = played.client;
        let ahead = ahead(played);
        // With no direction key told the blatant check's slide rule judges it: honest clients
        // slide faster than the replay for a few ticks now and then (`super::SLIDE`).
        let keys = played.input & 0b1111 != 0;
        if keys && ahead >= MIN_AHEAD {
            out.ahead += ahead;
            out.ahead_ticks += 1;
            if out.worst.is_none_or(|w| self::ahead(&w) < ahead) {
                out.worst = Some(*played);
            }
        }
        if let Some(p) = push {
            // Across and up apart: a client may drop either (an anti-knockback that keeps the
            // lift, or the other way round).
            let off = played.off;
            let across_p = p[0] * p[0] + p[2] * p[2];
            let taken = [
                (across_p, (off[0] * p[0] + off[2] * p[2]) / across_p),
                (p[1] * p[1], off[1] / p[1]),
            ]
            .into_iter()
            .filter(|&(square, _)| square >= MIN_PUSH * MIN_PUSH)
            .map(|(_, along)| 1.0 + along)
            .reduce(f64::min);
            if let Some(taken) = taken
                && taken < TAKEN
            {
                out.pushes += 1;
                out.taken = if out.pushes == 1 {
                    taken
                } else {
                    out.taken.min(taken)
                };
                out.worst = Some(*played);
            }
        }
        // A push this tick (a wind charge under the feet) may lift it more than a step.
        if push.is_none()
            && played.state & Played::GROUND != 0
            && client[1] > STEP
            && played.off[1] > 0.4
        {
            out.steps += 1;
            out.worst = Some(*played);
        }
    }
}
