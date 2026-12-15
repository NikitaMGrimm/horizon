use super::*;
use horizon_client_render::touch::{CustomButton, Mode as LayoutMode, Placement, Settings as TouchSettings};
use mod_api::TouchButtonSpec;

/// The touch layout's cap on buttons, player and mod alike, as the layout's
/// `Settings::sanitize` enforces it.
const MAX_TOUCH_BUTTONS: usize = 32;

/// Helpers for native mods, kept as stable as the hook points.
impl Game<'_> {
    /// The touch layout mode the player saved, if the game loaded one.
    pub(in crate::game) fn touch_mode(&self) -> Option<mod_api::TouchMode> {
        Some(touch_mode(self.touch_settings.mode))
    }
    /// The merged layout with each button's owner and spec, for the readback
    /// below. The buttons (`entry.button`, player's first, then mods') are
    /// exactly the transient list the touch controls draw and hit-test
    /// (`TouchControls::set_merged_custom_buttons`); mod entries never enter
    /// the player's saved settings.
    fn merged_touch_layout(&self) -> Vec<MergedTouchButton<'static>> {
        let owned = &self.touch_settings;
        merged_touch_buttons(
            owned,
            mod_api::__private::touch_buttons(),
            |owner, id| {
                let installed = self.settings.mods.installed.iter().find(|m| m.id == owner)?;
                let page = installed.native.as_ref()?;
                let mapping = page.mappings.iter().find(|m| m.id == id)?;
                Some(
                    self.settings
                        .mods
                        .binding(owner, id, (&mapping.key, mapping.modifiers))
                        .0,
                )
            },
        )
    }
    /// The calling mod's touch buttons as the game merged them into the layout,
    /// with effective placements for the current mode.
    pub(in crate::game) fn touch_buttons(&self, mod_id: &str) -> Vec<mod_api::TouchButtonView> {
        let owned = &self.touch_settings;
        let merged = self.merged_touch_layout();
        let mode = owned.mode;
        let aspect = self.touch_aspect();
        merged
            .into_iter()
            .filter(|entry| entry.owner == Some(mod_id))
            .map(|entry| {
                let spec = entry.spec.expect("a merged mod button keeps its spec");
                let placement =
                    effective_touch_placement(&entry.button, owned, mode, aspect);
                mod_api::TouchButtonView::new(
                    spec.id.clone(),
                    entry.button.key.clone(),
                    spec.label.clone(),
                    placement,
                    entry.button.key != mod_api::TOUCH_BUTTON_UNASSIGNED,
                )
            })
            .collect()
    }
    /// The touch surface's aspect (width / height): the renderer's, or 16/9 with
    /// no viewport yet, as `TouchControls::aspect` answers it.
    fn touch_aspect(&self) -> f32 {
        let [width, height] = self
            .renderer
            .as_ref()
            .map_or([1280, 720], |r| [r.config.width, r.config.height]);
        width as f32 / height as f32
    }
}

/// One button of the merged touch layout: the player's own, or a mod's.
struct MergedTouchButton<'a> {
    /// The owning mod's id; `None` for the player's own buttons.
    owner: Option<&'a str>,
    /// The registered spec; `None` for the player's own buttons.
    spec: Option<&'a TouchButtonSpec>,
    /// The button as drawn: the resolved key and the placements.
    button: CustomButton,
}

/// The player's saved buttons first, then the mods' registered buttons in
/// registration order, deduplicated by key token and capped at
/// [`MAX_TOUCH_BUTTONS`], never persisted. A bare key id is resolved to the token
/// the touch layer understands by `resolve` (the owning mod's mapping wins,
/// even when its id looks like a token); a literal token is taken as given only
/// when no mapping resolves. A button whose key cannot be resolved, or whose
/// token the layout does not know, is dropped.
fn merged_touch_buttons<'a>(
    owned: &TouchSettings,
    specs: &'a [(&'a str, TouchButtonSpec)],
    resolve: impl Fn(&str, &str) -> Option<String>,
) -> Vec<MergedTouchButton<'a>> {
    let mut merged: Vec<MergedTouchButton<'a>> = owned
        .custom_buttons
        .iter()
        .map(|button| MergedTouchButton {
            owner: None,
            spec: None,
            button: button.clone(),
        })
        .collect();
    for (owner, spec) in specs {
        if merged.len() >= MAX_TOUCH_BUTTONS {
            break;
        }
        // The owning mod's registered mapping resolves first, even when its id
        // looks like a token (`key.zoom`); a literal token is the fallback.
        let token = match resolve(owner, &spec.key) {
            Some(token) => token,
            None if spec.key_is_token() => spec.key.clone(),
            None => continue,
        };
        // The layout's backstop: a well-shaped token that names nothing is dropped.
        if !CustomButton::valid_token(&token) {
            continue;
        }
        // Two buttons firing one key would fight over it; the later one is dropped.
        // An unassigned button fires nothing, so it never conflicts.
        if token != mod_api::TOUCH_BUTTON_UNASSIGNED
            && merged.iter().any(|entry| entry.button.key == token)
        {
            continue;
        }
        let index = merged.len();
        let button = match &spec.placements {
            Some(placements) => CustomButton {
                key: token,
                layouts: [
                    to_render_placement(placements[0]),
                    to_render_placement(placements[1]),
                    to_render_placement(placements[2]),
                ],
            },
            None => CustomButton::new(token, index),
        };
        merged.push(MergedTouchButton {
            owner: Some(owner),
            spec: Some(spec),
            button,
        });
    }
    merged
}

