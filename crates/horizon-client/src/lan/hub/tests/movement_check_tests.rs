//! `movement` in the hub: what the replay counted weighs on the player's level until the kick, and
//! its speed rule, while it doesn't act, is a "would be kicked" line in the log and nothing else.
use super::*;
use crate::lan::prediction::Over;
use crate::lan::prediction::movement::MovementOver;
use horizon_anticheat::Config;

fn hub_logging_to(log: &std::path::Path) -> (Hub, u32, [f64; 3]) {
    let (mut hub, _rx) = hub_with_a_guest();
    hub.set_anticheat(Config {
        log: log.to_str().unwrap().to_owned(),
        strikes: String::new(),
        ..Config::default()
    });
    let (conn, at) = (hub.guests[0].conn, hub.guests[0].position);
    (hub, conn, at)
}

/// Pushes ignored one after another: alerted at the second, kicked at the fourth.
#[test]
fn ignored_pushes_are_kicked() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, conn, at) = hub_logging_to(&dir.path().join("anticheat.log"));
    let over = Over {
        movement: MovementOver {
            pushes: 1,
            ..MovementOver::default()
        },
        ..Over::default()
    };
    for push in 1..=4 {
        let events = hub.anticheat_prediction(conn, &over, at, None, "minecraft:overworld", "none");
        if push <= 2 {
            assert_eq!(!events.is_empty(), push == 2, "push {push}");
        }
        assert_eq!(
            !hub.guests[0].left_reason.is_empty(),
            push == 4,
            "push {push}"
        );
    }
}

/// Ticks ahead of the replay while the speed rule only logs: no level, one line.
#[test]
fn the_speed_rule_only_logs_until_it_acts() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("anticheat.log");
    let (mut hub, conn, at) = hub_logging_to(&log);
    let over = Over {
        movement: MovementOver {
            ahead: 3.0,
            ahead_ticks: 20,
            ..MovementOver::default()
        },
        ..Over::default()
    };
    for _ in 0..4 {
        hub.anticheat_prediction(conn, &over, at, None, "minecraft:overworld", "none");
    }
    let config = &hub.anticheat.as_deref().unwrap().config;
    let level = hub.guests[0]
        .anticheat
        .vl(config, horizon_anticheat::Check::Movement, hub.ticks);
    assert_eq!(level, 0.0);
    assert!(hub.guests[0].left_reason.is_empty(), "the player stays");
    hub.anticheat = None;
    let text = std::fs::read_to_string(&log).unwrap();
    let name = &hub.guests[0].name;
    assert_eq!(
        text.matches(&format!("{name} would be kicked by movement's speed rule"))
            .count(),
        1,
        "{text}"
    );
}

/// A player watching through another entity sends no position, as vanilla's client does then:
/// its positionless ticks are not counted, until two seconds after it stops watching.
#[test]
fn positionless_ticks_while_watching_another_entity_are_not_counted() {
    let dir = tempfile::tempdir().unwrap();
    let (mut hub, conn, at) = hub_logging_to(&dir.path().join("anticheat.log"));
    let over = Over {
        movement: MovementOver {
            unsent: 1,
            ..MovementOver::default()
        },
        ..Over::default()
    };
    hub.guests.update(0, |g| g.watching = true);
    for _ in 0..4 {
        hub.anticheat_tick(20.0);
        hub.anticheat_prediction(conn, &over, at, None, "minecraft:overworld", "none");
        hub.ticks += 25;
    }
    hub.guests.update(0, |g| g.watching = false);
    hub.anticheat_prediction(conn, &over, at, None, "minecraft:overworld", "none");
    let config = &hub.anticheat.as_deref().unwrap().config;
    let check = horizon_anticheat::Check::Movement;
    assert_eq!(hub.guests[0].anticheat.vl(config, check, hub.ticks), 0.0);
    hub.ticks += 41;
    hub.anticheat_prediction(conn, &over, at, None, "minecraft:overworld", "none");
    let config = &hub.anticheat.as_deref().unwrap().config;
    assert!(hub.guests[0].anticheat.vl(config, check, hub.ticks) > 1.0);
}
