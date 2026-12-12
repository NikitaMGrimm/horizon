//! Inventory clicks a vanilla client can't send (docs/anticheat.md): the `inventory` check.
//!
//! Vanilla's client clicks a slot (ServerboundContainerClickPacket) only from an open screen, and
//! opening any screen releases every key (`Gui.setScreen` calls `KeyMapping.releaseAll`); while it
//! is open, keys no longer reach the game (`KeyboardHandler.keyPress` sets a key only with no screen).
//! The next client tick's ServerboundPlayerInputPacket says so. So a client still walking, strafing,
//! jumping or sprinting by its input two client ticks after a click, and clicking again, had no
//! screen open (an inventory move or a chest stealer's walk).
//!
//! Click rates only log: holding shift and dragging the mouse over a chest's slots quick-moves each
//! slot it passes (`AbstractContainerScreen.mouseDragged`), many in one tick. Every rule counts client
//! ticks (ServerboundClientTickEndPacket), so latency and bursts change nothing.

/// The input flags that move the player: forward, backward, left, right, jump and sprint
/// (ServerboundPlayerInputPacket's `Input`).
pub const MOVING: u8 = 0x1f | 0x40;

/// What breaks vanilla's way of clicking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Foul {
    /// A click with movement keys held through the ticks since an earlier click also made with
    /// them held: how many client ticks apart.
    WhileMoving(u64),
    /// More clicks in one client tick than `burst`: how many.
    Burst(u32),
}

/// One player's clicks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clicks {
    /// Client tick ends heard.
    ticks: u64,
    /// The client tick of the first click heard while movement keys were held, since they last
    /// were all let go.
    moving_click: Option<u64>,
    /// Clicks in the tick being heard.
    this_tick: u32,
    /// The client tick of the last burst counted, so one tick flags once.
    burst_tick: Option<u64>,
}

impl Clicks {
    /// ServerboundContainerClickPacket, with the client's last input flags `input`. `burst`: the
    /// clicks a tick may have before they count (0: never).
    pub fn click(&mut self, input: u8, burst: u32) -> Option<Foul> {
        self.this_tick = self.this_tick.saturating_add(1);
        if input & MOVING != 0 {
            let first = *self.moving_click.get_or_insert(self.ticks);
            let apart = self.ticks - first;
            if apart >= 2 {
                return Some(Foul::WhileMoving(apart));
            }
        }
        if burst > 0 && self.this_tick > burst && self.burst_tick != Some(self.ticks) {
            self.burst_tick = Some(self.ticks);
            return Some(Foul::Burst(self.this_tick));
        }
        None
    }

    /// ServerboundClientTickEndPacket, with the client's input flags then: movement keys all let go
    /// start the count again.
    pub fn tick_end(&mut self, input: u8) {
        self.ticks += 1;
        self.this_tick = 0;
        if input & MOVING == 0 {
            self.moving_click = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORWARD: u8 = 1;
    const SNEAK: u8 = 0x20;

    /// A player walking opens its inventory (E) and clicks in the same tick, before the input that
    /// lets go of the keys is sent; the next tick's input has them let go. Then it shift-clicks on.
    #[test]
    fn a_screen_opened_while_walking_is_clean() {
        let mut c = Clicks::default();
        for _ in 0..10 {
            c.tick_end(FORWARD);
        }
        assert_eq!(c.click(FORWARD, 0), None);
        c.tick_end(FORWARD);
        assert_eq!(c.click(FORWARD, 0), None);
        // The keys let go reach the server with the next tick.
        c.tick_end(0);
        for _ in 0..40 {
            assert_eq!(c.click(SNEAK, 0), None);
            c.tick_end(SNEAK);
        }
    }

    #[test]
    fn clicks_while_walking_on_are_counted() {
        let mut c = Clicks::default();
        assert_eq!(c.click(FORWARD, 0), None);
        c.tick_end(FORWARD);
        c.tick_end(FORWARD);
        assert_eq!(c.click(FORWARD, 0), Some(Foul::WhileMoving(2)));
        c.tick_end(FORWARD | 0x40);
        assert_eq!(c.click(0x40, 0), Some(Foul::WhileMoving(3)));
    }

    #[test]
    fn a_tick_past_the_burst_counts_once() {
        let mut c = Clicks::default();
        for _ in 0..8 {
            assert_eq!(c.click(0, 8), None);
        }
        assert_eq!(c.click(0, 8), Some(Foul::Burst(9)));
        assert_eq!(c.click(0, 8), None);
        c.tick_end(0);
        assert_eq!(c.click(0, 8), None);
    }
}
