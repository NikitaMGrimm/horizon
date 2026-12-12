//! Combat: attacks vanilla's client can't send (docs/anticheat.md).
//!
//! Vanilla's client sends ServerboundAttackPacket from one place only, `Minecraft.startAttack`, run from
//! `handleKeybinds` once per client tick. It attacks the entity of the tick's `hitResult`, which
//! `Minecraft.tick` picks once before the keys are handled, so every attack of one client tick is on the
//! same entity. And each attack swings the arm (ServerboundPunchPacket) in the same call, so a client
//! tick never has more attacks than swings: a tick that does comes from a kill aura hiding its swing.
//! The swing is counted before or after the attack, as older clients behind a version proxy swing
//! first; a swing without an attack (a miss, a block) is fine. An attack whose swing is still missing
//! when the next attack comes is counted then, not when the tick ends: a client that never ends its
//! ticks (ServerboundClientTickEndPacket withheld) was never counted at all.
//!
//! [`Context`] keeps what spans ticks. Two of its rules act: a sustained click rate no hand reaches
//! ([`Foul::Rate`]), and two entities of one tick so far apart around the player that no single
//! crosshair holds both ([`Foul::WideTargets`]). Its other rules only log ([`Hint`]): `handleKeybinds`
//! skips the attack key while an item is in use, and `Minecraft.tick` skips `handleKeybinds` while a
//! screen is open (a container, the bed's chat); a critical hit needs a fall the client's own moves
//! didn't make; clicks at one exact interval; and a target swapped for one far around the player
//! from one tick to the next. A dead player's attacks never get this far: the hub drops them as
//! `handleAttack` does (`hasClientLoaded`).
//!
//! Attack speed itself is the server's: `Player.attack` scales the blow by the server's own
//! `getAttackStrengthScale`, whose ticker the server resets on each swing (`handlePunch`) and attack
//! (`Player.onAttack`), and `handleAttack` drops an attack under `cannotAttackWithItem(item, 5)`. A
//! client that attacks before its cooldown deals the weaker blow vanilla's server gives it, so no
//! rule here repeats that.

use std::collections::VecDeque;

/// What breaks vanilla's way of attacking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Foul {
    /// A client tick with more attacks than swings: how many more.
    NoSwing(u32),
    /// A second entity attacked in the same client tick: the first one and this one.
    TwoTargets(i32, i32),
    /// [`Foul::TwoTargets`] with the two more than [`WIDE`] degrees apart around the player's eyes,
    /// however far either may have moved since its client saw it: the angle left after that.
    WideTargets(i32, i32, f32),
    /// At least [`RATE_ATTACKS`] attacks within fewer than [`RATE_TICKS`] client ticks and as
    /// many server ticks: how many, over how many ticks of the slower clock.
    Rate(u32, u64),
}

impl Foul {
    /// What the foul weighs on the combat level. A tick with a missing swing or a second target
    /// weighs 1, as it always has; the fouls no hand makes on a lag weigh enough that a few kick.
    pub fn weight(self) -> f32 {
        match self {
            Foul::NoSwing(_) | Foul::TwoTargets(..) => 1.0,
            Foul::WideTargets(..) | Foul::Rate(..) => 5.0,
        }
    }
}

/// The attacks of the client tick being heard.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Attacks {
    /// The entity this tick attacked first.
    target: Option<i32>,
    attacks: u32,
    swings: u32,
    /// Attacks without a swing already counted, before the tick's end.
    counted: u32,
}

impl Attacks {
    /// ServerboundAttackPacket on entity `target`.
    pub fn attack(&mut self, target: i32) -> Option<Foul> {
        self.attacks = self.attacks.saturating_add(1);
        let first = *self.target.get_or_insert(target);
        if first != target {
            return Some(Foul::TwoTargets(first, target));
        }
        // This attack's swing may still come; the swings of the ones before it had to.
        let unswung = self
            .attacks
            .saturating_sub(self.swings.saturating_add(1))
            .saturating_sub(self.counted);
        self.counted = self.counted.saturating_add(unswung);
        (unswung > 0).then_some(Foul::NoSwing(unswung))
    }

    /// ServerboundPunchPacket: the arm swung.
    pub fn swing(&mut self) {
        self.swings = self.swings.saturating_add(1);
    }

    /// ServerboundClientTickEndPacket: the tick's attacks are counted, and the next tick picks its
    /// target again.
    pub fn tick_end(&mut self) -> Option<Foul> {
        let unswung = self
            .attacks
            .saturating_sub(self.swings)
            .saturating_sub(self.counted);
        *self = Self::default();
        (unswung > 0).then_some(Foul::NoSwing(unswung))
    }
}

/// Attacks within [`RATE_TICKS`] that act: 25 a second for three seconds. A person's fastest
/// jitter or butterfly clicking reaches about 20 a second in bursts, and only the clicks with an
/// entity under the crosshair are attacks.
pub const RATE_ATTACKS: usize = 75;
/// Attacks within [`RATE_TICKS`] that log: 22 a second for three seconds.
pub const BUSY_ATTACKS: usize = 66;
/// The window of the click rate, in client ticks and in server ticks alike.
pub const RATE_TICKS: u64 = 60;
/// The fewest ticks of either clock between two [`Foul::Rate`] flags.
const RATE_EVERY: u64 = 20;

