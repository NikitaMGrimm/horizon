use super::*;
/// Touch buttons installed mods registered, in registration order.
pub fn touch_buttons() -> &'static [(&'static str, crate::TouchButtonSpec)] {
    installed().map_or(&[], |installed| &installed.keys.touch_buttons)
}

/// Registrar operations for touch buttons.
pub trait TouchButtonsRegistrar {
    /// Register a touch button the game draws in the touch layout, beside the
    /// player's own buttons (`Hooks::register`; client only). A button
    /// [`TouchButtonSpec::check`](crate::TouchButtonSpec::check) refuses, or an
    /// id the mod registered already, is not registered and comes back as the
    /// error. A bare `key` must name a key mapping this mod registered, so the
    /// button fires the player's current binding for it; this resolution wins
    /// even when the mapping's id looks like a token (`key.zoom`). Otherwise a
    /// `key.keyboard.*` or `action:*` token is taken as given, and the layout's sanitize is the
    /// backstop for a token that names nothing. A button whose key token
    /// another installed mod's button already fires refuses startup, as a
    /// conflicting key mapping does.
    fn register_touch_button(
        &mut self,
        button: crate::TouchButtonSpec,
    ) -> Result<(), crate::TouchButtonError>;
}
