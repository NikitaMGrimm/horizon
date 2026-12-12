//! The `movement` check on the hub: what the replay's ticks counted
//! ([`super::prediction::movement`]), weighed on the player's level. Small counts add up until
//! they weigh [`AT_ONCE`] before they are flagged, so a client a little ahead does not write a line
//! for every tick. Without `speed_acts` the speed rule weighs a shadow score instead, which only
//! writes "would be kicked" lines.
use super::hub::{HostEvent, Hub};
use super::prediction::movement::MovementOver;
use horizon_anticheat::Check;

/// The weight flagged at once.
const AT_ONCE: f32 = 0.5;
/// Server ticks after the player stops watching through another entity during which positionless
/// ticks are still not counted: the catch-up that held them may come that much later.
const AFTER_WATCHING: u64 = 40;

impl Hub {
    /// Guest `i`'s catch-up counted `m` in `dimension`.
    pub(super) fn anticheat_movement(
        &mut self,
        i: usize,
        m: &MovementOver,
        dimension: &str,
        events: &mut Vec<HostEvent>,
    ) {
        let now = self.ticks as f64 * 50.0;
        // Vanilla `LocalPlayer.sendPosition` sends nothing while the camera is another entity.
        let g = &self.guests[i];
        let watched = g.watching
            || g.anticheat
                .movement
                .watched
                .is_some_and(|t| self.ticks.saturating_sub(t) <= AFTER_WATCHING);
        let m = &MovementOver {
            unsent: if watched { 0 } else { m.unsent },
            ..*m
        };
        let Some(ac) = self.anticheat.as_deref_mut() else {
            return;
        };
        if !ac.config.runs(Check::Movement)
            || !m.counted()
            || !self.guests[i].left_reason.is_empty()
        {
            return;
        }
        let c = &ac.config.movement;
        let (acts, kick, decay) = (c.speed_acts, c.kick, c.decay);
        let (weight, would) = self.guests.update(i, |g| {
            let state = &mut g.anticheat.movement;
            let would = (!acts && m.ahead > 0.0)
                .then(|| state.shadow(m.ahead as f32, kick, decay, now))
                .flatten();
            state.pending += m.weight(acts);
            let weight = state.pending;
            if weight >= AT_ONCE {
                state.pending = 0.0;
            }
            (weight, would)
        });
        let worst = m.worst.map_or(String::new(), |p| {
            format!("; {}, dim {dimension}", p.describe())
        });
        if let Some(level) = would {
            let name = &self.guests[i].name;
            ac.write_log(&format!(
                "{name} would be kicked by movement's speed rule (level {level:.1} of {kick}): {}{worst}; log only",
                m.describe()
            ));
        }
        if weight >= AT_ONCE {
            let detail = format!("{}{worst}", m.describe());
            self.flag(i, Check::Movement, weight, &detail, events);
        }
    }
}
