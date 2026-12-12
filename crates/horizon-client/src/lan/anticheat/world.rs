//! The `dig`, `place`, `fast_use` and `inventory` checks on the hub (docs/anticheat.md). The rules
//! are `horizon_anticheat::world`'s and `::inventory`'s; here they read the packets in the order the
//! client sent them, where the guest's position and look are the ones its client had for each, and
//! the server's blocks as the last tick left them.
use super::super::hub::{HostEvent, Hub, TickCtx};
use horizon_anticheat::world::{self, Hit, Look};
use horizon_anticheat::{Check, inventory};
use horizon_protocol::packets::play;
use std::collections::HashMap;

/// How long, in hub ticks, a block the server changed may still be missing from a client (5 s: a
/// slow connection's lag, with room for a burst).
const UNSEEN: u64 = 100;

/// Kinds of log-only lines, each written at most once a second per player.
const LOG_REACH: usize = 0;
const LOG_WALL: usize = 1;
const LOG_FACE: usize = 2;
const LOG_LOOK: usize = 3;
const LOG_FAST: usize = 4;
/// With `place`'s offset of 5, slot 10.
const LOG_AIR: usize = 5;
const LOG_TOTEM: usize = 15;

/// Blocks the server changed lately, for the sight check: a client may not have them yet.
#[derive(Default)]
pub struct Recent {
    blocks: HashMap<[i32; 3], u64>,
    /// When the map was last cut back.
    pruned: u64,
}

impl Recent {
    fn changed(&self, pos: [i32; 3], now: u64) -> bool {
        self.blocks
            .get(&pos)
            .is_some_and(|&t| now.saturating_sub(t) < UNSEEN)
    }
}

/// The unit vector of a block face, as `Direction`'s 3D data values number them.
fn face(direction: i32) -> Option<[i32; 3]> {
    Some(match direction {
        0 => [0, -1, 0],
        1 => [0, 1, 0],
        2 => [0, 0, -1],
        3 => [0, 0, 1],
        4 => [-1, 0, 0],
        5 => [1, 0, 0],
        _ => return None,
    })
}

/// Checks that act in place of a setback: the action is dropped, the player stays where it is.
pub(super) fn acts_in_place(check: Check) -> bool {
    matches!(
        check,
        Check::Dig | Check::Place | Check::FastUse | Check::Inventory
    )
}

/// Whether `shape` fills its cell: `Shapes.block()`, or a single box from corner to corner.
fn full_cube(shape: &horizon_core::geometry::VoxelShape) -> bool {
    use horizon_core::geometry::Vec3;
    shape.is_block()
        || shape.boxes().len() == 1
            && shape.bounds().is_some_and(|b| {
                b.min_position() == Vec3::new(0.0, 0.0, 0.0)
                    && b.max_position() == Vec3::new(1.0, 1.0, 1.0)
            })
}

fn block_text(p: [i32; 3]) -> String {
    format!("{} {} {}", p[0], p[1], p[2])
}

impl Hub {
    /// The blocks this tick changed, as they go out to the players.
    pub(in crate::lan) fn anticheat_blocks_changed(&mut self, changes: &[(i32, i32, i32)]) {
        let now = self.ticks;
        let Some(ac) = self.anticheat.as_deref_mut() else {
            return;
        };
        if !(ac.config.runs(Check::Dig) || ac.config.runs(Check::Place)) {
            return;
        }
        let recent = &mut ac.world;
        if now >= recent.pruned + UNSEEN {
            recent
                .blocks
                .retain(|_, &mut t| now.saturating_sub(t) < UNSEEN);
            recent.pruned = now;
        }
        // A flood of changes (a big redstone build) keeps the newest: older ones are past UNSEEN
        // sooner than the map fills again.
        if recent.blocks.len() > 1 << 18 {
            recent.blocks.clear();
        }
        for &(x, y, z) in changes {
            recent.blocks.insert([x, y, z], now);
        }
    }

    /// Whether guest `i`'s block actions are judged for where they came from: not while it rides
    /// (its eyes are the seat's) or a teleport waits for its client (its actions are from before
    /// it), nor for creative players and spectators.
    fn world_judged(&self, i: usize) -> bool {
        let g = &self.guests[i];
        !g.creative() && !g.spectator() && g.vehicle.is_none() && g.awaiting_teleport.is_none()
    }

    fn world_runs(&self, check: Check) -> bool {
        self.anticheat
            .as_deref()
            .is_some_and(|ac| ac.config.runs(check))
    }