/// Degrees between two targets of one tick, from the player's eyes, above which they are
/// [`Foul::WideTargets`], and between the targets of two ticks in a row above which the swap is a
/// [`Hint::Swap`].
pub const WIDE: f64 = 90.0;
/// The most server ticks since the client last ended a tick for two targets of one tick to be
/// [`Foul::WideTargets`]: a client that ends no ticks (one behind a version proxy that sends no
/// tick ends) keeps one "tick" across many, whose targets may be anywhere.
const ENDING: u64 = 5;
/// Below this distance from the eyes, in blocks, a target's direction says too little.
const NEAR: f64 = 1.0;
/// Wide swaps within [`SWAP_TICKS`] client ticks that log.
const SWAPS: usize = 3;
const SWAP_TICKS: u64 = 40;

/// Intervals in a row, in client ticks, all the same, that log. A hand clicking ten times a second
/// with a fifth of its interval as spread repeats its interval to the tick about two times in three,
/// forty times in a row about once in three million.
pub const REGULAR: u32 = 40;
/// The intervals [`REGULAR`] judges, in client ticks: from 2 (a hand at 20 clicks a second lands
/// on one tick apart most of the time, whatever its spread) to a second.
const REGULAR_LEAST: u64 = 2;
const REGULAR_MOST: u64 = 20;

/// Server ticks between the change of a state and the earliest ping whose answer shows the
/// client had it (the ping that ends the server's tick follows the tick's packets).
const SEEN_AFTER: u64 = 1;
/// Client ticks an item must have been in use before an attack counts against it: the tick of
/// the use itself may attack first (`handleKeybinds` handles the attack key before the use key).
const USED_FOR: u64 = 2;

/// The longest the replay may take to play an attack's tick before it is left unjudged, in client
/// ticks, and the most attacks waiting for it.
const CRIT_WAIT: u64 = 200;
const CRITS_WAITING: usize = 8;
/// The most ticks of a hop looked back over for its take-off: a jump's arc on flat ground is 12.
pub const HOP_TICKS: usize = 14;
/// The most the client may be off the replay on any tick of the hop, in blocks: farther off, the
/// replay is lost (an excuse, a lag) and says nothing of the ground.
const HOP_OFF: f64 = 0.5;

/// Server ticks between two log lines of the same [`Hint`] for one player: five seconds.
pub const HINT_EVERY: u64 = 100;

/// What only logs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hint {
    /// [`BUSY_ATTACKS`] attacks in under [`RATE_TICKS`] ticks of both clocks.
    Busy(u32, u64),
    /// [`REGULAR`] or more intervals in a row of this many client ticks.
    Regular(u32, u64),
    /// [`SWAPS`] swaps within [`SWAP_TICKS`] client ticks, each to a target more than [`WIDE`]
    /// degrees around from the one of the tick before; the widest, in degrees.
    Swap(f32),
    /// An attack while the server and the client's own packets had an item in use.
    Using,
    /// An attack with a container the client had open.
    Container,
    /// An attack in bed, the bed's screen open.
    Sleeping,
    /// A critical hit's fall the replay of the client's own moves doesn't make: the client's hop
    /// took off where the replay stayed on the ground.
    FakeCrit,
}

impl Hint {
    const COUNT: usize = 7;

    fn index(self) -> usize {
        match self {
            Hint::Busy(..) => 0,
            Hint::Regular(..) => 1,
            Hint::Swap(_) => 2,
            Hint::Using => 3,
            Hint::Container => 4,
            Hint::Sleeping => 5,
            Hint::FakeCrit => 6,
        }
    }

    /// What its log line says.
    pub fn describe(self) -> String {
        match self {
            Hint::Busy(n, ticks) => format!("{n} attacks in {ticks} ticks"),
            Hint::Regular(n, every) => {
                format!("{n} attacks in a row exactly {every} ticks apart")
            }
            Hint::Swap(angle) => {
                format!(
                    "swapped targets {SWAPS} times in {SWAP_TICKS} ticks, up to {angle:.0} degrees around"
                )
            }
            Hint::Using => "attacked with an item in use".into(),
            Hint::Container => "attacked with a container open".into(),
            Hint::Sleeping => "attacked in bed".into(),
            Hint::FakeCrit => "attacked falling from a hop its own moves didn't make".into(),
        }
    }
}

/// Where a target was, as far as the server knows, and how far it may have moved since the
/// client saw it there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub at: [f64; 3],
    pub slack: f64,
}

/// The degrees between `a` and `b` around `eye`, less the most that their slack could take off:
/// None where either is too near the eyes to have a direction.
pub fn apart(eye: [f64; 3], a: Seen, b: Seen) -> Option<f64> {
    let to = |s: Seen| [0, 1, 2].map(|k| s.at[k] - eye[k]);
    let (da, db) = (to(a), to(b));
    let len = |d: [f64; 3]| (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let (la, lb) = (len(da), len(db));
    if !(la >= NEAR && lb >= NEAR) {
        return None;
    }
    let cos = (da[0] * db[0] + da[1] * db[1] + da[2] * db[2]) / (la * lb);
    let raw = cos.clamp(-1.0, 1.0).acos().to_degrees();
    // A target that moved `slack` blocks sideways turns its direction by at most asin(slack / d).
    let margin = |slack: f64, d: f64| (slack.max(0.0) / d).min(1.0).asin().to_degrees();
    let left = raw - margin(a.slack, la) - margin(b.slack, lb);
    left.is_finite().then_some(left)
}

/// A state the server has the player in that vanilla's client attacks in only before it hears of
/// it: since which server tick, and which one of its kind (a container's generation).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gate {
    since: Option<(u64, u64)>,
}

