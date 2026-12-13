//! Vanilla 26.3: an armor stand is a `LivingEntity`, so its counters tick
//! in `baseTick` order — `PortalCooldown` (`processPortalCooldown`), `Air`
//! (+4 below the max), `HurtTime`, then `DeathTime` — and `FallFlying`
//! clears in `aiStep` when the stand cannot glide, with `fallFlyTicks`
//! counted after `aiStep`. The saved values are the live ones.
use super::*;

fn game<'a>(resources: &'a mut Option<std::sync::Arc<crate::game::Resources>>) -> Game<'a> {
    let mut game = crate::game::game_tests::tests::server_game(resources);
    game.build_registries();
    game.set_allow_commands(true);
    game.level.health = 20.0;
    game.player = Some(
        horizon_client::motion::PlayerMotion::new(game.motion, Vec3::new(14.5, 200.0, 14.5))
            .unwrap(),
    );
    game.block_ticks
        .add_empty_chunk(BlockPos::new(0, 0, 0).chunk())
        .unwrap();
    assert!(game.run_command("forceload add 0 0"));
    assert!(game.run_command("fill 0 199 0 15 199 15 stone"));
    game
}

/// `(hurt, air, portal, absorption, resting)` of stand `i`.
fn counters(game: &Game<'_>, i: usize) -> (i32, i32, i32, f32, bool) {
    let a = &game.armor_stands[i];
    (
        a.hurt_time,
        a.air_supply,
        a.portal_cooldown,
        a.absorption_amount,
        a.rest.is_some(),
    )
}

/// The stand's save writer over its loaded tag (`armor_stand_to_nbt`).
fn saved_tag(game: &Game<'_>, i: usize) -> horizon_core::nbt::Tag {
    let a = &game.armor_stands[i];
    horizon_client::entity_nbt::armor_stand_to_nbt(a, [0; 4], game.persist.raw.get(&a.id))
}

/// A stand loaded with counting counters advances them in vanilla order
/// each tick, saves the live values, and rests only once they settle.
#[test]
#[ignore = "daily"]
fn a_stand_advances_its_living_counters_and_rests_when_they_settle() {
    let _language =
        horizon_client::lang::isolate_publication(horizon_client::lang::Language::of("en_us", []));
    let mut resources = None;
    let mut game = game(&mut resources);
    assert!(game.run_command(
        "summon armor_stand 8.5 200.0 8.5 {NoGravity:1b,Health:20f,HurtTime:2s,\
         AbsorptionAmount:6.5f,Air:296s,PortalCooldown:3,UUID:[I;31337,0,0,6]}"
    ));
    assert_eq!(game.armor_stands.len(), 1);
    assert_eq!(counters(&game, 0), (2, 296, 3, 6.5, false));
    // One tick: portal 3 -> 2 first, air 296 -> 300, hurt 2 -> 1;
    // absorption has no stand tick, so it stays.
    game.tick_armor_stands().unwrap();
    assert_eq!(counters(&game, 0), (1, 300, 2, 6.5, false));
    let saved = saved_tag(&game, 0);
    assert_eq!(saved.get("HurtTime"), Some(&horizon_core::nbt::Tag::Short(1)));
    assert_eq!(saved.get("Air"), Some(&horizon_core::nbt::Tag::Short(300)));
    assert_eq!(
        saved.get("PortalCooldown"),
        Some(&horizon_core::nbt::Tag::Int(2))
    );
    assert_eq!(
        saved.get("AbsorptionAmount"),
        Some(&horizon_core::nbt::Tag::Float(6.5f32.to_bits()))
    );
    game.tick_armor_stands().unwrap();
    assert_eq!(counters(&game, 0), (0, 300, 1, 6.5, false));
    game.tick_armor_stands().unwrap();
    assert_eq!(
        counters(&game, 0),
        (0, 300, 0, 6.5, true),
        "the counters settle this tick, so its rest key is stored"
    );
    // The resting path changes nothing.
    game.tick_armor_stands().unwrap();
    assert_eq!(counters(&game, 0), (0, 300, 0, 6.5, true));
}

/// `updateFallFlying`: a gliding stand wearing a glider counts its glide
/// ticks; one that cannot glide stops on the first tick, count reset.
#[test]
#[ignore = "daily"]
fn a_fall_flying_stand_counts_glide_ticks_until_it_cannot_glide() {
    let _language =
        horizon_client::lang::isolate_publication(horizon_client::lang::Language::of("en_us", []));
    let mut resources = None;
    let mut game = game(&mut resources);
    assert!(game.run_command(
        "summon armor_stand 8.5 200.0 8.5 {NoGravity:1b,Health:20f,FallFlying:1b,\
         equipment:{chest:{id:\"minecraft:elytra\",count:1}},UUID:[I;31337,0,0,7]}"
    ));
    assert!(game.run_command(
        "summon armor_stand 10.5 200.0 8.5 {NoGravity:1b,Health:20f,FallFlying:1b,\
         UUID:[I;31337,0,0,8]}"
    ));
    assert_eq!(game.armor_stands.len(), 2);
    let glide = |game: &Game<'_>| {
        game.armor_stands
            .iter()
            .map(|a| (a.position.x, a.fall_flying, a.fall_fly_ticks))
            .collect::<Vec<_>>()
    };
    assert_eq!(glide(&game), vec![(8.5, true, 0), (10.5, true, 0)]);
    game.tick_armor_stands().unwrap();
    assert_eq!(
        glide(&game),
        vec![(8.5, true, 1), (10.5, false, 0)],
        "the elytra stand glides on; the bare one stops at once"
    );
    assert!(game.armor_stands[0].rest.is_none(), "a gliding stand never rests");
    game.tick_armor_stands().unwrap();
    assert_eq!(glide(&game), vec![(8.5, true, 2), (10.5, false, 0)]);
    let gliding_saved = saved_tag(&game, 0);
    assert_eq!(
        gliding_saved.get("FallFlying"),
        Some(&horizon_core::nbt::Tag::Byte(1))
    );
    let stopped_saved = saved_tag(&game, 1);
    assert_eq!(
        stopped_saved.get("FallFlying"),
        Some(&horizon_core::nbt::Tag::Byte(0))
    );
}