    /// A log-only line for guest `i` (`kind` paced to one a second).
    fn world_log(&mut self, i: usize, check: Check, kind: usize, detail: &str) {
        if !self.guests[i].left_reason.is_empty() {
            return;
        }
        if !self.guests.update(i, |g| {
            g.anticheat
                .world
                .may_log(kind + 5 * usize::from(check == Check::Place))
        }) {
            return;
        }
        let name = self.guests[i].name.clone();
        if let Some(ac) = self.anticheat.as_deref_mut() {
            ac.write_log(&format!(
                "{name} near {} (log only): {detail}",
                check.name()
            ));
        }
    }

    /// The server changed block `pos` lately: a client may not have it yet.
    fn anticheat_changed_lately(&self, pos: [i32; 3]) -> bool {
        self.anticheat
            .as_deref()
            .is_some_and(|ac| ac.world.changed(pos, self.ticks))
    }

    /// The fewest solid blocks between guest `i`'s eyes and `points` of block `target`, by the
    /// server's blocks as the last tick left them: a block the guest broke or used lately, one the
    /// server changed lately, and one in a chunk the server doesn't have are left out, as its client
    /// may not have them as the server does. None: not judged.
    fn world_walls(
        &self,
        i: usize,
        ctx: &TickCtx,
        target: [i32; 3],
        points: impl Iterator<Item = [f64; 3]> + Clone,
    ) -> Option<u32> {
        let binding = ctx.collision?;
        let ac = self.anticheat.as_deref()?;
        let g = &self.guests[i];
        let now = self.ticks;
        let registry = binding.registry();
        let solid = |c: [i32; 3]| {
            if g.anticheat.world.owns(c)
                || ac.world.changed(c, now)
                || !ctx.world.loaded(c[0], c[2])
            {
                return false;
            }
            let state = ctx.world.block(c[0], c[1], c[2]);
            // A barrier's outline is empty to a player not holding one: a pick goes through it.
            binding
                .cached_shapes()
                .cached_shape(state)
                .ok()
                .flatten()
                .is_some_and(full_cube)
                && registry
                    .state(state)
                    .is_none_or(|s| s.name != "minecraft:barrier")
        };
        Some(world::fewest_walls(
            g.position,
            g.eye_height(),
            points,
            target,
            solid,
        ))
    }

    /// How far past its block interaction range block `pos` is from guest `i`'s best eye.
    fn world_reach_over(&mut self, i: usize, pos: [i32; 3]) -> f64 {
        self.guests.update(i, |g| {
            let otherwise = if g.creative() { 5.0 } else { 4.5 };
            let range = g
                .motion
                .as_mut()
                .and_then(|m| m.attribute("minecraft:block_interaction_range").ok())
                .unwrap_or(otherwise);
            world::reach_over(g.position, g.eye_height(), pos, range)
        })
    }

    /// Reach, then the sight of `points` of `pos` (when `points` is given), for `check`: a blatant
    /// miss flags, a near one logs. Returns whether the action is dropped.
    fn world_where(
        &mut self,
        i: usize,
        check: Check,
        pos: [i32; 3],
        sight: Option<(&TickCtx, Vec<[f64; 3]>)>,
        events: &mut Vec<HostEvent>,
    ) -> bool {
        let verb = if check == Check::Dig { "dug" } else { "used" };
        let mut dropped = false;
        let over = self.world_reach_over(i, pos);
        if over > 1.0 {
            let detail = format!(
                "{verb} block {} {over:.2} blocks out of reach",
                block_text(pos)
            );
            dropped |= self.flag(i, check, 1.0, &detail, events);
        } else if over > 0.5 {
            let detail = format!(
                "{verb} block {} {over:.2} blocks out of reach",
                block_text(pos)
            );
            self.world_log(i, check, LOG_REACH, &detail);
        }
        if let Some((ctx, points)) = sight
            && let Some(walls) = self.world_walls(i, ctx, pos, points.into_iter())
            && walls > 0
        {
            let detail = format!(
                "{verb} block {} behind {walls} solid blocks",
                block_text(pos)
            );
            if walls >= 2 {
                dropped |= self.flag(i, check, 1.0, &detail, events);
            } else {
                self.world_log(i, check, LOG_WALL, &detail);
            }
        }
        dropped
    }