impl Gate {
    /// The state as the server has it at server tick `now`: `on`, and which one.
    pub fn observe(&mut self, on: Option<u64>, now: u64) {
        self.since = match (on, self.since) {
            (Some(which), Some((since, was))) if which == was => Some((since, which)),
            (Some(which), _) => Some((now, which)),
            (None, _) => None,
        };
    }

    /// The state, once the client answered a ping sent after it began (`seen`, the last server
    /// tick it answered for, two of its ticks ago): which one it is.
    pub fn settled(&self, seen: Option<u64>) -> Option<u64> {
        let (since, which) = self.since?;
        (seen? >= since + SEEN_AFTER).then_some(which)
    }

    pub fn which(&self) -> Option<u64> {
        self.since.map(|(_, which)| which)
    }
}

/// A client tick the replay played, as the fake-crit rule reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Replayed {
    /// The replayed body ended the tick on the ground.
    pub replay_ground: bool,
    /// The client said it ended the tick off the ground.
    pub said_air: bool,
    /// How far the client said it went up in the tick (down below 0), in blocks.
    pub client_dy: f64,
    /// How far the client ended from the replay, in blocks.
    pub offset: f64,
    /// The client held the jump key in the tick.
    pub jump: bool,
}

/// Whether an attack after the client ticks `ticks` (oldest first, the last one just before the
/// attack) is a critical hit's fall the client's moves didn't make. `Player.canCriticalAttack`
/// wants a fall and no ground: the client says it is off the ground and going down on the last
/// tick. The ticks it said it was off the ground since it last said otherwise are the hop, and the
/// hop's first tick, its take-off, went up where the replay stayed on the ground: no jump of the
/// client's own keys, no push the server sent (the replay plays both). The replay takes each tick
/// from where the client said it was, so it falls back with the hop after its take-off; every tick
/// of the hop near the replay, and the tick before it known. A take-off with the jump key held isn't
/// judged: the replay may not know when the client's jump delay let it jump (after an excuse, at
/// the replay's start), and a jump is no fake.
pub fn fake_crit(ticks: &[Replayed]) -> bool {
    let Some(last) = ticks.last() else {
        return false;
    };
    if !(last.said_air && last.client_dy < 0.0) {
        return false;
    }
    let hop = ticks.iter().rev().take_while(|t| t.said_air).count();
    if hop == ticks.len() || hop > HOP_TICKS {
        return false;
    }
    let hop = &ticks[ticks.len() - hop..];
    let take_off = hop[0];
    take_off.replay_ground
        && !take_off.jump
        && take_off.client_dy > 0.0
        && hop.iter().all(|t| t.offset <= HOP_OFF)
}

/// The states of [`Context::gates`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Container = 0,
    Sleeping = 1,
}

impl State {
    pub const ALL: [State; 2] = [State::Container, State::Sleeping];

    fn hint(self) -> Hint {
        match self {
            State::Container => Hint::Container,
            State::Sleeping => Hint::Sleeping,
        }
    }
}

/// One player's combat beyond the tick being heard.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// Client ticks ended, and the server tick the last one was heard on.
    ticks: u64,
    ended_at: Option<u64>,
    /// The last attacks: the client tick each came in and the server tick it was heard on.
    clicks: VecDeque<(u64, u64)>,
    /// The client and server ticks of the last [`Foul::Rate`].
    rated: Option<(u64, u64)>,
    /// The client tick of the last attack, the interval before it, and how many in a row had it.
    last_click: Option<u64>,
    interval: (u64, u32),
    /// The first target of the tick being heard, and where it was.
    tick_target: Option<(i32, Option<Seen>)>,
    /// The target of the last tick that attacked: which, where, and in which client tick.
    last_target: Option<(i32, Option<Seen>, u64)>,
    /// The client ticks of the last wide swaps, and the widest of them.
    swaps: VecDeque<(u64, f32)>,
    /// The last server tick the client answered for, as of each of its last three tick ends.
    seen: [Option<u64>; 3],
    gates: [Gate; 2],
    /// The client tick from which the item in use was, and whether the use still holds.
    used_since: Option<u64>,
    /// Attacks in a state, waiting for the server's next tick to show the state outlasted them:
    /// the state, which one, and the server tick of the attack.
    pending: Vec<(State, u64, u64)>,
    /// Attacks the server took as falling, waiting for the replay: the client tick before each, as
    /// the replay's record counts them.
    crits: VecDeque<u64>,
    /// Each hint's lines, and the server tick of its last one.
    logged: [u32; Hint::COUNT],
    last_logged: [Option<u64>; Hint::COUNT],
}

