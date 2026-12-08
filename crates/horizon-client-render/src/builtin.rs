//! Optional built-in shader effects: the registry every other part reads from.
//!
//! An effect is described here once (id, texts, settings, prerequisites, order, kind);
//! `Graphics` stores its values, `graphics_ui` builds its rows, and the renderer resolves
//! the registry against the frame. Adding an effect touches this file, its stages or pass,
//! and its tests, not the settings parser or the UI.
//!
//! Design: `docs/design/builtin-shaders.md`.

use std::ops::RangeInclusive;

use crate::graphics::Graphics;
use crate::graphics_style::Cost;

pub mod bloom;

/// Where an effect's picture comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Embedded shader stages, validated and drawn through the shader API.
    Pack,
    /// A pass owned by the renderer.
    Native,
}

/// What the frame must offer before an effect may run. Each has a language key for the
/// reason shown when it is unmet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requirement {
    /// The frame is `Rgba16Float` (HDR on a capable device).
    FloatFrame,
    /// The world depth is this frame's, not a previous one kept on a synthetic TFR frame.
    DepthReadable,
    /// No active shader pack owns this dimension's world post chain.
    NoWorldOverridePack,
    /// A world frame is drawn, not the title screen.
    NotTitle,
}

impl Requirement {
    /// Why the effect cannot run, shown in its row.
    pub fn reason(self) -> &'static str {
        match self {
            Self::FloatFrame => "Needs HDR's float frame.",
            Self::DepthReadable => "Waits for a fully drawn frame.",
            Self::NoWorldOverridePack => "A shader pack draws the world.",
            Self::NotTitle => "Only in a world.",
        }
    }
}

/// One setting of an effect: a slider over a range with a step.
#[derive(Clone, Debug)]
pub struct EffectSetting {
    /// Stable key under the effect id: `bloom.intensity`.
    pub key: &'static str,
    pub label: &'static str,
    pub about: &'static str,
    pub range: RangeInclusive<f32>,
    pub step: f32,
    pub default: f32,
}

/// One built-in effect.
#[derive(Clone, Copy, Debug)]
pub struct BuiltinEffect {
    /// Stable id, the root of its settings keys.
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    /// The group its rows sit in, on the Shaders page.
    pub group: &'static str,
    pub cost: Cost,
    pub requires: &'static [Requirement],
    /// Frame order among built-ins; lower runs first.
    pub order: u32,
    pub kind: Kind,
    pub settings: &'static [EffectSetting],
}

impl BuiltinEffect {
    /// The setting named `key`, if it has one.
    pub fn setting(&self, key: &str) -> Option<&'static EffectSetting> {
        self.settings.iter().find(|s| s.key == key)
    }

    /// The value to clamp `raw` to for the setting `key`: the switch for no key is 0..=1,
    /// a setting its declared range.
    pub fn clamp(&self, key: Option<&str>, raw: f32) -> f32 {
        match key.and_then(|k| self.setting(k)) {
            Some(s) => raw.clamp(*s.range.start(), *s.range.end()),
            None => raw.clamp(0.0, 1.0),
        }
    }
}

/// Bloom: threshold, blur and add the bright parts of the picture.
pub static BLOOM: BuiltinEffect = BuiltinEffect {
    id: "bloom",
    name: "Bloom",
    about: "Glows the bright parts of the picture.",
    group: "Built-in effects",
    cost: Cost::Medium,
    requires: &[Requirement::NotTitle],
    order: 20,
    kind: Kind::Pack,
    settings: &[
        EffectSetting {
            key: "intensity",
            label: "Bloom Intensity",
            about: "How strong the glow is.",
            range: 0.0..=3.0,
            step: 0.05,
            default: 0.3,
        },
        EffectSetting {
            key: "radius",
            label: "Bloom Radius",
            about: "How wide the glow spreads.",
            range: 0.5..=4.0,
            step: 0.05,
            default: 2.45,
        },
        EffectSetting {
            key: "levels",
            label: "Bloom Levels",
            about: "How many blur passes it takes.",
            range: 2.0..=7.0,
            step: 1.0,
            default: 7.0,
        },
        EffectSetting {
            key: "threshold",
            label: "Bloom Threshold",
            about: "How bright a pixel must be to glow.",
            range: 0.0..=1.0,
            step: 0.01,
            default: 0.05,
        },
    ],
};

/// God rays: light shafts marching from the sun or moon through the depth buffer.
pub static GOD_RAYS: BuiltinEffect = BuiltinEffect {
    id: "god_rays",
    name: "God Rays",
    about: "Light shafts from the sun or moon.",
    group: "Built-in effects",
    cost: Cost::Medium,
    requires: &[
        Requirement::NotTitle,
        Requirement::DepthReadable,
        Requirement::NoWorldOverridePack,
    ],
    order: 10,
    kind: Kind::Native,
    settings: &[
        EffectSetting {
            key: "intensity",
            label: "God Rays Intensity",
            about: "How strong the light shafts are.",
            range: 0.0..=3.0,
            step: 0.05,
            default: 0.5,
        },
        EffectSetting {
            key: "samples",
            label: "God Rays Samples",
            about: "Steps along each shaft; more is smoother and slower.",
            range: 8.0..=32.0,
            step: 1.0,
            default: 13.0,
        },
        EffectSetting {
            key: "max_distance",
            label: "God Rays Distance",
            about: "How far a shaft reaches, in blocks.",
            range: 16.0..=384.0,
            step: 16.0,
            default: 144.0,
        },
    ],
};

/// Every built-in effect, in registry order.
pub static EFFECTS: &[BuiltinEffect] = &[GOD_RAYS, BLOOM];

/// The effect with `id`.
pub fn effect(id: &str) -> Option<&'static BuiltinEffect> {
    EFFECTS.iter().find(|e| e.id == id)
}