    /// ServerboundPlayerActionPacket from guest `i`, heard: `dig`'s rules for where it came from.
    /// Returns whether the action is dropped (acknowledged here, its block sent back).
    pub(in crate::lan) fn anticheat_dig_action(
        &mut self,
        i: usize,
        p: &play::PlayerAction,
        ctx: &TickCtx,
        events: &mut Vec<HostEvent>,
    ) -> bool {
        // START, CHANGE and STOP name the tick's pick; ABORT names the dig it ends.
        if !matches!(p.action, 0 | 1 | 3) || !self.world_runs(Check::Dig) {
            return false;
        }
        let g = &self.guests[i];
        if g.creative() || g.spectator() {
            return false;
        }
        let (pos, now) = (p.pos, self.ticks);
        let other = self.guests.update(i, |g| {
            g.anticheat.world.own_change(pos, now);
            let first = g.anticheat.world.targets.first();
            g.anticheat.world.targets.target(pos).zip(first)
        });
        let mut dropped = false;
        if let Some((n, first)) = other {
            let detail = format!(
                "dug block {} after block {} in one client tick ({n} other blocks)",
                block_text(pos),
                block_text(first)
            );
            dropped |= self.flag(i, Check::Dig, 1.0, &detail, events);
        }
        if !dropped && self.world_judged(i) {
            let sight = (p.action == 0).then(|| (ctx, world::block_points(pos).collect()));
            dropped |= self.world_where(i, Check::Dig, pos, sight, events);
        }
        if !dropped && self.world_judged(i) {
            let g = &self.guests[i];
            let look = Look {
                feet: g.position,
                eye: g.eye_height(),
                hit: Hit::Block(pos),
                place: false,
            };
            self.guests.update(i, |g| {
                if g.anticheat.world.looks.len() < 16 {
                    g.anticheat.world.looks.push(look);
                }
            });
        }
        if dropped && self.guests[i].left_reason.is_empty() {
            let conn = self.guests[i].conn;
            self.ack(conn, p.sequence);
            self.send_block_correction(conn, &*ctx.world, pos);
        }
        dropped
    }

    /// ServerboundUseItemOnPacket from guest `i`, heard: `place`'s rules. Returns whether the use is
    /// dropped (acknowledged here, its blocks sent back).
    pub(in crate::lan) fn anticheat_use_on(
        &mut self,
        i: usize,
        p: &play::UseItemOn,
        ctx: &TickCtx,
        events: &mut Vec<HostEvent>,
    ) -> bool {
        if self.anticheat.is_none() {
            return false;
        }
        self.guests.update(i, |g| g.anticheat.world.used());
        let Some(normal) = face(p.face) else {
            return false;
        };
        if !self.world_runs(Check::Place) {
            return false;
        }
        let g = &self.guests[i];
        if g.creative() || g.spectator() {
            return false;
        }
        let (pos, now) = (p.pos, self.ticks);
        let beside = std::array::from_fn(|k| pos[k] + normal[k]);
        // Vanilla's pick hits only a block with an outline, so a use on air is one on a block its
        // client has and the server doesn't: one it placed or broke lately (a refused placement's
        // ghost), one the server changed lately, or an older ghost (the ground claims' repair tells
        // the client of those), so it only logs.
        let on_air = ctx.world.loaded(pos[0], pos[2])
            && self
                .encoder
                .is_air(ctx.world.block(pos[0], pos[1], pos[2]).0)
            && !self.guests[i].anticheat.world.owns(pos)
            && !self.anticheat_changed_lately(pos);
        let other = self.guests.update(i, |g| {
            g.anticheat.world.own_change(pos, now);
            g.anticheat.world.own_change(beside, now);
            let first = g.anticheat.world.targets.first();
            g.anticheat.world.targets.target(pos).zip(first)
        });
        let mut dropped = false;
        if on_air && self.world_judged(i) {
            let detail = format!("used block {}, which is air", block_text(pos));
            self.world_log(i, Check::Place, LOG_AIR, &detail);
        }
        if let Some((n, first)) = other {
            let detail = format!(
                "used block {} after block {} in one client tick ({n} other blocks)",
                block_text(pos),
                block_text(first)
            );
            dropped |= self.flag(i, Check::Place, 1.0, &detail, events);
        }
        // A pick from inside a block hits it from within: no face, no sight.
        let hit: [f64; 3] = std::array::from_fn(|k| f64::from(pos[k]) + f64::from(p.cursor[k]));
        let judged = self.world_judged(i) && !p.inside && hit.iter().all(|v| v.is_finite());
        if !dropped && judged {
            dropped |= self.world_where(i, Check::Place, pos, Some((ctx, vec![hit])), events);
        }
        if !dropped && judged {
            let g = &self.guests[i];
            let behind = world::face_behind(g.position, g.eye_height(), hit, normal);
            let detail = format!(
                "used face {} of block {} from {behind:.2} blocks behind it",
                p.face,
                block_text(pos)
            );
            if behind > 0.25 {
                dropped |= self.flag(i, Check::Place, 1.0, &detail, events);
            } else if behind > 0.01 {
                self.world_log(i, Check::Place, LOG_FACE, &detail);
            }
        }
        if !dropped && judged {
            let g = &self.guests[i];
            let look = Look {
                feet: g.position,
                eye: g.eye_height(),
                hit: Hit::Point(hit),
                place: true,
            };
            self.guests.update(i, |g| {
                if g.anticheat.world.looks.len() < 16 {
                    g.anticheat.world.looks.push(look);
                }
            });
        }
        if dropped && self.guests[i].left_reason.is_empty() {
            let conn = self.guests[i].conn;
            self.ack(conn, p.sequence);
            self.send_block_correction(conn, &*ctx.world, pos);
            self.send_block_correction(conn, &*ctx.world, beside);
        }
        dropped
    }

