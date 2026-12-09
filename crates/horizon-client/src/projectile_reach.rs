//! The hit boxes a flying projectile can meet in one tick, out of every entity and player of the level.
//!
//! A projectile's tick tests the boxes it is handed along its path (`arrows::tick`, `Projectile::tick`): the
//! ones that touch its motion grown by at most a block and a half (`ProjectileUtil.computeMargin`, the
//! `inflate(1)` search box), and it looks up its owner and a shulker bullet's target by who they are. With
//! thousands of players in a level, handing every projectile every box made the pass players x projectiles.
//! [`TargetCells`] files the boxes once per pass in columns of [`CELL`] blocks; [`TargetCells::select`] gives a
//! projectile the boxes within its reach plus the ones it looks up by who, in the order of the full list, so
//! its tick finds the same hit, the same nearest one first and the same owner as with the full list.
use crate::fast_hash::FxHashMap;
use crate::mobs::Who;
use horizon_core::geometry::{Aabb, Vec3};

/// The width of a column of the index, in blocks.
pub const CELL: f64 = 16.0;
/// How far past its speed a projectile's tick may reach for a box: the search box grows by 1, the margin by up
/// to 0.3, the owner check by 1, and the speed itself changes by gravity, drag, acceleration or a current by
/// far less than a block in one tick. Kept generous: a box too many costs a test, a box too few a hit.
pub const REACH_SLACK: f64 = 8.0;
/// A box or reach over this many columns on a side is not filed or looked up by column (a giant box, a
/// projectile at an absurd speed): it is always handed, or every box is.
const MAX_SPAN: i64 = 64;

/// The boxes of one pass filed by column, by position in the list they were built from.
#[derive(Default)]
pub struct TargetCells {
    cells: FxHashMap<(i32, i32), Vec<u32>>,
    /// Boxes too wide (or not finite) to file: handed to every projectile.
    wide: Vec<u32>,
    by_who: FxHashMap<Who, Vec<u32>>,
    len: usize,
    scratch: Vec<u32>,
}

fn columns(min: f64, max: f64) -> Option<(i32, i32)> {
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    let (a, b) = ((min / CELL).floor() as i64, (max / CELL).floor() as i64);
    (b - a <= MAX_SPAN && a >= i64::from(i32::MIN) && b <= i64::from(i32::MAX))
        .then_some((a as i32, b as i32))
}

impl TargetCells {
    /// Files `boxes` (the list a pass hands its projectiles).
    pub fn new(boxes: &[(Who, Aabb)]) -> Self {
        let mut cells: FxHashMap<(i32, i32), Vec<u32>> = FxHashMap::default();
        let mut wide = Vec::new();
        let mut by_who: FxHashMap<Who, Vec<u32>> = FxHashMap::default();
        for (i, (who, b)) in boxes.iter().enumerate() {
            let i = i as u32;
            by_who.entry(*who).or_default().push(i);
            let (lo, hi) = (b.min_position(), b.max_position());
            match (columns(lo.x, hi.x), columns(lo.z, hi.z)) {
                (Some((x0, x1)), Some((z0, z1))) => {
                    for x in x0..=x1 {
                        for z in z0..=z1 {
                            cells.entry((x, z)).or_default().push(i);
                        }
                    }
                }
                _ => wide.push(i),
            }
        }
        Self {
            cells,
            wide,
            by_who,
            len: boxes.len(),
            scratch: Vec::new(),
        }
    }

    /// The box around `position` a projectile moving at `velocity` can reach for in one tick; None when it
    /// cannot be bounded (not finite).
    pub fn reach(position: Vec3, velocity: Vec3) -> Option<Aabb> {
        let r = velocity.length() * 2.0 + REACH_SLACK;
        (r.is_finite()
            && position.x.is_finite()
            && position.y.is_finite()
            && position.z.is_finite())
        .then(|| Aabb::new(position, position).inflate(Vec3::new(r, r, r)))
    }