fn to_render_placement(placement: mod_api::TouchPlacement) -> Placement {
    Placement {
        center: placement.center,
        size: placement.size,
        opacity: placement.opacity,
    }
}

/// A merged button's placement for the current mode: its saved placement,
/// mirrored for left hands, scaled by the player's button scale and kept on
/// screen, as `TouchControls` draws it.
fn effective_touch_placement(
    button: &CustomButton,
    owned: &TouchSettings,
    mode: LayoutMode,
    aspect: f32,
) -> mod_api::TouchPlacement {
    let mut placement = button.layouts[mode.index()];
    if owned.left_handed {
        placement.center[0] = 1.0 - placement.center[0];
    }
    // TouchControls::fit: shrink to the surface, then keep the centre on it.
    placement.size = (placement.size * owned.button_scale)
        .min(aspect)
        .min(1.0);
    let half = [placement.size / aspect / 2.0, placement.size / 2.0];
    placement.center[0] = placement.center[0].clamp(half[0], 1.0 - half[0]);
    placement.center[1] = placement.center[1].clamp(half[1], 1.0 - half[1]);
    mod_api::TouchPlacement::new(
        placement.center[0],
        placement.center[1],
        placement.size,
        placement.opacity,
    )
}

/// The mod API's mode for the layout's mode, in the same order.
fn touch_mode(mode: LayoutMode) -> mod_api::TouchMode {
    match mode {
        LayoutMode::Crosshair => mod_api::TouchMode::Crosshair,
        LayoutMode::Tap => mod_api::TouchMode::Tap,
        LayoutMode::Dpad => mod_api::TouchMode::Dpad,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player_button(key: &str) -> CustomButton {
        CustomButton {
            key: key.to_owned(),
            layouts: [Placement::new(0.5, 0.5, 0.1); 3],
        }
    }

    fn owned_with(buttons: Vec<CustomButton>) -> TouchSettings {
        TouchSettings {
            custom_buttons: buttons,
            ..Default::default()
        }
    }

    fn resolve_known(owner: &str, id: &str) -> Option<String> {
        // The player's current binding for the mod's mapping: rebound, not the default.
        match (owner, id) {
            ("first", "zoom") => Some("key.keyboard.x".to_owned()),
            ("first", "jump") => Some("key.keyboard.space".to_owned()),
            _ => None,
        }
    }

    #[test]
    fn player_buttons_come_first_and_mod_buttons_merge_in_order() {
        let owned = owned_with(vec![player_button("key.keyboard.p")]);
        let specs = [
            ("first", TouchButtonSpec::new("zoom", "zoom", "Zoom")),
            ("second", TouchButtonSpec::new("jump", "key.keyboard.space", "Jump")),
        ];
        let merged = merged_touch_buttons(&owned, &specs, resolve_known);
        let keys: Vec<_> = merged.iter().map(|entry| entry.button.key.as_str()).collect();
        assert_eq!(
            keys,
            ["key.keyboard.p", "key.keyboard.x", "key.keyboard.space"]
        );
        assert_eq!(merged[1].owner, Some("first"));
        assert_eq!(merged[2].owner, Some("second"));
    }

    #[test]
    fn a_bare_key_resolves_to_its_current_binding() {
        let owned = owned_with(vec![]);
        let specs = [("first", TouchButtonSpec::new("zoom", "zoom", "Zoom"))];
        let merged = merged_touch_buttons(&owned, &specs, resolve_known);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].button.key, "key.keyboard.x");
    }

    #[test]
    fn a_mapping_id_that_looks_like_a_token_resolves_to_its_mapping_first() {
        let owned = owned_with(vec![]);
        // `key.zoom` starts with `key.`, but it is this mod's mapping id (to
        // `key.keyboard.y`): the mapping wins over the literal-token reading,
        // which names nothing the layout knows.
        let specs = [("first", TouchButtonSpec::new("zoomer", "key.zoom", "Zoomer"))];
        let merged = merged_touch_buttons(&owned, &specs, |owner, id| {
            (owner == "first" && id == "key.zoom").then(|| "key.keyboard.y".to_owned())
        });
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].button.key, "key.keyboard.y");
        // With no such mapping the same key is a literal token, and dropped.
        let merged = merged_touch_buttons(&owned, &specs, |_, _| None);
        assert!(merged.is_empty());
    }

    #[test]
    fn a_button_whose_key_cannot_be_resolved_is_dropped() {
        let owned = owned_with(vec![]);
        let specs = [("first", TouchButtonSpec::new("gone", "gone", "Gone"))];
        let merged = merged_touch_buttons(&owned, &specs, resolve_known);
        assert!(merged.is_empty());
    }

    #[test]
    fn a_token_that_names_nothing_is_dropped() {
        let owned = owned_with(vec![]);
        let specs = [(
            "first",
            TouchButtonSpec::new("nope", "key.keyboard.zzz", "Nope"),
        )];
        let merged = merged_touch_buttons(&owned, &specs, resolve_known);
        assert!(merged.is_empty());
    }

    #[test]
    fn a_duplicate_key_keeps_only_the_first_button() {
        let owned = owned_with(vec![player_button("key.keyboard.x")]);
        let specs = [("first", TouchButtonSpec::new("zoom", "zoom", "Zoom"))];
        let merged = merged_touch_buttons(&owned, &specs, resolve_known);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].owner, None);
    }

    #[test]
    fn unassigned_buttons_never_conflict() {
        let owned = owned_with(vec![]);
        let specs = [
            (
                "first",
                TouchButtonSpec::new("spare", mod_api::TOUCH_BUTTON_UNASSIGNED, "Spare"),
            ),
            (
                "second",
                TouchButtonSpec::new("spare", mod_api::TOUCH_BUTTON_UNASSIGNED, "Spare"),
            ),
        ];
        let merged = merged_touch_buttons(&owned, &specs, resolve_known);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn the_merge_caps_at_32_buttons() {
        let owned = owned_with(vec![]);
        // Forty distinct keys the layout knows, so only the cap drops any.
        let keys = [
            "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p",
            "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "0", "1", "2", "3", "4", "5",
            "6", "7", "8", "9", "f1", "f2", "f3", "f4",
        ];
        let specs: Vec<(&str, TouchButtonSpec)> = keys
            .iter()
            .enumerate()
            .map(|(i, key)| {
                (
                    "first",
                    TouchButtonSpec::new(format!("b{i}"), format!("key.keyboard.{key}"), "B"),
                )
            })
            .collect();
        let merged = merged_touch_buttons(&owned, &specs, |_, _| None);
        assert_eq!(merged.len(), MAX_TOUCH_BUTTONS);
    }

    #[test]
    fn a_spec_keeps_its_placements_and_one_without_gets_a_grid_slot() {
        let owned = owned_with(vec![]);
        let placed = TouchButtonSpec::new("jump", "key.keyboard.space", "Jump").placements([
            mod_api::TouchPlacement::new(0.9, 0.8, 0.16, 0.65),
            mod_api::TouchPlacement::new(0.9, 0.8, 0.16, 0.65),
            mod_api::TouchPlacement::new(0.9, 0.78, 0.14, 0.65),
        ]);
        let unplaced = TouchButtonSpec::new("zoom", "zoom", "Zoom");
        let specs = [("first", placed), ("first", unplaced)];
        let merged = merged_touch_buttons(&owned, &specs, resolve_known);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].button.layouts[0].center, [0.9, 0.8]);
        assert_eq!(merged[0].button.layouts[2].center, [0.9, 0.78]);
        // One grid slot for all three modes, on screen.
        let slot = merged[1].button.layouts[0];
        assert_eq!(merged[1].button.layouts, [slot; 3]);
        assert!((0.0..=1.0).contains(&slot.center[0]));
        assert!((0.0..=1.0).contains(&slot.center[1]));
    }

    #[test]
    fn an_effective_placement_mirrors_for_left_hands_and_stays_on_screen() {
        let owned = TouchSettings {
            left_handed: true,
            button_scale: 1.0,
            ..Default::default()
        };
        let button = CustomButton {
            key: "key.keyboard.z".to_owned(),
            layouts: [Placement::new(0.8, 0.6, 0.2); 3],
        };
        let placement =
            effective_touch_placement(&button, &owned, LayoutMode::Crosshair, 16.0 / 9.0);
        // Mirrored: 1.0 - 0.8 is not exactly 0.2 in f32, so compare with a tolerance.
        assert!((placement.center[0] - 0.2).abs() < 1e-6, "{placement:?}");
        assert!((placement.center[1] - 0.6).abs() < 1e-6, "{placement:?}");
        assert_eq!(placement.size, 0.2);
        assert_eq!(placement.opacity, 0.65);

        let wide = CustomButton {
            key: "key.keyboard.z".to_owned(),
            layouts: [Placement::new(0.99, 0.5, 0.4); 3],
        };
        let placement = effective_touch_placement(&wide, &owned, LayoutMode::Crosshair, 16.0 / 9.0);
        // Mirrored to 0.01, then clamped to half the button's width from the edge.
        assert!(
            (placement.center[0] - 0.1125).abs() < 1e-6,
            "{placement:?}"
        );
        assert!((placement.center[1] - 0.5).abs() < 1e-6, "{placement:?}");
    }

    #[test]
    fn the_modes_map_in_order() {
        assert_eq!(touch_mode(LayoutMode::Crosshair), mod_api::TouchMode::Crosshair);
        assert_eq!(touch_mode(LayoutMode::Tap), mod_api::TouchMode::Tap);
        assert_eq!(touch_mode(LayoutMode::Dpad), mod_api::TouchMode::Dpad);
    }
}
