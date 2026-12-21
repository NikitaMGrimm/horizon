//! Only compact 3×3 tickets with natural spawning get this pass. Ordinary forced chunks and cage
//! spawners still use their own player checks.
use super::*;
use std::collections::HashSet;

type Chunk = (i32, i32);
const CAP: usize = 12;

fn square(c: Chunk) -> impl Iterator<Item = Chunk> {
    around(c, 1)
}

fn around((cx, cz): Chunk, r: i32) -> impl Iterator<Item = Chunk> {
    (-r..=r).flat_map(move |dx| (-r..=r).map(move |dz| (cx + dx, cz + dz)))
}

fn chunk(p: Vec3) -> Chunk {
    (p.x.floor() as i32 >> 4, p.z.floor() as i32 >> 4)
}

#[derive(Default)]
pub(super) struct Areas {
    remote: HashSet<Chunk>,
    parked: HashSet<Chunk>,
    slots: HashMap<Chunk, usize>,
}

impl Areas {
    fn new(
        centers: impl IntoIterator<Item = Chunk>,
        players: &[LevelPlayer],
        limit: usize,
    ) -> Self {
        let mut areas = Self::default();
        for center in centers {
            areas.slots.insert(center, limit.min(CAP));
            for c in square(center) {
                if !players.iter().any(|p| close_enough_for_spawning(p, c)) {
                    areas.remote.insert(c);
                }
            }
        }
        areas
    }

    // A mob walking into the loaded, non-ticking border cannot despawn
    // there. Reserve its slot until it leaves or resumes ticking. Never
    // start a pack there or give the border any extra simulation.
    fn include_border(&mut self, players: &[LevelPlayer], listed: impl Fn(Chunk) -> bool) {
        for &center in self.slots.keys() {
            for c in around(center, 2) {
                if !listed(c)
                    && !self.remote.contains(&c)
                    && !players.iter().any(|p| close_enough_for_spawning(p, c))
                {
                    self.parked.insert(c);
                }
            }
        }
    }

    pub(super) fn player_counted(&self, e: &Counted) -> bool {
        let c = (e.block[0] >> 4, e.block[2] >> 4);
        e.category != Category::Monster || !(self.remote.contains(&c) || self.parked.contains(&c))
    }

    // One column per loader on each eligible tick. Absolute coordinates
    // give a shared chunk only one turn, even with nine tickets over it.
    fn attempts(&self, turn: i64) -> Vec<Chunk> {
        let mut chunks: Vec<_> = self
            .remote
            .iter()
            .copied()
            .filter(|&(x, z)| {
                x.rem_euclid(3) + 3 * z.rem_euclid(3) == turn.rem_euclid(9) as i32
                    && self.fits((x, z), 1)
            })
            .collect();
        chunks.sort_unstable();
        chunks
    }

    fn fits(&self, c: Chunk, n: usize) -> bool {
        self.remote.contains(&c)
            && square(c)
                .filter_map(|center| self.slots.get(&center))
                .all(|&left| left >= n)
    }

    fn count(&mut self, c: Chunk, n: usize) {
        let parked = self.parked.contains(&c);
        let radius = if parked { 2 } else { 1 };
        for center in around(c, radius) {
            if parked && c.0.abs_diff(center.0).max(c.1.abs_diff(center.1)) != 2 {
                continue;
            }
            if let Some(left) = self.slots.get_mut(&center) {
                *left = left.saturating_sub(n);
            }
        }
    }
}

