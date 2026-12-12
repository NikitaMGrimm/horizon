//! Reach, wall and aim for a guest's attack (`horizon_client::lan::combat_geometry`): the boxes of
//! the players and the mobs near them, recorded each server tick, and an attack judged from the
//! server's own eyes and blocks before handleAttack.
use super::*;
use horizon_anticheat::combat_geometry::{self as geo, Cell, Hitbox};
use horizon_client::lan::combat_geometry::Attack;

fn hitbox(b: &Aabb) -> Hitbox {
    let (lo, hi) = (b.min_position(), b.max_position());
    Hitbox::new([lo.x, lo.y, lo.z], [hi.x, hi.y, hi.z])
}

fn column(x: f64, z: f64) -> (i32, i32) {
    ((x.floor() as i32) >> 4, (z.floor() as i32) >> 4)
}

/// A shape that fills its block: the client's pick stops at it whatever part it aims at.
fn full_block(shape: &horizon_core::geometry::VoxelShape) -> bool {
    shape.is_block()
        || matches!(shape.boxes(), [b] if {
            let (lo, hi) = (b.min_position(), b.max_position());
            [lo.x, lo.y, lo.z] == [0.0; 3] && [hi.x, hi.y, hi.z] == [1.0; 3]
        })
}

impl Game<'_> {
    /// The end of a server tick, before its ping: the boxes of the players here and of the mobs in
    /// the columns around them, for the attacks to come.
    pub(in crate::game) fn lan_record_hitboxes(&mut self) {
        let Some(host) = self.lan.as_ref() else {
            return;
        };
        let hub = &host.hub;
        if !hub.geometry_runs() {
            return;
        }
        let players: Vec<(i32, Hitbox)> = hub
            .guests
            .iter()
            .filter(|g| g.placed && !g.dead && hub.here(g))
            .map(|g| (g.entity_id, hitbox(&g.bounds())))
            .collect();
        if players.is_empty() {
            return;
        }
        let mut near = std::collections::HashSet::new();
        for (_, b) in &players {
            let (cx, cz) = column(b.min[0], b.min[2]);
            for dx in -1..=1 {
                for dz in -1..=1 {
                    near.insert((cx + dx, cz + dz));
                }
            }
        }
        let mobs: Vec<(i32, Hitbox)> = self
            .mobs
            .iter()
            .filter(|m| near.contains(&column(m.position.x, m.position.z)))
            .map(|m| (m.id as i32, hitbox(&m.bounds())))
            .collect();
        if let Some(host) = self.lan.as_mut() {
            host.hub.geometry_record(players.into_iter().chain(mobs));
        }
    }

    /// Before handleAttack: reach, wall and aim for guest `conn`'s attack on entity `id`. True when
    /// the anticheat drops the attack.
    pub(super) fn combat_geometry_drops(&mut self, conn: u32, gi: usize, id: i32) -> bool {
        let Some(host) = self.lan.as_mut() else {
            return false;
        };
        if !host.hub.geometry_runs() {
            return false;
        }
        let Some(window) = host.hub.geometry_window(conn, id) else {
            return false;
        };
        let g = &host.hub.guests[gi];
        // Nothing the client picked from: the game refuses the attack anyway, or the server hasn't
        // the client's position (a teleport not yet accepted).
        let judged = g.placed
            && !g.dead
            && !g.spectator()
            && g.client_loaded()
            && g.awaiting_teleport.is_none()
            && host.hub.here(g)
            && g.entity_id != id;
        let boxes = if judged {
            host.hub.geometry_boxes(id, window)
        } else {
            Vec::new()
        };
        if boxes.is_empty() {
            host.hub.geometry_forget(conn, id);
            return false;
        }
        let heights = geo::eye_heights(g.eye_height());
        // A passenger's client shows its vehicle as the server sent it, a few ticks late.
        let ridden = if g.vehicle.is_some() {
            host.hub.geometry_boxes(g.entity_id, window)
        } else {
            Vec::new()
        };
        let d = g.dimensions();
        let (half, height) = (f64::from(d.width) / 2.0, f64::from(d.height));
        let eyes = geo::eyes(g.position, &heights, &ridden, half, height);
        let since = window.0;
        let (world, collision) = (&self.world, &self.collision);
        let hub = &host.hub;
        let sight = geo::sight(&eyes, &boxes, &mut |c: [i32; 3]| {
            if !world.loaded(c[0], c[2]) {
                return Cell::Open;
            }
            let state = world.block(c[0], c[1], c[2]);
            match collision.cached_shapes().cached_shape(state) {
                Ok(Some(shape)) if full_block(shape) => {
                    if hub.geometry_changed_since(c, since) {
                        Cell::Changed
                    } else {
                        Cell::Solid
                    }
                }
                _ => Cell::Open,
            }
        });
        let Ok(range) = self.as_guest_at(gi, conn, |g| {
            let stack = g.held().cloned();
            let default = g.interaction_range("minecraft:entity_interaction_range", 3.0, 5.0);
            let range = g.stack_attack_range(stack.as_ref(), true, g.creative, default);
            f64::from(range.max + range.hitbox_margin)
        }) else {
            if let Some(host) = self.lan.as_mut() {
                host.hub.geometry_forget(conn, id);
            }
            return false;
        };
        let attack = Attack {
            target: id,
            range,
            eyes,
            boxes,
            sight,
        };
        let Some(host) = self.lan.as_mut() else {
            return false;
        };
        let (dropped, events) = host.hub.anticheat_geometry(conn, attack);
        for event in events {
            self.lan_log_event(event);
        }
        dropped
    }
}

#[cfg(test)]
#[path = "tests/combat_geometry_tests.rs"]
mod combat_geometry_tests;
