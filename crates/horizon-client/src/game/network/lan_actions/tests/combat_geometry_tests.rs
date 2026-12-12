#![cfg(test)]
//! Reach and wall on a dedicated server's own entities and blocks: the boxes recorded each tick,
//! the window from the pings the client answered, and an attack judged before handleAttack.
use super::*;
use crate::game::{Audio, Options, Progress, Settings, load_resources};
use horizon_anticheat::{Check, Config};
use horizon_client::{
    chunk::Chunk,
    lan::{Joined, NetConfig, Out, PlayerSender, guest::Guest, hub::HubConfig},
};
use horizon_core::position::ChunkPos;
use horizon_protocol::packets::configuration::ClientInformation;
use std::sync::{Arc, atomic::AtomicI32, mpsc};

/// A server's game on the prepared resources, or None without them (CI carries
/// no vanilla data). After the data check a failure is a broken fixture, not a
/// skipped test.
fn server_game<'a>(
    resources: &'a mut Option<Arc<crate::game::Resources>>,
) -> Option<Box<Game<'a>>> {
    let root = std::env::var_os("HORIZON_TEST_RESOURCES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.local/horizon-client")
                .join(horizon_core::VANILLA_VERSION)
        });
    if !root.join("movement-properties.nbt").exists() {
        return None;
    }
    let settings = Settings::default();
    let loaded = load_resources(
        horizon_assets::resource_source::ResourceRoot::directory(root.clone()),
        Vec::new(),
        None,
        &root,
        &settings,
        std::time::Instant::now(),
        false,
        crate::game::execution_role::ExecutionRole::IntegratedServer,
        &Progress::new(),
        &mut |_, _| unreachable!(),
    )
    .expect("the prepared resources load");
    let mut options = Options::parse(std::iter::empty())
        .expect("the default options parse")
        .expect("the default options are there");
    options.resources = root.clone();
    options.execution_role = crate::game::execution_role::ExecutionRole::IntegratedServer;
    let res = resources.insert(loaded.resources);
    let mut game = Box::new(
        Game::new(
            res,
            loaded.pack,
            loaded.gui.expect("the resources carry a GUI state"),
            options,
            settings,
            Audio::silent(&horizon_assets::resource_source::ResourceSource::directory(
                root.clone(),
            )),
            None,
        )
        .expect("a server game starts on the prepared resources"),
    );
    game.reset_entity_residency();
    game.native_lifecycle
        .begin_open(mod_api::Authority::IntegratedServer);
    game.creative = false;
    game.options.dedicated = Some(Vec::new());
    Some(game)
}

/// The chunk at the origin in place, frozen, and the level open to one guest.
fn level_at_origin(game: &mut Game<'_>) {
    game.build_registries();
    game.set_allow_commands(true);
    let stone = game
        .pack
        .assets
        .registry
        .default_state("minecraft:stone")
        .unwrap()
        .0;
    let mut chunk = Chunk::empty(0, 0);
    for x in 0..16 {
        for z in 0..16 {
            chunk.set(x, 99, z, stone);
        }
    }
    game.world.chunks.insert((0, 0), Arc::new(chunk));
    game.block_ticks
        .add_empty_chunk(ChunkPos::new(0, 0))
        .unwrap();
    assert!(game.run_command("forceload add 0 0"));
    assert!(game.run_command("tick freeze"));
}

/// One guest of the level open, standing at `at`, and what its connection
/// writes back.
fn join_guest(game: &mut Game<'_>, at: [f64; 3]) -> mpsc::Receiver<Out> {
    game.lan_host(
        crate::game::lan::LanSettings {
            port: 0,
            guest_commands: true,
            force_game_mode: false,
        },
        NetConfig {
            listen: false,
            announce: false,
            ..NetConfig::loopback(0, "combat-geometry-unit".into(), 2)
        },
        HubConfig {
            default_game_mode: 0,
            guest_commands: true,
            force_game_mode: false,
            hardcore: false,
            view_distance: 2,
            simulation_distance: 2,
            dimension: "minecraft:overworld".into(),
            allow_flight: false,
            seed: 0,
            max_players: 2,
            integrated: false,
            levels: Default::default(),
            level_seeds: Default::default(),
        },
    )
    .expect("the level opens to a guest");
    let (tx, rx) = mpsc::channel::<Out>();
    let me = game.take_entity_id() as i32;
    let mut guest = Guest::new(
        Joined {
            conn: 1,
            uuid: 1,
            name: "Fighter".into(),
            properties: Vec::new(),
            info: ClientInformation::new(2),
            brand: "unit".into(),
            sender: PlayerSender::new(tx, Arc::default()),
            latency: Arc::new(AtomicI32::new(0)),
            address: "127.0.0.1:1".parse().unwrap(),
            expected: false,
        },
        me,
        at,
        2,
    );
    guest.placed = true;
    guest.loaded = true;
    guest.load_timeout = 0;
    guest.dimension = "minecraft:overworld".into();
    game.lan.as_mut().unwrap().hub.guests.push(guest);
    game.sync_tick_chunks();
    rx
}