/// The registry default of effect `id`'s setting `key` (0 if it has none).
pub fn default_of(id: &str, key: &str) -> f32 {
    effect(id)
        .and_then(|e| e.setting(key))
        .map_or(0.0, |s| s.default)
}

/// What the frame offers this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GateCtx {
    pub float_frame: bool,
    /// False on a synthetic TFR frame, whose depth target still holds the previous real frame.
    pub world_depth_current: bool,
    /// An active pack owns this dimension's world post chain.
    pub pack_owns_post: bool,
    pub title: bool,
}

/// The first requirement `requires` that `ctx` does not meet.
pub fn unmet(requires: &[Requirement], ctx: GateCtx) -> Option<Requirement> {
    requires.iter().copied().find(|r| match r {
        Requirement::FloatFrame => !ctx.float_frame,
        Requirement::DepthReadable => !ctx.world_depth_current,
        Requirement::NoWorldOverridePack => ctx.pack_owns_post,
        Requirement::NotTitle => ctx.title,
    })
}

/// Whether built-in effects run on this frame: a real world frame. A frame that frame
/// generation made carries its real frame's effects already, and the title screen has no world.
pub fn runs(real: bool, title: bool, gui_only: bool) -> bool {
    real && !title && !gui_only
}

/// Bloom's values for this configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BloomConfig {
    pub enabled: bool,
    pub intensity: f32,
    pub radius: f32,
    pub levels: u32,
    pub threshold: f32,
}

impl BloomConfig {
    pub fn read(g: &Graphics) -> Self {
        Self {
            enabled: g.builtin_on("bloom"),
            intensity: g.builtin_value("bloom", "intensity"),
            radius: g.builtin_value("bloom", "radius"),
            levels: g.builtin_value("bloom", "levels") as u32,
            threshold: g.builtin_value("bloom", "threshold"),
        }
    }
}

/// God rays' values for this configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GodRaysConfig {
    pub enabled: bool,
    pub intensity: f32,
    pub samples: u32,
    pub max_distance: f32,
}

impl GodRaysConfig {
    pub fn read(g: &Graphics) -> Self {
        Self {
            enabled: g.builtin_on("god_rays"),
            intensity: g.builtin_value("god_rays", "intensity"),
            samples: g.builtin_value("god_rays", "samples") as u32,
            max_distance: g.builtin_value("god_rays", "max_distance"),
        }
    }
}

/// Every effect's values, for the renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BuiltinConfig {
    pub bloom: BloomConfig,
    pub god_rays: GodRaysConfig,
}

impl BuiltinConfig {
    pub fn read(g: &Graphics) -> Self {
        Self {
            bloom: BloomConfig::read(g),
            god_rays: GodRaysConfig::read(g),
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.bloom.enabled || self.god_rays.enabled
    }
}

impl Default for BloomConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: default_of("bloom", "intensity"),
            radius: default_of("bloom", "radius"),
            levels: default_of("bloom", "levels") as u32,
            threshold: default_of("bloom", "threshold"),
        }
    }
}

impl Default for GodRaysConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: default_of("god_rays", "intensity"),
            samples: default_of("god_rays", "samples") as u32,
            max_distance: default_of("god_rays", "max_distance"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_effect_has_unique_ids_and_in_range_defaults() {
        let mut ids = std::collections::BTreeSet::new();
        for e in EFFECTS {
            assert!(ids.insert(e.id), "duplicate effect id {}", e.id);
            assert!(!e.name.is_empty() && !e.about.is_empty());
            let mut keys = std::collections::BTreeSet::new();
            for s in e.settings {
                assert!(keys.insert(s.key), "{} repeats {}", e.id, s.key);
                assert!(s.range.contains(&s.default), "{} {}", e.id, s.key);
                assert!(s.step > 0.0);
            }
        }
    }

    #[test]
    fn effects_run_on_real_world_frames_only() {
        assert!(runs(true, false, false));
        // A frame generation made frame already carries its real frame's effects.
        assert!(!runs(false, false, false));
        assert!(!runs(true, true, false));
        assert!(!runs(true, false, true));
    }

    #[test]
    fn gate_skips_depth_effects_on_a_synthetic_frame() {
        let ctx = GateCtx {
            float_frame: true,
            world_depth_current: false,
            pack_owns_post: false,
            title: false,
        };
        assert_eq!(
            unmet(&[Requirement::DepthReadable], ctx),
            Some(Requirement::DepthReadable)
        );
        let all_ok = GateCtx {
            world_depth_current: true,
            ..ctx
        };
        assert_eq!(unmet(&[Requirement::DepthReadable], all_ok), None);
    }

    #[test]
    fn gate_skips_behind_a_world_post_pack_and_outside_a_world() {
        let ctx = GateCtx {
            float_frame: true,
            world_depth_current: true,
            pack_owns_post: true,
            title: false,
        };
        assert_eq!(
            unmet(&[Requirement::NoWorldOverridePack], ctx),
            Some(Requirement::NoWorldOverridePack)
        );
        let title = GateCtx {
            pack_owns_post: false,
            title: true,
            ..ctx
        };
        assert_eq!(
            unmet(&[Requirement::NotTitle], title),
            Some(Requirement::NotTitle)
        );
    }

    #[test]
    fn an_effect_clamps_the_switch_and_its_settings() {
        let bloom = effect("bloom").unwrap();
        assert_eq!(bloom.clamp(None, 5.0), 1.0);
        assert_eq!(bloom.clamp(Some("radius"), 99.0), 4.0);
        assert_eq!(bloom.clamp(Some("radius"), 0.0), 0.5);
        assert_eq!(bloom.clamp(Some("unknown"), -2.0), 0.0);
    }
}