    /// Puts into `out` (cleared first) the boxes of `boxes` (the list given to [`Self::new`]) that a
    /// projectile with this `reach` may meet, and every box of the `named` entities, in the order of
    /// `boxes`. Without a reach every box is handed.
    pub fn select(
        &mut self,
        boxes: &[(Who, Aabb)],
        reach: Option<Aabb>,
        named: &[Who],
        out: &mut Vec<(Who, Aabb)>,
    ) {
        out.clear();
        debug_assert_eq!(boxes.len(), self.len, "the list the cells were built from");
        let spans = reach.and_then(|r| {
            let (lo, hi) = (r.min_position(), r.max_position());
            Some((columns(lo.x, hi.x)?, columns(lo.z, hi.z)?))
        });
        let (Some(reach), Some(((x0, x1), (z0, z1)))) = (reach, spans) else {
            out.extend_from_slice(boxes);
            return;
        };
        let picked = &mut self.scratch;
        picked.clear();
        for x in x0..=x1 {
            for z in z0..=z1 {
                if let Some(cell) = self.cells.get(&(x, z)) {
                    picked.extend(
                        cell.iter()
                            .copied()
                            .filter(|&i| boxes[i as usize].1.intersects(reach)),
                    );
                }
            }
        }
        picked.extend_from_slice(&self.wide);
        for who in named {
            if let Some(found) = self.by_who.get(who) {
                picked.extend_from_slice(found);
            }
        }
        picked.sort_unstable();
        picked.dedup();
        out.extend(picked.iter().map(|&i| boxes[i as usize]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projectiles::{Hit, Projectile, ProjectileKind, ProjectileWorld};

    /// Open air over the given boxes.
    struct Open<'a>(&'a [(Who, Aabb)]);
    impl ProjectileWorld for Open<'_> {
        fn clip(&self, _: Vec3, _: Vec3) -> Option<(Vec3, [i32; 3], [i32; 3])> {
            None
        }
        fn in_water(&self, _: Aabb) -> bool {
            false
        }
        fn targets(&self) -> &[(Who, Aabb)] {
            self.0
        }
    }

    fn rng(seed: &mut u64) -> f64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 11) as f64 / (1u64 << 53) as f64
    }

    fn player_box(at: Vec3) -> Aabb {
        Aabb::new(
            Vec3::new(at.x - 0.3, at.y, at.z - 0.3),
            Vec3::new(at.x + 0.3, at.y + 1.8, at.z + 0.3),
        )
    }

    /// A crowd of players over 200 x 200 blocks, some of them packed at the centre.
    fn crowd(seed: &mut u64, n: usize) -> Vec<(Who, Aabb)> {
        (0..n)
            .map(|i| {
                let spread = if i % 3 == 0 { 6.0 } else { 200.0 };
                let at = Vec3::new(
                    (rng(seed) - 0.5) * spread,
                    60.0 + rng(seed) * 4.0,
                    (rng(seed) - 0.5) * spread,
                );
                (Who::Mob(1000 + i as u32), player_box(at))
            })
            .collect()
    }

    /// The selection holds every box the reach touches and every named one, in list order, and nothing twice.
    #[test]
    fn the_selection_is_every_box_in_reach_and_the_named_ones_in_order() {
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let boxes = crowd(&mut seed, 1500);
        let mut cells = TargetCells::new(&boxes);
        let mut out = Vec::new();
        for k in 0..300 {
            let at = Vec3::new(
                (rng(&mut seed) - 0.5) * 220.0,
                62.0,
                (rng(&mut seed) - 0.5) * 220.0,
            );
            let v = Vec3::new(
                rng(&mut seed) * 6.0 - 3.0,
                rng(&mut seed) - 0.5,
                rng(&mut seed) * 6.0 - 3.0,
            );
            let reach = TargetCells::reach(at, v);
            let named = [Who::Mob(1000 + (k * 7) % 1500)];
            cells.select(&boxes, reach, &named, &mut out);
            let want: Vec<(Who, Aabb)> = boxes
                .iter()
                .copied()
                .filter(|(who, b)| b.intersects(reach.unwrap()) || named.contains(who))
                .collect();
            assert_eq!(out, want, "projectile {k}");
        }
        // No reach: every box.
        cells.select(&boxes, None, &[], &mut out);
        assert_eq!(out, boxes);
        let far = TargetCells::reach(Vec3::new(0.0, 60.0, 0.0), Vec3::new(1.0e9, 0.0, 0.0));
        cells.select(&boxes, far, &[], &mut out);
        assert_eq!(out, boxes, "a reach too wide to look up hands every box");
    }

    /// An arrow, a snowball and a fireball flying through a crowd hit the same player at the same point,
    /// tick for tick, with the selected boxes as with all of them, and leave their owner at the same tick.
    #[test]
    fn projectiles_hit_the_same_with_the_selected_boxes() {
        let mut seed = 0x1234_5678_9abc_def1;
        let boxes = crowd(&mut seed, 1200);
        let mut cells = TargetCells::new(&boxes);
        let mut picked = Vec::new();
        let mut hits = 0;
        for k in 0..240 {
            let owner = boxes[(k * 13) % boxes.len()];
            let c = owner.1.center();
            let start = Vec3::new(c.x, owner.1.min_position().y + 1.5, c.z);
            let yaw = rng(&mut seed) * std::f64::consts::TAU;
            let speed = 0.5 + rng(&mut seed) * 2.5;
            let velocity = Vec3::new(
                yaw.cos() * speed,
                rng(&mut seed) * 0.4 - 0.1,
                yaw.sin() * speed,
            );
            let kind = match k % 3 {
                0 => ProjectileKind::Snowball,
                1 => ProjectileKind::SmallFireball,
                _ => ProjectileKind::EnderPearl,
            };
            let mut full = Projectile::new(kind, start, Some(owner.0));
            full.velocity = velocity;
            let mut fast = full.clone();
            for tick in 0..60 {
                let a = full.tick(&Open(&boxes));
                let reach = TargetCells::reach(fast.position, fast.velocity);
                let named: Vec<Who> = fast.collision_owner().into_iter().collect();
                cells.select(&boxes, reach, &named, &mut picked);
                let b = fast.tick(&Open(&picked));
                assert_eq!(a, b, "projectile {k} tick {tick}");
                assert_eq!(full.position, fast.position, "projectile {k} tick {tick}");
                assert_eq!(
                    full.left_owner, fast.left_owner,
                    "projectile {k} tick {tick}"
                );
                if a.1 != Hit::None || !a.0 {
                    hits += usize::from(a.1 != Hit::None);
                    break;
                }
            }
        }
        assert!(
            hits > 20,
            "the crowd is hit often enough to compare ({hits})"
        );
    }
}