/// The anticheat on, writing no files.
fn anticheat(game: &mut Game<'_>) -> Config {
    let mut config = Config::default();
    (config.log, config.strikes) = (String::new(), String::new());
    game.lan.as_mut().unwrap().hub.set_anticheat(config.clone());
    config
}

/// A server tick: the boxes recorded, then the ping the client answers at once, and its tick's end.
fn tick(game: &mut Game<'_>) {
    tick_looking(game, None);
}

/// [`tick`], the client's tick sending the rotation `look` (yaw, pitch) before it ends.
fn tick_looking(game: &mut Game<'_>, look: Option<(f32, f32)>) {
    let host = game.lan.as_mut().unwrap();
    host.hub.ticks += 1;
    game.lan_record_hitboxes();
    let host = game.lan.as_mut().unwrap();
    let t = host.hub.ticks;
    host.hub.guests.update(0, |g| {
        let r = g.record.get_or_insert_default();
        r.pinged(t);
        assert!(r.pong(t, t));
        if look.is_some() {
            r.moved(None, look, 1);
        }
        r.tick_end(0, false);
    });
    host.hub.geometry_tick_end(0, &mut Vec::new());
}

/// The guest attacks `id` as the hub hands the packet on.
fn attack(game: &mut Game<'_>, id: i32) {
    game.lan.as_mut().unwrap().hub.geometry_heard(0, id);
    game.lan_guest_packet(1, S::Attack(play::Attack { id }));
}

fn summon(game: &mut Game<'_>, at: [f64; 3]) -> i32 {
    let before = game.next_entity;
    let command = format!(
        "summon pig {} {} {} {{NoAI:1b,NoGravity:1b,PersistenceRequired:1b,Invulnerable:1b}}",
        at[0], at[1], at[2]
    );
    assert!(game.run_command(&command), "{command}");
    game.lan_assign_ids();
    assert!(game.next_entity > before);
    game.next_entity as i32
}

fn level(game: &Game<'_>, config: &Config, check: Check) -> f32 {
    let hub = &game.lan.as_ref().unwrap().hub;
    hub.guests[0].anticheat.vl(config, check, hub.ticks)
}

fn kicked(game: &Game<'_>) -> bool {
    !game.lan.as_ref().unwrap().hub.guests[0].left_reason.is_empty()
}

/// The eyes are at 101.62 over [0.5, 0.5]; a pig's 0.9 box at `z` is `z - 0.45` off in z and 0.72
/// below the eyes.
fn pig_at_distance(distance: f64) -> [f64; 3] {
    let dz = (distance * distance - 0.72f64 * 0.72).sqrt();
    [0.5, 100.0, 0.5 + dz + 0.45]
}

/// An attack within vanilla's 3 blocks is fine; one from 4.6 (inside the 6 vanilla's server
/// allows) flags reach by how far past 3 it is, is dropped from the setback on, and kicks.
#[test]
fn an_attack_from_past_the_range_is_flagged_and_kicked() {
    let mut resources = None;
    let Some(mut game) = server_game(&mut resources) else {
        return;
    };
    level_at_origin(&mut game);
    let near = summon(&mut game, pig_at_distance(2.5));
    let _rx = join_guest(&mut game, [0.5, 100.0, 0.5]);
    let config = anticheat(&mut game);
    for _ in 0..10 {
        tick(&mut game);
    }
    for _ in 0..8 {
        attack(&mut game, near);
        tick(&mut game);
    }
    assert_eq!(level(&game, &config, Check::Reach), 0.0, "within the range");
    assert_eq!(level(&game, &config, Check::Wall), 0.0, "in sight");
    let far = summon(&mut game, pig_at_distance(4.6));
    for _ in 0..10 {
        tick(&mut game);
    }
    attack(&mut game, far);
    let first = level(&game, &config, Check::Reach);
    // From the crouching eyes (the client's pose may be a tick ahead), 4.56: 1.56 past 3, 1.06
    // past the margin, 1 + 2 × 1.06.
    assert!((first - 3.12).abs() < 0.05, "{first}");
    let mut n = 1;
    while !kicked(&game) && n < 10 {
        tick(&mut game);
        attack(&mut game, far);
        n += 1;
    }
    assert!(kicked(&game), "kicked after {n} attacks");
    assert_eq!(n, 4, "3.12 a hit against a kick at 12");
}