impl Context {
    /// Client ticks ended so far.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// An attack on `target` heard on server tick `now`; `seen`, where the server has it. A
    /// [`Foul::Rate`] once the click rate passes what a hand reaches, and the hints it gives.
    pub fn attack(
        &mut self,
        target: i32,
        seen: Option<Seen>,
        eye: [f64; 3],
        now: u64,
        hints: &mut Vec<Hint>,
    ) -> Option<Foul> {
        let tick = self.ticks + 1;
        // The click rate, by the slower of the client's clock and the server's: a lag's backlog
        // comes in a heap on the server's, and a client that ends no ticks stops its own.
        self.clicks.push_back((tick, now));
        while self.clicks.len() > RATE_ATTACKS {
            self.clicks.pop_front();
        }
        let within = |n: usize, clicks: &VecDeque<(u64, u64)>| {
            let &(t, s) = clicks.get(clicks.len().checked_sub(n)?)?;
            let span = (tick - t).max(now.saturating_sub(s));
            (span < RATE_TICKS).then_some(span)
        };
        let mut foul = None;
        if let Some(span) = within(RATE_ATTACKS, &self.clicks) {
            if self
                .rated
                .is_none_or(|(t, s)| tick >= t + RATE_EVERY || now >= s + RATE_EVERY)
            {
                self.rated = Some((tick, now));
                foul = Some(Foul::Rate(RATE_ATTACKS as u32, span.max(1)));
            }
        } else if let Some(span) = within(BUSY_ATTACKS, &self.clicks) {
            hints.push(Hint::Busy(BUSY_ATTACKS as u32, span.max(1)));
        }
        // The interval in client ticks; several attacks in one tick are no interval.
        if let Some(last) = self.last_click.replace(tick) {
            match tick - last {
                0 => {}
                every if every == self.interval.0 => {
                    self.interval.1 = self.interval.1.saturating_add(1);
                    if (REGULAR_LEAST..=REGULAR_MOST).contains(&every) && self.interval.1 >= REGULAR
                    {
                        hints.push(Hint::Regular(self.interval.1, every));
                    }
                }
                every => self.interval = (every, 1),
            }
        }
        // A swap from the last tick's target to a far one.
        if self.tick_target.is_none() {
            self.tick_target = Some((target, seen));
            if let Some((was, was_seen, at)) = self.last_target
                && was != target
                && tick == at + 1
                && let Some(angle) = was_seen.zip(seen).and_then(|(a, b)| apart(eye, a, b))
                && angle > WIDE
            {
                self.swaps.push_back((tick, angle as f32));
            }
            while self
                .swaps
                .front()
                .is_some_and(|&(t, _)| tick >= t + SWAP_TICKS)
            {
                self.swaps.pop_front();
            }
            if self.swaps.len() >= SWAPS {
                let widest = self.swaps.iter().map(|&(_, a)| a).fold(0.0, f32::max);
                self.swaps.clear();
                hints.push(Hint::Swap(widest));
            }
            self.last_target = Some((target, seen, tick));
        }
        foul
    }

    /// [`Foul::TwoTargets`] made [`Foul::WideTargets`] where the tick's first target and this one,
    /// `seen` where the server has it, are more than [`WIDE`] degrees apart around `eye`, while
    /// the client ends its ticks (the last within [`ENDING`] server ticks of `now`).
    pub fn widen(&self, foul: Foul, seen: Option<Seen>, eye: [f64; 3], now: u64) -> Foul {
        let Foul::TwoTargets(first, then) = foul else {
            return foul;
        };
        if self.ended_at.is_none_or(|t| now > t + ENDING) {
            return foul;
        }
        let first_seen = self.tick_target.and_then(|(_, s)| s);
        match first_seen.zip(seen).and_then(|(a, b)| apart(eye, a, b)) {
            Some(angle) if angle > WIDE => Foul::WideTargets(first, then, angle as f32),
            _ => foul,
        }
    }

    /// An attack heard on server tick `now`, with the states the server has the player in: the
    /// ones the client had seen wait for the server's next tick ([`Context::outlasted`]), as a
    /// packet before the attack in the same batch (a container closed, a respawn) is the game's,
    /// handled after this. `using`: an item the client said it uses and hasn't let go of, which
    /// the server has in use too.
    pub fn attacked_in(&mut self, using: bool, now: u64, hints: &mut Vec<Hint>) {
        let seen = self.seen[0];
        for state in State::ALL {
            if let Some(which) = self.gates[state as usize].settled(seen)
                && self.pending.len() < 16
            {
                self.pending.push((state, which, now));
            }
        }
        if using
            && self
                .used_since
                .is_some_and(|t| self.ticks + 1 >= t + USED_FOR)
        {
            hints.push(Hint::Using);
        }
    }

    /// ServerboundClientTickEndPacket heard on server tick `now`: `seen`, the last server tick the
    /// client answered for; `states`, the server's (which one of each, or None); `using`, whether
    /// the client said it uses an item and hasn't let go. The attacks whose state outlasted them
    /// are hinted.
    pub fn tick_end(
        &mut self,
        seen: Option<u64>,
        states: [Option<u64>; 2],
        using: bool,
        now: u64,
        hints: &mut Vec<Hint>,
    ) {
        self.ticks += 1;
        self.ended_at = Some(now);
        self.tick_target = None;
        self.seen = [self.seen[1], self.seen[2], seen];
        self.used_since = match (using, self.used_since) {
            (true, Some(t)) => Some(t),
            (true, None) => Some(self.ticks),
            (false, _) => None,
        };
        for state in State::ALL {
            self.gates[state as usize].observe(states[state as usize], now);
        }
        let gates = self.gates;
        self.pending.retain(|&(state, which, at)| {
            if now <= at {
                return true;
            }
            if gates[state as usize].which() == Some(which) {
                hints.push(state.hint());
            }
            false
        });
    }

    /// An attack the server took as falling, after the record's client tick `tick` (the last one
    /// ended): judged once the replay has played it ([`Context::judge_crits`]).
    pub fn falling_attack(&mut self, tick: u64) {
        if self.crits.back() != Some(&tick) && tick >= 2 {
            if self.crits.len() == CRITS_WAITING {
                self.crits.pop_front();
            }
            self.crits.push_back(tick);
        }
    }