    /// ServerboundUseItemPacket from guest `i`: a use, for `fast_use`.
    pub(in crate::lan) fn anticheat_use(&mut self, i: usize) {
        if self.anticheat.is_some() {
            self.guests.update(i, |g| g.anticheat.world.used());
        }
    }

    /// ServerboundContainerClosePacket from guest `i`: `inventory`.
    pub(in crate::lan) fn anticheat_close(&mut self, i: usize, events: &mut Vec<HostEvent>) {
        let Some(ac) = self.anticheat.as_deref() else {
            return;
        };
        if !ac.config.runs(Check::Inventory) || self.guests[i].spectator() {
            return;
        }
        let foul = self.guests.update(i, |g| {
            let input = g.input;
            g.anticheat.clicks.close(input)
        });
        if let Some(inventory::Foul::WhileMoving(apart)) = foul {
            let detail = format!(
                "closed a window while moving, {apart} client ticks after a click made moving"
            );
            self.flag(i, Check::Inventory, 1.0, &detail, events);
        }
    }

    /// ServerboundContainerClickPacket from guest `i`: `inventory`.
    pub(in crate::lan) fn anticheat_click(&mut self, i: usize, events: &mut Vec<HostEvent>) {
        let Some(ac) = self.anticheat.as_deref() else {
            return;
        };
        if !ac.config.runs(Check::Inventory) || self.guests[i].spectator() {
            return;
        }
        let burst = ac.config.inventory.burst;
        let foul = self.guests.update(i, |g| {
            let input = g.input;
            g.anticheat.clicks.click(input, burst)
        });
        let detail = match foul {
            Some(inventory::Foul::WhileMoving(apart)) => format!(
                "clicked a slot while moving, {apart} client ticks after a click made moving"
            ),
            Some(inventory::Foul::Burst(n)) => format!("clicked {n} times in one client tick"),
            None => return,
        };
        self.flag(i, Check::Inventory, 1.0, &detail, events);
    }

    /// The game handled a ServerboundContainerClickPacket from `conn`.
    pub fn anticheat_game_click(&mut self, conn: u32) {
        if let Some(i) = self.guests.iter().position(|g| g.conn == conn) {
            self.guests.update(i, |g| g.anticheat.totem.clicked());
        }
    }

    /// A totem of undying saved guest `i` (`LivingEntity.checkTotemDeathProtection`).
    pub fn anticheat_totem_popped(&mut self, i: usize) {
        self.guests.update(i, |g| {
            let tick = g.anticheat.world.game_ticks;
            g.anticheat.totem.popped(tick);
        });
    }

    /// The game handled guest `i`'s client tick end: a totem a click put in its offhand right after
    /// one was used up is logged.
    pub(in crate::lan) fn anticheat_totem_tick(&mut self, i: usize) {
        let Some(ac) = self.anticheat.as_deref() else {
            return;
        };
        let window = if ac.config.runs(Check::Inventory) {
            u64::from(ac.config.inventory.totem_ticks)
        } else {
            0
        };
        let since = self.guests.update(i, |g| {
            let holds = g
                .offhand
                .as_ref()
                .is_some_and(|s| &*s.item == "minecraft:totem_of_undying");
            let tick = g.anticheat.world.game_ticks;
            g.anticheat.totem.tick_end(tick, holds, window)
        });
        if let Some(since) = since {
            let detail = format!(
                "clicked a totem into the offhand {since} client ticks after one was used up"
            );
            self.world_log(i, Check::Inventory, LOG_TOTEM, &detail);
        }
    }