impl Game<'_> {
    pub(super) fn spawn_loader_monsters(&mut self, players: &[LevelPlayer]) -> Areas {
        let centers = &self.streaming.compact_forced;
        if centers.is_empty() || !self.is_dedicated_server() || !self.spawning_monsters() {
            return Areas::default();
        }
        let policy = self.spawn_policy(self.dim.key());
        let enabled = centers
            .iter()
            .filter_map(|(&c, t)| t.spawn_monsters.then_some(c));
        let mut areas = Areas::new(enabled, players, policy.limits.monster as usize);
        let levels = self.tickets.levels();
        areas.include_border(players, |(x, z)| levels.loaded_entity_ticking(x, z));
        let interval = i64::from(policy.ticks.of(Category::Monster));
        let tick = self.world.game_time;
        if areas.remote.is_empty()
            || !policy.flags.monsters
            || policy.limits.monster == 0
            || tick % interval != 0
        {
            return areas;
        }
        // During a region handoff no worker may use a partial census to
        // refill a loader. The ordinary pass still owns nearby chunks.
        for (&center, slots) in &mut areas.slots {
            if square(center).any(|c| {
                self.chunk_owned_elsewhere(c)
                    || !levels.entity_ticking(c.0, c.1)
                    || !super::super::ticking_chunk(&self.world, c.0, c.1)
            }) {
                *slots = 0;
            }
        }
        let counted = self.natural_counted();
        for e in &counted {
            if e.category == Category::Monster {
                areas.count((e.block[0] >> 4, e.block[2] >> 4), 1);
            }
        }
        let attempts = areas.attempts(tick / interval);
        if attempts.is_empty() {
            return areas;
        }
        let level = self.natural_level();
        let ready = |(x, z)| {
            level.can_spawn_in_chunk(x, z) && super::super::ticking_chunk(&self.world, x, z)
        };
        // Keep biome spawn charges. Local caps come from the tickets, so
        // there is no player or spawnable chunk contribution to the census.
        let mut state = self
            .natural_spawn_state(&level, 0, Vec::new(), SpawnBuffers::default(), &counted)
            .for_remote_monsters();
        let mut random = LevelRandom::for_level(LegacyRandom::new(
            self.level.seed ^ tick.wrapping_mul(0x517cc1b727220a95),
        ));
        let mut pending = Vec::new();
        for start in attempts {
            if !ready(start) || !areas.fits(start, 1) {
                continue;
            }
            // Pack members can walk into another chunk. Validate the final
            // destination and reserve all mounts/riders as one unit.
            let mut spawn = |l: &GameLevel, r: &SpawnRequest, rng: &mut LevelRandom| {
                let [x, y, z] = r.position;
                let c = chunk(Vec3::new(x, y, z));
                if !areas.fits(c, 1) || !ready(c) {
                    return None;
                }
                let before = l.spawned.borrow().len();
                let rides = l.rides.borrow().len();
                let boxes = l.pending.borrow().len();
                let ids = l.pending_ids.borrow().len();
                let group = l.group.borrow().clone();
                let result = l.finalize_spawned(r, &mut pending, rng)?;
                let n = 1 + l.spawned.borrow().len() - before;
                if !areas.fits(c, n)
                    || pending
                        .last()
                        .into_iter()
                        .chain(&l.spawned.borrow()[before..])
                        .any(|m| m.kind.category != "monster" || chunk(m.position) != c)
                {
                    pending.pop();
                    l.spawned.borrow_mut().truncate(before);
                    l.rides.borrow_mut().truncate(rides);
                    l.pending.borrow_mut().truncate(boxes);
                    l.pending_ids.borrow_mut().truncate(ids);
                    *l.group.borrow_mut() = group;
                    return None;
                }
                areas.count(c, n);
                l.pending.borrow_mut().push(result.bounds);
                Some(result)
            };
            spawn_selection::spawn_category_for_chunk(
                &level,
                &mut random,
                &mut state,
                Category::Monster,
                start,
                &mut spawn,
                &mut |_| {},
            );
        }
        let extras = std::mem::take(&mut *level.spawned.borrow_mut());
        let rides = std::mem::take(&mut *level.rides.borrow_mut());
        drop(level);
        if !pending.is_empty() {
            self.add_spawned(pending, extras, rides, false);
        }
        areas
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::{chunk::Chunk as Column, gamerules::Value, mobs::ai};
    use horizon_core::geometry::Aabb;

    #[test]
    fn shared_chunks_get_one_turn_and_debit_every_covering_loader() {
        let centers = HashSet::from([(-1, -1), (0, -1)]);
        let mut a = Areas::new(centers.iter().copied(), &[], 50);
        let turns: Vec<_> = (0..9).flat_map(|i| a.attempts(i)).collect();
        assert_eq!(turns.len(), 12);
        assert_eq!(turns.iter().collect::<HashSet<_>>().len(), 12);
        a.count((-2, -1), 11);
        assert!(!a.fits((0, -1), 2));
        assert!(a.fits((0, -1), 1));
        a.count((0, -1), 1);
        assert!(!a.fits((-1, 0), 1));
        assert!(a.fits((1, 0), 11));
        assert!(!a.fits((1, 0), 12));
        assert!(!a.fits((2, 0), 1));
    }

    #[test]
    fn player_coverage_replaces_the_loader_without_stacking() {
        let centers = HashSet::from([(0, 0)]);
        let mut p = LevelPlayer {
            uuid: 1,
            position: Vec3::ZERO,
            bounds: Aabb::new(Vec3::ZERO, Vec3::ZERO),
            alive: true,
            creative: false,
            spectator: false,
        };
        let hostile = Counted {
            entity: "minecraft:zombie",
            category: Category::Monster,
            block: [1, 60, 1],
            is_mob: true,
            persistent: false,
        };
        let a = Areas::new(centers.iter().copied(), std::slice::from_ref(&p), 50);
        assert!(a.player_counted(&hostile));
        assert!(a.remote.is_empty());
        p.spectator = true;
        let a = Areas::new(centers.iter().copied(), &[p], 50);
        assert!(!a.player_counted(&hostile));
        assert!(a.fits((0, 0), 12));
        assert!(a.player_counted(&Counted {
            category: Category::Creature,
            ..hostile
        }));
    }

    #[test]
    #[ignore = "daily"]
    fn funded_loader_spawns_and_expires_without_a_player() {
        use crate::game::{
            execution_role::ExecutionRole, native_entity_refs::tests::with_game_role,
        };
        let root = std::env::var_os("HORIZON_TEST_RESOURCES").unwrap().into();
        with_game_role(root, ExecutionRole::DedicatedServer, |game| {
            game.player = None;
            game.options.dedicated = Some(Vec::new());
            game.set_difficulty_forced(2);
            game.level.spawn = None;
            let center = (20, -20);
            let biome = world_biomes!(game).id("minecraft:plains");
            let stone = game
                .pack
                .assets
                .registry
                .default_state("minecraft:stone")
                .unwrap();
            let floor = game.world.shape.min_y;
            for x in 18..=22 {
                for z in -22..=-18 {
                    let mut col = Column::empty(x, z);
                    col.lit = true;
                    // Empty sections default to direct sunlight, even below
                    // a roof, until a lighting pass changes their light.
                    Arc::make_mut(&mut col.sections[0]).light =
                        horizon_client::chunk::Light::Uniform(0);
                    for qx in 0..4 {
                        for qz in 0..4 {
                            for qy in 0..4 {
                                col.set_biome_cell(qx, qy, qz, biome);
                            }
                        }
                    }
                    for dx in 0..16 {
                        for dz in 0..16 {
                            col.set(dx, floor, dz, stone.0);
                            col.set(dx, floor + 4, dz, stone.0);
                        }
                    }
                    game.world.chunks.insert((x, z), Arc::new(col));
                }
            }
            use horizon_client::mod_chunk_tickets::{TicketFootprint, TransientTicket};
            let ticket = TransientTicket {
                controller: 1,
                operation: 1,
                chunk: center,
                natural_spawning: true,
            };
            let plain = TransientTicket {
                operation: 2,
                natural_spawning: false,
                ..ticket
            };
            assert!(
                game.streaming
                    .set_transient_forced(plain, TicketFootprint::Compact3x3, true)
            );
            game.update_chunk_tickets();
            let advance = |game: &mut Game<'_>, ticks| {
                for _ in 0..ticks {
                    game.world.game_time += 1;
                    game.spawn_natural();
                }
            };
            assert!(game.spawning_players().is_empty());
            advance(game, 100);
            assert!(
                game.mobs.is_empty(),
                "compact ticket without natural spawning"
            );
            assert!(
                game.streaming
                    .set_transient_forced(ticket, TicketFootprint::Compact3x3, true)
            );
            game.update_chunk_tickets();
            game.set_difficulty_forced(0);
            advance(game, 100);
            assert!(game.mobs.is_empty(), "peaceful");
            game.set_difficulty_forced(2);
            for rule in ["spawn_monsters", "spawn_mobs"] {
                assert!(game.ui.rules.set(rule, Value::Bool(false)));
                advance(game, 100);
                assert!(game.mobs.is_empty(), "{rule} disabled");
                assert!(game.ui.rules.set(rule, Value::Bool(true)));
            }
            use horizon_client::{
                containers::BlockEntity,
                mobs::spawner::{Spawner, SpawnerExt},
            };
            let key = (328, floor + 1, -312);
            let tag = horizon_core::nbt::parse_snbt("{Delay:7s}").unwrap().0;
            game.world
                .block_entities
                .insert(key, BlockEntity::Spawner(Box::new(Spawner::load(&tag))));
            game.tick_spawner(key).unwrap();
            let Some(BlockEntity::Spawner(cage)) = game.world.block_entities.get(&key) else {
                panic!("missing cage");
            };
            assert_eq!(cage.spawn_delay, 7, "a loader cannot activate a cage");

            let level = game.natural_level();
            assert!(level.can_spawn_in_chunk(20, -20));
            assert!(!level.peaceful());
            assert_eq!(level.sky_light(328, floor + 1, -312), 0);
            assert_eq!(
                level.heightmap(Heightmap::WorldSurface, 328, -312),
                floor + 5
            );
            assert!(
                !spawn_selection::mobs_at(&level, Category::Monster, 328, floor + 1, -312)
                    .is_empty()
            );
            drop(level);
            advance(game, 500);
            assert_eq!(game.mobs.len(), 12);
            assert!(
                game.mobs.iter().all(|m| m.kind.category == "monster"
                    && square(center).any(|c| c == chunk(m.position)))
            );
            advance(game, 1000);
            assert_eq!(game.mobs.len(), 12);
            let player =
                horizon_client::motion::PlayerMotion::new(game.motion, Vec3::new(0.0, 64.0, 0.0))
                    .unwrap();
            game.player = Some(player);
            game.update_chunk_tickets();
            game.spawn_natural();
            let (_, counts) = game.spawn_counts[&game.dim];
            assert_eq!(
                counts[Category::Monster as usize],
                0,
                "remote monsters cannot consume the player's allowance"
            );
            game.player = None;
            game.update_chunk_tickets();
            let mut mob = Mob::new(
                1,
                game.res
                    .mob_types()
                    .get("minecraft:zombie")
                    .unwrap()
                    .clone(),
                game.mobs[0].position,
                0.0,
            );
            let far = Vec3::new(0.0, 64.0, 0.0);
            {
                let mut w = game.mob_world_base(&[]);
                w.nearest_player = Some(far);
                assert!(ai::despawn_check(&mut mob, &w));
                w.nearest_player = None;
                assert!(ai::despawn_check(&mut mob, &w));
            }
            let original = game.mobs[0].position;
            game.mobs[0].position.x = 22.0 * 16.0 + 1.0;
            advance(game, 200);
            assert_eq!(
                game.mobs.len(),
                12,
                "walking out cannot refill a frozen mob"
            );
            game.mobs[0].position = original;
            for _ in 0..100 {
                game.world.game_time += 1;
                game.tick_creatures().unwrap();
            }
            assert!(!game.mobs.is_empty());
            assert!(
                game.mobs.len() <= 12,
                "{:?}",
                game.mobs
                    .iter()
                    .map(|m| (&m.kind.id, chunk(m.position)))
                    .collect::<Vec<_>>()
            );
            assert!(game.streaming.set_transient_forced(
                ticket,
                TicketFootprint::Compact3x3,
                false
            ));
            game.update_chunk_tickets();
            {
                let mut w = game.mob_world_base(&[]);
                w.nearest_player = Some(far);
                assert!(!ai::despawn_check(&mut mob, &w));
            }
            game.mobs.clear();
            advance(game, 100);
            assert!(game.mobs.is_empty());
        });
    }
}