    /// The attacks waiting for the replay, now that it has played up to client tick `played` of
    /// the `ended` its record has: `tick(n)` is client tick `n` as played, while the replay keeps
    /// it. A fake crit is hinted.
    pub fn judge_crits(
        &mut self,
        played: u64,
        ended: u64,
        tick: impl Fn(u64) -> Option<Replayed>,
        hints: &mut Vec<Hint>,
    ) {
        // A record made anew counts from 0 again: what waited was another record's.
        if self.crits.back().is_some_and(|&at| at > ended) {
            self.crits.clear();
        }
        while let Some(&at) = self.crits.front() {
            if at > played {
                // The replay starts again behind a teleport: an attack it never plays waits only
                // so long.
                if ended > at + CRIT_WAIT {
                    self.crits.pop_front();
                    continue;
                }
                break;
            }
            self.crits.pop_front();
            // The hop and the tick before it, oldest first, as far back as the replay keeps.
            let mut hop: Vec<Replayed> = (0..=HOP_TICKS as u64 + 1)
                .map_while(|back| tick(at.checked_sub(back)?))
                .collect();
            hop.reverse();
            if fake_crit(&hop) {
                hints.push(Hint::FakeCrit);
            }
        }
    }

    /// Whether a line for `hint` may be written at server tick `now` (at most one each
    /// [`HINT_EVERY`]); each one is counted either way.
    pub fn hinted(&mut self, hint: Hint, now: u64) -> bool {
        let i = hint.index();
        self.logged[i] = self.logged[i].saturating_add(1);
        let write = self.last_logged[i].is_none_or(|t| now >= t + HINT_EVERY);
        if write {
            self.last_logged[i] = Some(now);
        }
        write
    }