    /// ServerboundClientTickEndPacket from guest `i`, heard: the tick's picks are judged against the
    /// look the client sent with the tick, its uses counted, and the next tick starts.
    pub(super) fn anticheat_world_tick_end(&mut self, i: usize, events: &mut Vec<HostEvent>) {
        let Some(ac) = self.anticheat.as_deref() else {
            return;
        };
        let streak = if ac.config.runs(Check::FastUse) {
            ac.config.fast_use.streak
        } else {
            0
        };
        let (looks, streak, look) = self.guests.update(i, |g| {
            let input = g.input;
            g.anticheat.clicks.tick_end(input);
            let streak = g.anticheat.world.tick_end(streak);
            let looks = std::mem::take(&mut g.anticheat.world.looks);
            (looks, streak, world::view_vector(g.yaw, g.pitch))
        });
        if let Some(n) = streak {
            let detail = format!("used an item in each of {n} client ticks in a row");
            self.flag(i, Check::FastUse, 1.0, &detail, events);
        }
        // A teleport the client hadn't heard turned it, and a rider's look is its seat's.
        if looks.is_empty() || !self.world_judged(i) {
            return;
        }
        for l in looks {
            let check = if l.place { Check::Place } else { Check::Dig };
            if !self.world_runs(check) {
                continue;
            }
            let miss = world::look_miss(l.feet, l.eye, look, l.hit);
            if miss <= 0.2 {
                continue;
            }
            let (what, at) = match l.hit {
                Hit::Point(p) => ("point", format!("{:.2} {:.2} {:.2}", p[0], p[1], p[2])),
                Hit::Block(b) => ("block", block_text(b)),
            };
            let detail = format!("picked {what} {at} {miss:.2} blocks off its look");
            if miss > 0.75 {
                self.flag(i, check, 1.0, &detail, events);
            } else {
                self.world_log(i, check, LOG_LOOK, &detail);
            }
        }
    }

    /// The game started guest `conn`'s dig of `pos` (a START it accepted, not broken at once), the
    /// best progress a tick the player has: `fast_break`'s clock starts.
    pub fn anticheat_dig_started(&mut self, conn: u32, pos: [i32; 3], best: f32) {
        if !self.world_runs(Check::Dig) {
            return;
        }
        let _ = self.update_guest(conn, |g| {
            let start = g.anticheat.world.game_ticks;
            g.anticheat.world.dig = Some(world::Dig { pos, start, best });
        });
    }

    /// Guest `conn`'s STOP of the dig of `pos`, the best progress a tick the player has now:
    /// `fast_break`. Returns the events of a flag and whether the break is refused (the block stays,
    /// and goes back to the client).
    pub fn anticheat_dig_stopped(
        &mut self,
        conn: u32,
        pos: [i32; 3],
        best: f32,
    ) -> (Vec<HostEvent>, bool) {
        let mut events = Vec::new();
        let Some(ac) = self.anticheat.as_deref() else {
            return (events, false);
        };
        if !ac.config.runs(Check::Dig) {
            return (events, false);
        }
        let (blatant, log) = (ac.config.dig.fast_break, ac.config.dig.fast_break_log);
        let streak = ac.config.dig.fast_break_streak;
        let Some(i) = self.guests.iter().position(|g| g.conn == conn) else {
            return (events, false);
        };
        let Some(dig) = self.guests.update(i, |g| {
            let dig = g.anticheat.world.dig.take();
            dig.filter(|d| d.pos == pos)
                .map(|d| (d, g.anticheat.world.game_ticks - d.start))
        }) else {
            return (events, false);
        };
        let (dig, ends) = dig;
        let g = &self.guests[i];
        if g.creative() || g.spectator() {
            return (events, false);
        }
        let done = world::dig_done(ends, dig.best.max(best));
        let fast = self.guests.update(i, |g| {
            let fast = &mut g.anticheat.world.fast_digs;
            *fast = if done < log { *fast + 1 } else { 0 };
            *fast
        });
        if done >= log {
            return (events, false);
        }
        let detail = format!(
            "broke block {} {:.0} % dug ({ends} client ticks at {:.4} a tick at best, {fast} in a row)",
            block_text(pos),
            done * 100.0,
            dig.best.max(best)
        );
        if done < blatant || (streak > 0 && fast >= streak) {
            let refused = self.flag(i, Check::Dig, 1.0, &detail, &mut events);
            return (events, refused);
        }
        self.world_log(i, Check::Dig, LOG_FAST, &detail);
        (events, false)
    }
}