/// A pig that the server moved away after the last tick the client heard of is judged where the
/// client still showed it.
#[test]
fn an_attack_on_where_the_client_still_showed_the_target_is_fine() {
    let mut resources = None;
    let Some(mut game) = server_game(&mut resources) else {
        return;
    };
    level_at_origin(&mut game);
    let pig = summon(&mut game, pig_at_distance(2.8));
    let _rx = join_guest(&mut game, [0.5, 100.0, 0.5]);
    let config = anticheat(&mut game);
    for _ in 0..10 {
        tick(&mut game);
    }
    // Moved 3 blocks off, the client hearing of none of the ticks since.
    let at = pig_at_distance(5.8);
    assert!(game.run_command(&format!("tp @e[type=pig] {} {} {}", at[0], at[1], at[2])));
    for _ in 0..3 {
        let host = game.lan.as_mut().unwrap();
        host.hub.ticks += 1;
        game.lan_record_hitboxes();
    }
    attack(&mut game, pig);
    assert_eq!(level(&game, &config, Check::Reach), 0.0);
    // Once the client has heard of the ticks since, and shows none from before, it is from 5.8.
    for _ in 0..10 {
        tick(&mut game);
    }
    attack(&mut game, pig);
    assert!(level(&game, &config, Check::Reach) > 0.0);
}

/// Attacks through a stone wall flag wall, 2 a hit, and kick once the level reaches 8 (the fifth,
/// with a tick's decay between them); through a wall the server sent lately, they don't flag.
#[test]
fn attacks_through_a_wall_are_flagged_unless_it_is_new() {
    let mut resources = None;
    let Some(mut game) = server_game(&mut resources) else {
        return;
    };
    level_at_origin(&mut game);
    let pig = summon(&mut game, pig_at_distance(2.5));
    assert!(game.run_command("fill 0 100 1 4 104 1 minecraft:stone"));
    let _rx = join_guest(&mut game, [0.5, 100.0, 0.5]);
    let config = anticheat(&mut game);
    for _ in 0..10 {
        tick(&mut game);
    }
    // The wall, sent this tick: excused.
    {
        let host = game.lan.as_mut().unwrap();
        let t = host.hub.ticks;
        let ac = host.hub.anticheat.as_deref_mut().unwrap();
        for x in 0..=4 {
            for y in 100..=104 {
                ac.geometry.changes.changed(t, [x, y, 1]);
            }
        }
    }
    attack(&mut game, pig);
    assert_eq!(level(&game, &config, Check::Wall), 0.0, "a wall the client may not have had");
    // Long after: in the client's world.
    for _ in 0..(horizon_anticheat::combat_geometry::CHANGES_KEPT + 5) {
        tick(&mut game);
    }
    let host = game.lan.as_mut().unwrap();
    let t = host.hub.ticks;
    host.hub.anticheat.as_deref_mut().unwrap().geometry.changes.expire(t);
    let mut n = 0;
    while !kicked(&game) && n < 10 {
        attack(&mut game, pig);
        tick(&mut game);
        n += 1;
    }
    assert!(kicked(&game), "kicked after {n} attacks");
    assert_eq!(n, 5);
    assert_eq!(level(&game, &config, Check::Reach), 0.0, "within the range");
}

/// Attacks on a pig 2.5 blocks ahead whose client ticks end looking at it are fine; the same
/// attacks ending with the back to it flag aim, 2 each, and kick once the level reaches 12. The
/// first turned away still had the tick before's look on the pig; the seventh after it kicks, with
/// a tick's decay of 0.025 between them.
#[test]
fn attacks_looking_away_from_the_target_are_flagged_and_kicked() {
    let mut resources = None;
    let Some(mut game) = server_game(&mut resources) else {
        return;
    };
    level_at_origin(&mut game);
    let at = pig_at_distance(2.5);
    let pig = summon(&mut game, at);
    let _rx = join_guest(&mut game, [0.5, 100.0, 0.5]);
    let config = anticheat(&mut game);
    // Straight ahead (+z, yaw 0) from the eyes at 101.62 to the pig's middle at 100.45.
    let ahead = at[2] - 0.5;
    let pitch = (101.62f64 - 100.45).atan2(ahead).to_degrees() as f32;
    for _ in 0..10 {
        tick_looking(&mut game, Some((0.0, pitch)));
    }
    for _ in 0..10 {
        attack(&mut game, pig);
        tick_looking(&mut game, Some((0.0, pitch)));
    }
    assert_eq!(level(&game, &config, Check::Aim), 0.0, "looking at it");
    assert!(!kicked(&game));
    let mut n = 0;
    while !kicked(&game) && n < 12 {
        attack(&mut game, pig);
        tick_looking(&mut game, Some((180.0, 0.0)));
        n += 1;
    }
    assert!(kicked(&game), "kicked after {n} attacks");
    assert_eq!(n, 8);
    assert_eq!(level(&game, &config, Check::Reach), 0.0, "within the range");
}