    /// How many times `hint` was given, whether or not a line was written.
    pub fn hints(&self, hint: Hint) -> u32 {
        self.logged[hint.index()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vanilla_tick_is_clean() {
        let mut a = Attacks::default();
        // Two clicks in one tick on the same entity, each swung for.
        for _ in 0..2 {
            assert_eq!(a.attack(7), None);
            a.swing();
        }
        assert_eq!(a.tick_end(), None);
        // The next tick may attack another entity, swinging first (an older client).
        a.swing();
        assert_eq!(a.attack(8), None);
        assert_eq!(a.tick_end(), None);
        // A swing on its own (a miss, a block) is fine.
        a.swing();
        assert_eq!(a.tick_end(), None);
    }

    #[test]
    fn an_attack_not_swung_for_is_caught() {
        let mut a = Attacks::default();
        a.attack(7);
        assert_eq!(a.tick_end(), Some(Foul::NoSwing(1)));
        // A swing in the tick before doesn't count for this one.
        a.swing();
        a.tick_end();
        // The first attack's swing is missing when the second comes: counted then, once.
        assert_eq!(a.attack(7), None);
        assert_eq!(a.attack(7), Some(Foul::NoSwing(1)));
        a.swing();
        assert_eq!(a.tick_end(), None);
    }

    #[test]
    fn attacks_not_swung_for_are_caught_in_a_tick_that_never_ends() {
        let mut a = Attacks::default();
        assert_eq!(a.attack(7), None);
        for _ in 0..50 {
            assert_eq!(a.attack(7), Some(Foul::NoSwing(1)));
        }
        // Swung for, in either order, any number of attacks in a tick are fine.
        let mut a = Attacks::default();
        for _ in 0..50 {
            assert_eq!(a.attack(7), None);
            a.swing();
        }
        for _ in 0..50 {
            a.swing();
            assert_eq!(a.attack(7), None);
        }
        assert_eq!(a.tick_end(), None);
    }

    #[test]
    fn two_entities_in_one_tick_are_caught() {
        let mut a = Attacks::default();
        a.attack(7);
        a.swing();
        assert_eq!(a.attack(8), Some(Foul::TwoTargets(7, 8)));
        a.swing();
        // Still against the tick's first target.
        assert_eq!(a.attack(9), Some(Foul::TwoTargets(7, 9)));
        a.swing();
        assert_eq!(a.tick_end(), None);
    }

    /// A deterministic stream of numbers in [0, 1), so the clickers below are the same each run.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }

        /// About normal, mean 0 and deviation 1 (twelve uniforms).
        fn normal(&mut self) -> f64 {
            (0..12).map(|_| self.next()).sum::<f64>() - 6.0
        }
    }

    /// Clicks at these milliseconds, heard `lag(ms)` server ticks late (never before an earlier
    /// one): the fouls and hints of each, as `Context` sees them with the tick ends between.
    fn clicks(times: &[f64], lag: impl Fn(f64) -> u64) -> (Vec<Foul>, Vec<Hint>) {
        let (mut c, mut fouls, mut hints) = (Context::default(), Vec::new(), Vec::new());
        let (mut tick, mut heard) = (0u64, 0u64);
        let seen = |at: [f64; 3]| Some(Seen { at, slack: 0.0 });
        for &ms in times {
            let client = (ms / 50.0) as u64;
            while tick < client {
                tick += 1;
                c.tick_end(None, [None; 2], false, heard.max(tick), &mut hints);
            }
            heard = heard.max(client + lag(ms));
            fouls.extend(c.attack(7, seen([3.0, 1.6, 0.0]), [0.0; 3], heard, &mut hints));
        }
        (fouls, hints)
    }

    fn rates(fouls: &[Foul]) -> usize {
        fouls.iter().filter(|f| matches!(f, Foul::Rate(..))).count()
    }

    /// People clicking as fast as they do, for minutes: jitter clicking at 12 to 20 a second with
    /// the spread a hand has, and butterfly clicking (two fingers, each click sometimes counted
    /// twice by the switch) at up to 20 a second, in bursts and with pauses, heard over a
    /// connection that holds packets back and lets them go in a heap. None of it acts.
    #[test]
    fn a_hand_clicking_as_fast_as_it_can_never_flags() {
        let mut rng = Lcg(7);
        let lags: [&dyn Fn(f64) -> u64; 3] = [
            &|_| 0,
            // 300 ms of ping, and every few seconds a second held back and let go at once.
            &|ms| 6 + if (ms as u64 / 3000) % 2 == 1 { 20 } else { 0 },
            &|ms| (ms * 7.3) as u64 % 11,
        ];
        for lag in lags {
            for cps in [12.0, 15.0, 18.0, 20.0] {
                // Jitter: intervals with a fifth of their length as deviation.
                let mut times = Vec::new();
                let mut ms = 0.0;
                while ms < 120_000.0 {
                    ms += (1000.0 / cps) * (1.0 + 0.2 * rng.normal()).max(0.3);
                    times.push(ms);
                }
                let (fouls, _) = clicks(&times, lag);
                assert_eq!(rates(&fouls), 0, "jitter at {cps}");
                // Butterfly: pairs a few milliseconds apart, at `cps` counted clicks.
                let mut times = Vec::new();
                let mut ms = 0.0;
                while ms < 120_000.0 {
                    ms += (2000.0 / cps) * (1.0 + 0.25 * rng.normal()).max(0.3);
                    times.push(ms);
                    times.push(ms + 8.0 + 20.0 * rng.next());
                    // Now and then a short pause to breathe.
                    if rng.next() < 0.02 {
                        ms += 400.0;
                    }
                }
                times.sort_by(f64::total_cmp);
                let (fouls, _) = clicks(&times, lag);
                assert_eq!(rates(&fouls), 0, "butterfly at {cps}");
            }
        }
    }

    /// A click rate no hand keeps up, by both clocks, acts within a second of the window filling,
    /// and again each second; however late the server hears it.
    #[test]
    fn a_rate_no_hand_keeps_up_is_caught() {
        for cps in [26.0, 30.0, 40.0, 100.0] {
            for lag in [0u64, 6, 20] {
                let times: Vec<f64> = (1..(cps * 10.0) as usize)
                    .map(|n| n as f64 * 1000.0 / cps)
                    .collect();
                let (fouls, _) = clicks(&times, |ms| lag + (ms as u64 / 1000) % 3);
                // Ten seconds: the first within three, then one a second.
                assert!(
                    (6..=10).contains(&rates(&fouls)),
                    "{cps} a second, {lag} ticks late: {fouls:?}"
                );
            }
        }
    }

    /// A client that stops ending its ticks keeps its clicks on the server's clock: a thousand
    /// attacks in one tick that never ends act; and a lag's backlog, all heard on one server tick,
    /// is still timed by the client's ticks.
    #[test]
    fn the_rate_is_timed_by_the_slower_clock() {
        let (mut c, mut hints) = (Context::default(), Vec::new());
        let mut fouls = Vec::new();
        for n in 0..1000u64 {
            fouls.extend(c.attack(7, None, [0.0; 3], n / 40, &mut hints));
        }
        assert!(rates(&fouls) > 0, "a tick that never ends");
        // Twenty a second for three seconds, heard at once after it.
        let (mut c, mut fouls) = (Context::default(), Vec::new());
        for tick in 0..60u64 {
            fouls.extend(c.attack(7, None, [0.0; 3], 100, &mut hints));
            fouls.extend(c.attack(7, None, [0.0; 3], 100, &mut hints));
            c.tick_end(None, [None; 2], false, 100, &mut hints);
            let _ = tick;
        }
        assert_eq!(rates(&fouls), 2, "two a tick is 40 a second: {fouls:?}");
        let (mut c, mut fouls) = (Context::default(), Vec::new());
        for _ in 0..60u64 {
            fouls.extend(c.attack(7, None, [0.0; 3], 100, &mut hints));
            c.tick_end(None, [None; 2], false, 100, &mut hints);
        }
        assert_eq!(rates(&fouls), 0, "one a tick is 20 a second");
    }

    /// Clicks to the exact tick over and over log; a hand's spread doesn't.
    #[test]
    fn clicks_at_one_exact_interval_log_and_a_hands_dont() {
        let regular = |hints: &[Hint]| {
            hints
                .iter()
                .filter(|h| matches!(h, Hint::Regular(..)))
                .count()
        };
        for every in [2.0, 4.0, 13.0] {
            let times: Vec<f64> = (1..60).map(|n| n as f64 * every * 50.0 + 10.0).collect();
            let (_, hints) = clicks(&times, |_| 0);
            assert!(regular(&hints) > 0, "every {every} ticks");
        }
        let mut rng = Lcg(3);
        for cps in [20.0, 16.0, 10.0, 5.0, 1.6] {
            let mut times = Vec::new();
            let mut ms = 0.0;
            while ms < 600_000.0 {
                ms += (1000.0 / cps) * (1.0 + 0.2 * rng.normal()).max(0.3);
                times.push(ms);
            }
            let (_, hints) = clicks(&times, |_| 0);
            assert_eq!(regular(&hints), 0, "a hand at {cps} a second");
        }
    }

    #[test]
    fn targets_far_apart_around_the_eyes_are_wide_whatever_their_slack_leaves() {
        let eye = [0.0, 1.62, 0.0];
        let at = |x: f64, z: f64, slack: f64| Seen {
            at: [x, 1.6, z],
            slack,
        };
        // In front and behind, a little below the eyes: nearly 180 degrees.
        let behind = apart(eye, at(3.0, 0.0, 0.0), at(-3.0, 0.0, 0.0)).unwrap();
        assert!((behind - 180.0).abs() < 1.0, "{behind}");
        // Side by side 45 degrees apart: never wide, whatever the slack.
        let near = apart(eye, at(3.0, 0.0, 0.0), at(3.0, 3.0, 0.0)).unwrap();
        assert!((near - 45.0).abs() < 0.1 && near < WIDE);
        // A wide pair whose targets could have moved two blocks each, three blocks away: the
        // angle left is under 90.
        let lagged = apart(eye, at(3.0, 1.0, 2.0), at(-3.0, 1.0, 2.0)).unwrap();
        assert!(lagged < WIDE, "{lagged}");
        // A target at the feet has no direction.
        assert_eq!(apart(eye, at(0.2, 0.0, 0.0), at(3.0, 0.0, 0.0)), None);

        let mut c = Context::default();
        let mut hints = Vec::new();
        let (front, back) = (Some(at(3.0, 0.0, 0.5)), Some(at(-3.0, 0.0, 0.5)));
        // A client that never ended a tick: its "tick" is any length.
        c.attack(7, front, eye, 1, &mut hints);
        assert_eq!(
            c.widen(Foul::TwoTargets(7, 8), back, eye, 1),
            Foul::TwoTargets(7, 8)
        );
        c.tick_end(None, [None; 2], false, 1, &mut hints);
        c.attack(7, front, eye, 2, &mut hints);
        let wide = c.widen(Foul::TwoTargets(7, 8), back, eye, 2);
        assert!(
            matches!(wide, Foul::WideTargets(7, 8, a) if a > 150.0),
            "{wide:?}"
        );
        assert_eq!(
            c.widen(Foul::TwoTargets(7, 8), front, eye, 2),
            Foul::TwoTargets(7, 8)
        );
        assert_eq!(
            c.widen(Foul::TwoTargets(7, 8), None, eye, 2),
            Foul::TwoTargets(7, 8)
        );
        // Its tick ends stopped a while ago.
        assert_eq!(
            c.widen(Foul::TwoTargets(7, 8), back, eye, 2 + ENDING + 1),
            Foul::TwoTargets(7, 8)
        );
        assert_eq!(Foul::WideTargets(7, 8, 170.0).weight(), 5.0);
    }

    /// One target a tick, swapped each tick to one behind the player, logs; a fight that turns
    /// from one target to another now and then doesn't.
    #[test]
    fn swapping_to_targets_behind_each_tick_logs() {
        let eye = [0.0, 1.62, 0.0];
        let at = |x: f64| {
            Some(Seen {
                at: [x, 1.6, 0.5],
                slack: 0.3,
            })
        };
        let swaps = |every: u64| {
            let (mut c, mut hints) = (Context::default(), Vec::new());
            for tick in 0..200u64 {
                if tick % every == 0 {
                    let (id, x) = if (tick / every).is_multiple_of(2) {
                        (7, 3.0)
                    } else {
                        (8, -3.0)
                    };
                    c.attack(id, at(x), eye, tick, &mut hints);
                }
                c.tick_end(None, [None; 2], false, tick, &mut hints);
            }
            hints.iter().filter(|h| matches!(h, Hint::Swap(_))).count()
        };
        assert!(swaps(1) > 0);
        // A turn of half a second or more between the two.
        assert_eq!(swaps(10), 0);
        assert_eq!(swaps(2), 0);
    }

    /// An attack in a state is hinted only once the client answered a ping sent after the state
    /// began, two of its ticks before, and the state outlasted the attack into the server's next
    /// tick.
    #[test]
    fn an_attack_in_a_state_logs_once_the_client_had_it() {
        let mut hints = Vec::new();
        let container = |which| [Some(which), None];
        // The container opens on server tick 10; the client answers for tick 10 at once.
        let mut c = Context::default();
        c.tick_end(Some(9), container(1), false, 10, &mut hints);
        c.attacked_in(false, 10, &mut hints);
        // Its answer for tick 11 comes next, then two more of its ticks end.
        for now in 11..14 {
            c.tick_end(Some(now), container(1), false, now, &mut hints);
        }
        assert!(hints.is_empty());
        c.attacked_in(false, 14, &mut hints);
        // Heard in the same server tick: the state is judged on the next.
        c.tick_end(Some(14), container(1), false, 14, &mut hints);
        assert!(hints.is_empty());
        c.tick_end(Some(15), container(1), false, 15, &mut hints);
        assert_eq!(hints, vec![Hint::Container]);
        // An attack whose container the game closes (a close packet before it in the batch).
        hints.clear();
        c.attacked_in(false, 16, &mut hints);
        c.tick_end(Some(16), [None; 2], false, 17, &mut hints);
        assert!(hints.is_empty());
        // Another container opened meanwhile isn't the one of the attack.
        c.tick_end(Some(17), container(2), false, 18, &mut hints);
        for now in 19..23 {
            c.tick_end(Some(now), container(2), false, now, &mut hints);
        }
        c.attacked_in(false, 23, &mut hints);
        c.tick_end(Some(23), container(3), false, 24, &mut hints);
        assert!(hints.is_empty());
        // A lagging client that hasn't answered since: never.
        let mut c = Context::default();
        for now in 10..40 {
            c.tick_end(Some(9), [None, Some(0)], false, now, &mut hints);
            c.attacked_in(false, now, &mut hints);
        }
        assert!(hints.is_empty());
    }

    /// An attack with an item in use is hinted from the use's second tick on, and not once the
    /// client let go.
    #[test]
    fn an_attack_with_an_item_in_use_logs_from_its_second_tick() {
        let mut hints = Vec::new();
        let mut c = Context::default();
        c.tick_end(None, [None; 2], false, 1, &mut hints);
        // The use comes in the tick being heard: its own attack comes first.
        c.attacked_in(true, 1, &mut hints);
        c.tick_end(None, [None; 2], true, 2, &mut hints);
        c.attacked_in(true, 2, &mut hints);
        assert!(hints.is_empty());
        c.tick_end(None, [None; 2], true, 3, &mut hints);
        c.attacked_in(true, 3, &mut hints);
        assert_eq!(hints, vec![Hint::Using]);
        hints.clear();
        c.attacked_in(false, 3, &mut hints);
        c.tick_end(None, [None; 2], false, 4, &mut hints);
        c.attacked_in(false, 4, &mut hints);
        assert!(hints.is_empty());
    }

    #[test]
    fn a_fall_only_the_client_made_is_a_fake_crit() {
        let t = |replay_ground, said_air, client_dy, offset| Replayed {
            replay_ground,
            said_air,
            client_dy,
            offset,
            jump: false,
        };
        let stand = t(true, false, 0.0, 0.0);
        // A hop of a hundredth of a block said off the ground, while the replay stood, and down.
        assert!(fake_crit(&[
            stand,
            t(true, true, 0.01, 0.01),
            t(true, true, -0.01, 0.0)
        ]));
        // A hop of 0.2: the replay falls back with it from where the client said it was.
        assert!(fake_crit(&[
            stand,
            t(true, true, 0.2, 0.2),
            t(false, true, -0.2, 0.12)
        ]));
        // A real jump: the replay jumped too, and the client comes down from it.
        let mut jump = vec![stand, t(false, true, 0.42, 0.0)];
        for dy in [0.33, 0.25, 0.17, 0.09, 0.01, -0.07, -0.15] {
            jump.push(t(false, true, dy, 0.0));
        }
        assert!(!fake_crit(&jump));
        // A jump the replay didn't make (its jump delay unknown): the key was held.
        assert!(!fake_crit(&[
            stand,
            Replayed {
                jump: true,
                ..t(true, true, 0.42, 0.42)
            },
            t(false, true, -0.1, 0.1)
        ]));
        // Walking off an edge the replay stands on a little longer: no take-off up.
        assert!(!fake_crit(&[
            stand,
            t(true, true, -0.078, 0.078),
            t(false, true, -0.155, 0.08)
        ]));
        // Said on the ground, or going up, at the attack: no crit.
        assert!(!fake_crit(&[stand, t(true, true, 0.01, 0.01), stand]));
        assert!(!fake_crit(&[stand, t(true, true, 0.01, 0.01)]));
        // A hop far off the replay (lost to a lag), or longer than any jump, or whose take-off
        // the replay no longer keeps: not judged.
        assert!(!fake_crit(&[
            stand,
            t(true, true, 0.42, 0.9),
            t(false, true, -0.1, 0.0)
        ]));
        let mut long = vec![stand, t(true, true, 0.01, 0.01)];
        long.extend([t(false, true, 0.0, 0.0); HOP_TICKS]);
        long.push(t(false, true, -0.01, 0.0));
        assert!(!fake_crit(&long));
        assert!(!fake_crit(&[
            t(true, true, 0.01, 0.01),
            t(true, true, -0.01, 0.0)
        ]));

        // Judged once the replay plays the attack's tick; waits no longer than it may.
        let mut c = Context::default();
        let mut hints = Vec::new();
        let hop = |n: u64| match n {
            4 => Some(stand),
            5 => Some(t(true, true, 0.0625, 0.0625)),
            6 => Some(t(true, true, -0.0625, 0.0)),
            _ => None,
        };
        c.falling_attack(6);
        c.judge_crits(5, 6, hop, &mut hints);
        assert!(hints.is_empty(), "the replay hasn't played tick 6");
        c.judge_crits(6, 6, hop, &mut hints);
        assert_eq!(hints, vec![Hint::FakeCrit]);
        // An attack the replay never plays is dropped after a while.
        c.falling_attack(7);
        c.judge_crits(6, 300, hop, &mut hints);
        assert_eq!((c.crits.len(), hints.len()), (0, 1));
        // A record made anew drops what waited for the old one.
        c.falling_attack(500);
        c.judge_crits(3, 4, hop, &mut hints);
        assert_eq!((c.crits.len(), hints.len()), (0, 1));
    }

    #[test]
    fn hints_write_a_line_each_five_seconds_and_count_every_one() {
        let mut c = Context::default();
        assert!(c.hinted(Hint::Using, 10));
        assert!(!c.hinted(Hint::Using, 50));
        assert!(c.hinted(Hint::Sleeping, 50));
        assert!(c.hinted(Hint::Using, 110));
        assert_eq!(c.hints(Hint::Using), 3);
    }
}
