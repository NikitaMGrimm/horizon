//! Vanilla's server-side refusal of a guest's block use:
//! `ServerGamePacketListenerImpl.handleUseItemOn` uses nothing while a teleport waits for the
//! client's accept (`awaitingPositionFromClient`).
use super::*;
use horizon_client::chunk::Chunk;
use horizon_client::lan::{Joined, NetConfig, PlayerSender, guest::Guest, hub::HubConfig};
use horizon_core::position::ChunkPos;
use horizon_protocol::packets::{
    configuration::ClientInformation,
    play::{Serverbound, UseItemOn},
};
use std::sync::{Arc, atomic::AtomicI32, mpsc};

const CONN: u32 = 2;
/// The stone the guest stands on, the stone beside it it builds on, and the cell above that.
const BESIDE: [i32; 3] = [9, 199, 8];
const PLACED: [i32; 3] = [9, 200, 8];

/// A dedicated server with one guest (`CONN`) standing on a stone floor, holding stone.
fn guest_server(resources: &mut Option<Arc<crate::game::Resources>>) -> Game<'_> {
    let mut game = crate::game::game_tests::tests::server_game(resources);
    game.options.execution_role = crate::game::execution_role::ExecutionRole::DedicatedServer;
    game.build_registries();
    game.set_allow_commands(true);
    game.block_ticks
        .add_empty_chunk(ChunkPos::new(0, 0))
        .unwrap();
    game.world
        .chunks
        .insert((1, 0), Arc::new(Chunk::empty(1, 0)));
    assert!(game.run_command("fill 0 199 0 15 199 15 stone"));
    game.lan_host(
        crate::game::lan::LanSettings {
            port: 0,
            guest_commands: true,
            force_game_mode: false,
        },
        NetConfig {
            announce: false,
            ..NetConfig::loopback(0, "world-parity-test".into(), 2)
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
    .unwrap();
    let (tx, _rx) = mpsc::channel();
    let mut guest = Guest::new(
        Joined {
            conn: CONN,
            uuid: 424,
            name: "WorldGuest".into(),
            properties: Vec::new(),
            info: ClientInformation::new(2),
            brand: "test".into(),
            sender: PlayerSender::new(tx, Arc::default()),
            latency: Arc::new(AtomicI32::new(0)),
            address: "127.0.0.1:25565".parse().unwrap(),
            expected: false,
        },
        CONN as i32,
        [8.5, 200.0, 8.5],
        2,
    );
    guest.dimension = "minecraft:overworld".into();
    guest.placed = true;
    guest.loaded = true;
    guest.selected = 0;
    guest.inventory[0] = Some(ItemStack::new("minecraft:stone", 16));
    game.lan.as_mut().unwrap().hub.guests.push(guest);
    game
}

fn state(game: &Game<'_>, pos: [i32; 3]) -> u32 {
    game.world.block(pos[0], pos[1], pos[2]).0
}

/// The top face of `BESIDE`, clicked from where the guest stands.
fn build_on_top(sequence: i32) -> Serverbound {
    Serverbound::UseItemOn(UseItemOn {
        hand: 0,
        pos: BESIDE,
        face: 1,
        cursor: [0.5, 1.0, 0.5],
        inside: false,
        world_border: false,
        sequence,
    })
}

#[test]
#[ignore = "daily"]
fn a_use_on_a_block_waits_for_the_teleports_accept() {
    let mut resources = None;
    let mut game = guest_server(&mut resources);
    let registry = game.pack.assets.registry;
    let air = registry.default_state("minecraft:air").unwrap().0;
    let stone = registry.default_state("minecraft:stone").unwrap().0;
    let awaiting = |game: &mut Game<'_>, on: bool| {
        game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
            g.awaiting_teleport = on.then_some((1, [8.5, 200.0, 8.5]));
        });
    };
    awaiting(&mut game, true);
    game.lan_guest_packet(CONN, build_on_top(1));
    assert_eq!(
        state(&game, PLACED),
        air,
        "nothing is placed before the accept"
    );
    awaiting(&mut game, false);
    game.lan_guest_packet(CONN, build_on_top(2));
    assert_eq!(state(&game, PLACED), stone, "accepted, the same use places");
}
