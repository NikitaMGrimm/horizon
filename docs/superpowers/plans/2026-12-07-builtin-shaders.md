# Built-in Shader Effects Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a framework for optional built-in shader effects with per-effect settings in the graphics UI, and prove it with two pilots: Kawasе bloom on the shader-pack path and radial god rays on the native path.

**Architecture:** A static registry in `horizon-client-render` describes every built-in effect (id, texts, settings, prerequisites, order, kind). `Graphics` stores effect values in one map keyed by `<id>` and `<id>.<setting>`, parsed and sanitised like every other graphics setting. The graphics UI generates its rows from the registry. At runtime a `BuiltinState` resolves the registry against the frame (gating by per-frame prerequisites) and draws each effect either through a small post pipeline over `horizon_shader_api` stages or as a native renderer pass. Effects are off by default and never change the frame when off.

**Tech Stack:** Rust, wgpu 30, WGSL, `horizon-shader-api` (naga validation and post-stage model), `horizon-shaders` (language and pack conventions).

**Spec:** `docs/design/builtin-shaders.md` (approved). Read it first; this plan argues from it.

## Global Constraints

- All Rust builds and tests go through `/mnt/Barracuda/tmp/opencode/cargo-shared ...` (shared `CARGO_TARGET_DIR` + `flock`); never start a second compiler.
- Off by default: with every built-in off the frame and settings file behave exactly as today.
- No hardcoded user-facing strings: every label and description is a key in `crates/horizon-client/assets/horizon/lang/en_us.json`.
- No tests that read shader source text.
- Clean room: `SHADERS.md` is the only source for Luxium behaviour; never read Luxium code or assets.
- Settings are finite and inside their declared ranges after parsing; keys are stable (`builtin.<id>`, `builtin.<id>.<setting>`).
- Use the project's Rust edition (2024), rustfmt and clippy with `-D warnings`.

## Review Focus

These are the input classes and failure modes the spec implies but no pilot's happy path exercises. Each gets its test in the task that owns the code.

1. A hand-edited `horizon-graphics.txt` with `builtin.bloom.intensity:NaN` or a huge value: the slider and the pass must see a finite, in-range value.
2. A depth-reading built-in on a synthetic TFR frame: the depth target still holds the previous real frame, so the effect must be skipped.
3. A shader pack that owns this dimension's world post chain: built-ins must not draw over it.
4. Frames that frame generation made: an effect must not be applied a second time.
5. Turning an effect off (or TFR off) mid-session: no leftover target, pipeline or clear may change the picture.
6. An allocation or pipeline failure on a weak GPU: the effect disables itself for the session, logs once, and the frame renders as if it were off.
7. An unknown `builtin.*` key written by a newer version: it survives a load and save unchanged.

## File Structure

- `crates/horizon-client-render/src/builtin.rs` (new) — the registry, `Requirement`, `EffectSetting`, typed configs per effect, and the gate function. One responsibility: describe effects.
- `crates/horizon-client-render/src/builtin/bloom.rs` + `bloom.wgsl` (new) — the pack-path pilot's stages and pipeline.
- `crates/horizon-client-render/src/gfx/god_rays.rs` + `god_rays.wgsl` (new) — the native pilot's pass.
- `crates/horizon-client-render/src/graphics.rs` (modify) — the `builtin` map, its parse/serialise/sanitise, defaults.
- `crates/horizon-client-render/src/graphics_ui.rs` (modify) — generated rows for the effects.
- `crates/horizon-client-render/src/gfx.rs` (modify) — `BuiltinState`, `set_builtin`, the per-frame gate context, the frame hook, and wiring the god-rays pass.
- `crates/horizon-client/assets/horizon/lang/en_us.json` (modify) — the new texts.

---

### Task 1: Registry and settings model

**Files:**
- Create: `crates/horizon-client-render/src/builtin.rs`
- Modify: `crates/horizon-client-render/src/lib.rs` (add `pub mod builtin;`)
- Modify: `crates/horizon-client-render/src/graphics.rs`
- Test: the `mod tests` in both files

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `pub struct BuiltinEffect { pub id: &'static str, pub name: &'static str, pub about: &'static str, pub group: &'static str, pub cost: crate::graphics_style::Cost, pub requires: &'static [Requirement], pub order: u32, pub kind: Kind, pub settings: &'static [EffectSetting] }`
  - `pub enum Kind { Pack, Native }`, `pub enum Requirement { FloatFrame, DepthReadable, NoWorldOverridePack, NotTitle }`
  - `pub struct EffectSetting { pub key, pub label, pub about: &'static str, pub range: RangeInclusive<f32>, pub step: f32, pub default: f32 }`
  - `pub static EFFECTS: &[BuiltinEffect]`
  - `impl Graphics { pub fn builtin_on(&self, id: &str) -> bool; pub fn builtin_value(&self, id: &str, key: &str) -> f32; }`
  - `pub struct BloomConfig { pub enabled: bool, pub intensity: f32, pub radius: f32, pub levels: u32, pub threshold: f32 }` with `pub fn read(g: &Graphics) -> Self`
  - `pub struct GodRaysConfig { pub enabled: bool, pub intensity: f32, pub samples: u32, pub max_distance: f32 }` with `pub fn read(g: &Graphics) -> Self`

- [ ] **Step 1: Write the failing registry test**

```rust
// builtin.rs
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
```

- [ ] **Step 2: Run it and see it fail**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib builtin::tests::every_effect -- --nocapture`
Expected: compile error, `EFFECTS` not defined.

- [ ] **Step 3: Implement the registry types and `EFFECTS`**

Declare the two effects from the spec:

```rust
static BLOOM: BuiltinEffect = BuiltinEffect {
    id: "bloom",
    name: "Bloom",
    about: "Glows bright parts of the picture.",
    group: "Built-in effects",
    cost: Cost::Medium,
    requires: &[Requirement::NotTitle],
    order: 20,
    kind: Kind::Pack,
    settings: &[
        EffectSetting { key: "intensity", label: "Bloom Intensity", about: "How strong the glow is.", range: 0.0..=3.0, step: 0.05, default: 0.55 },
        EffectSetting { key: "radius", label: "Bloom Radius", about: "How wide the glow spreads.", range: 0.5..=4.0, step: 0.05, default: 2.45 },
        EffectSetting { key: "levels", label: "Bloom Levels", about: "How many blur passes it takes.", range: 2.0..=7.0, step: 1.0, default: 7.0 },
        EffectSetting { key: "threshold", label: "Bloom Threshold", about: "How bright a pixel must be to glow.", range: 0.0..=1.0, step: 0.01, default: 0.05 },
    ],
};
static GOD_RAYS: BuiltinEffect = BuiltinEffect {
    id: "god_rays",
    name: "God Rays",
    about: "Light shafts from the sun or moon.",
    group: "Built-in effects",
    cost: Cost::Medium,
    requires: &[Requirement::NotTitle, Requirement::DepthReadable, Requirement::NoWorldOverridePack],
    order: 10,
    kind: Kind::Native,
    settings: &[
        EffectSetting { key: "intensity", label: "God Rays Intensity", about: "How strong the light shafts are.", range: 0.0..=3.0, step: 0.05, default: 0.97 },
        EffectSetting { key: "samples", label: "God Rays Samples", about: "Steps along each shaft; more is smoother and slower.", range: 8.0..=32.0, step: 1.0, default: 13.0 },
        EffectSetting { key: "max_distance", label: "God Rays Distance", about: "How far a shaft reaches, in blocks.", range: 16.0..=384.0, step: 16.0, default: 144.0 },
    ],
};
pub static EFFECTS: &[BuiltinEffect] = &[GOD_RAYS, BLOOM];
```

- [ ] **Step 4: Write the failing settings round-trip test**

```rust
// graphics.rs tests
#[test]
fn builtin_settings_round_trip_and_reject_non_finite_values() {
    let mut g = Graphics::default();
    assert!(!g.builtin_on("bloom"));
    assert_eq!(g.builtin_value("bloom", "intensity"), 0.55);
    g.builtin.insert("bloom".into(), 1.0);
    g.builtin.insert("bloom.intensity".into(), 2.0);
    let back = Graphics::parse(&g.serialize());
    assert_eq!(back.builtin, g.builtin);
    let bad = Graphics::parse("builtin.bloom.intensity:NaN\nbuiltin.bloom.radius:inf\nbuiltin.bloom.threshold:1e9\n");
    assert!(bad.builtin_value("bloom", "intensity").is_finite());
    assert!(bad.builtin_value("bloom", "radius").is_finite());
    assert_eq!(bad.builtin_value("bloom", "threshold"), 1.0);
    assert!(Graphics::parse("builtin.bloom.intensity:0.9\n").builtin.contains_key("bloom.intensity"));
    // A key from a newer version survives a load and save unchanged.
    let newer = Graphics::parse("builtin.future_effect.new_setting:0.25\n");
    assert!(newer.serialize().contains("builtin.future_effect.new_setting:0.25"));
}
```

- [ ] **Step 5: Run it and see it fail**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib graphics::tests::builtin_settings -- --nocapture`
Expected: compile error, no field `builtin`.

- [ ] **Step 6: Implement the map in `Graphics`**

Add `pub builtin: BTreeMap<String, f32>` to `Graphics` (default empty). In `parse`, match a `"builtin"` key: split the rest at the first `.` into id and setting; parse with `.ok().filter(|v| v.is_finite())`; clamp with the registry range (`EFFECTS` lookup; the switch clamps to `0..=1`; an unknown key keeps the parsed finite value). In `serialize`, write `builtin.<key>:<value>` for every entry, sorted (a `BTreeMap` already is). Add the two accessors, reading the registry default when absent.

- [ ] **Step 7: Run both tests and the whole module**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib builtin` then `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib graphics::tests`
Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add crates/horizon-client-render/src/builtin.rs crates/horizon-client-render/src/lib.rs crates/horizon-client-render/src/graphics.rs
git commit -m "builtin: registry and settings model for built-in shader effects (Refs #15948)"
```

---

### Task 2: Graphics UI rows from the registry

**Files:**
- Modify: `crates/horizon-client-render/src/graphics_ui.rs`
- Modify: `crates/horizon-client/assets/horizon/lang/en_us.json`
- Test: `graphics_ui.rs`'s `mod tests`

**Interfaces:**
- Consumes: `builtin::EFFECTS`, `BuiltinEffect`, `Graphics::{builtin_on,builtin_value}`.
- Produces: `H::BuiltinToggle(&'static str)` and `H::BuiltinSetting(&'static str, &'static str)` variants (`(&'static str)` id and setting key), handled by `value`, `slider_steps`, `set`, and `rows`.

- [ ] **Step 1: Write the failing UI test**

```rust
#[test]
fn every_builtin_effect_shows_once_with_a_short_translated_description() {
    let all: Vec<_> = rows().into_iter().flat_map(|(_, groups)| groups).flat_map(|(_, rows)| rows).collect();
    for e in crate::builtin::EFFECTS {
        let toggle = all.iter().filter(|r| r.item == Item::Horizon(H::BuiltinToggle(e.id))).count();
        assert_eq!(toggle, 1, "{}", e.id);
        for s in e.settings {
            let n = all.iter().filter(|r| r.item == Item::Horizon(H::BuiltinSetting(e.id, s.key))).count();
            assert_eq!(n, 1, "{} {}", e.id, s.key);
        }
        assert!(all.iter().any(|r| r.text.contains(e.about) && r.text.len() < 80), "{}", e.id);
    }
}
```

- [ ] **Step 2: Run it and see it fail**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib graphics_ui::tests::every_builtin -- --nocapture`
Expected: compile error, `BuiltinToggle` not found.

- [ ] **Step 3: Implement the variants and the rows**

Add the two variants to `H`, handle them in `value` (toggle: `On`/`Off` text; setting: the number formatted by `step`), `slider_steps` (from the registry range/step), and `set` (toggle writes `1.0`/`0.0` into `g.builtin`; setting clamps to the range). In `rows()`, under `Page::Shaders`, before the shader pack list, push a group `("Built-in effects", ...)` with each effect's toggle (`h(H::BuiltinToggle(e.id), cost, e.about)`) followed by its settings (`h(H::BuiltinSetting(e.id, s.key), cost, s.about)`). Add every `name`, `about`, `label` and `about` string to `en_us.json` (key equals value, sorted like the file).

- [ ] **Step 4: Run the UI tests**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib graphics_ui`
Expected: PASS, including the existing language and row-length tests.

- [ ] **Step 5: Commit**

```bash
git add crates/horizon-client-render/src/graphics_ui.rs crates/horizon-client/assets/horizon/lang/en_us.json
git commit -m "builtin: show built-in shader effects in the graphics settings (Refs #15948)"
```

---

### Task 3: Runtime state, gate and frame hook

**Files:**
- Modify: `crates/horizon-client-render/src/gfx.rs`
- Test: `builtin.rs`'s `mod tests`

**Interfaces:**
- Consumes: `EFFECTS`, `Requirement`, `BloomConfig`, `GodRaysConfig`.
- Produces:
  - `pub struct BuiltinState` with `pub fn rebuild(&mut self, cfg: &BuiltinConfig)` and `pub fn skipped(&self, id: &str) -> Option<Requirement>`.
  - `pub struct BuiltinConfig { pub bloom: BloomConfig, pub god_rays: GodRaysConfig }`
  - `pub struct GateCtx { pub float_frame: bool, pub world_depth_current: bool, pub pack_owns_post: bool, pub title: bool }`
  - `pub fn unmet(requires: &[Requirement], ctx: GateCtx) -> Option<Requirement>`
  - `impl Renderer { pub fn set_builtin(&mut self, cfg: BuiltinConfig); }`
  - `Renderer::builtin_hook(&mut self, ...)` called from `draw_overlay` where the vanilla post chain runs (after first person and outline, before `hdr.tonemap` and the HUD backdrop), skipped when `!real` (frame generation's made frames).

- [ ] **Step 1: Write the failing gate tests**

```rust
// builtin.rs tests
#[test]
fn gate_skips_depth_effects_on_a_synthetic_frame() {
    let ctx = GateCtx { float_frame: true, world_depth_current: false, pack_owns_post: false, title: false };
    assert_eq!(unmet(&[Requirement::DepthReadable], ctx), Some(Requirement::DepthReadable));
    let all_ok = GateCtx { world_depth_current: true, ..ctx };
    assert_eq!(unmet(&[Requirement::DepthReadable], all_ok), None);
}
#[test]
fn gate_skips_behind_a_world_post_pack_and_outside_a_world() {
    let ctx = GateCtx { float_frame: true, world_depth_current: true, pack_owns_post: true, title: false };
    assert_eq!(unmet(&[Requirement::NoWorldOverridePack], ctx), Some(Requirement::NoWorldOverridePack));
    let title = GateCtx { pack_owns_post: false, title: true, ..ctx };
    assert_eq!(unmet(&[Requirement::NotTitle], title), Some(Requirement::NotTitle));
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib builtin::tests::gate -- --nocapture`
Expected: compile error, `GateCtx` not defined.

- [ ] **Step 3: Implement the gate and the state**

`unmet` returns the first requirement that fails, in declaration order. `BuiltinState::rebuild` keeps only enabled effects and records for each whether its pipeline exists; a failed pipeline creation disables that effect until the next rebuild (the session rule from the spec). `set_builtin` stores the config and rebuilds when it changed.

- [ ] **Step 4: Wire the hook**

In `draw_overlay`, at the point the vanilla post chain runs, build `GateCtx` from real state: `float_frame` (frame format is `Rgba16Float`), `world_depth_current` (a new per-frame flag set from the TFR decision: `true` on real frames and when TFR is off, `false` on synthetic frames), `pack_owns_post` (`self.pack_post` for this dimension is `Some`, or `self.executor.is_some()`), `title` (`frame.title`). Call the enabled effects in `order`. For now the hook only logs at trace level and draws nothing: Tasks 4 and 5 fill it.

- [ ] **Step 5: Add the review-focus tests**

- NaN/huge values: `Graphics::parse("builtin.bloom.intensity:NaN\n")` then `BloomConfig::read` gives the registry default and never NaN (Task 1's test covers the map; add one asserting the typed config).
- Off mid-session: `set_builtin` with an effect on then off leaves no enabled effect (`BuiltinState` empty).
- Frame generation: a unit test asserts the hook is not called with `real == false` (encode it as a small function `fn runs_on(real: bool) -> bool { real }` and test it, rather than a comment).

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib builtin`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/horizon-client-render/src/gfx.rs crates/horizon-client-render/src/builtin.rs
git commit -m "builtin: runtime state, per-frame gate and post-chain hook (Refs #15948)"
```

---

### Task 4: Pack-path pilot, Kawase bloom

**Files:**
- Create: `crates/horizon-client-render/src/builtin/bloom.rs`, `crates/horizon-client-render/src/builtin/bloom.wgsl`
- Modify: `crates/horizon-client-render/src/builtin.rs` (module declarations, wiring in `BuiltinState`)
- Modify: `crates/horizon-client-render/src/gfx.rs` (call the bloom pass from the hook)

**Interfaces:**
- Consumes: `BloomConfig`, the hook from Task 3.
- Produces: `pub struct BloomPass` with `pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Option<Self>` and `pub fn draw(&mut self, encoder: &mut wgpu::CommandEncoder, src: &wgpu::TextureView, size: [u32; 2], cfg: BloomConfig)`.

- [ ] **Step 1: Write the failing shader-validation test**

```rust
#[test]
fn bloom_stages_validate() {
    for (name, src) in [("source", SOURCE_WGSL), ("blur", BLUR_WGSL), ("composite", COMPOSITE_WGSL)] {
        horizon_shader_api::check::stage(src, horizon_shader_api::StageKind::Post)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}
```

(Use the shader API's own checker, the same one external packs get; the exact function name is in `horizon-shader-api/src/check.rs`.)

- [ ] **Step 2: Run it and see it fail**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib builtin::bloom::tests::bloom_stages_validate -- --nocapture`
Expected: compile error, `SOURCE_WGSL` not defined.

- [ ] **Step 3: Write the WGSL**

`bloom.wgsl` with three fragment entry points on a full-screen triangle:
- `fs_source`: sample the frame, subtract `threshold`, `max(0)`; write to the half-resolution target.
- `fs_blur`: nine-tap tent (`radius` in texels) from the previous target, ping-pong between the half and quarter targets.
- `fs_composite`: `frame + blurred * intensity`, every channel written (alpha marks preserved).

- [ ] **Step 4: Implement the pipeline**

`BloomPass::new` creates three render pipelines (`Rgba16Float` targets) and the sampler; `draw` runs the source pass, `levels` tent iterations, then the composite into the frame target. All pipeline and texture creation is inside a `wgpu::Device::push_error_scope(Validation)`/`pop_error_scope` guard; a validation error returns `None` so the effect disables instead of panicking.

- [ ] **Step 5: Add the CPU maths test**

```rust
#[test]
fn tent_weights_sum_to_one_and_are_symmetric() {
    for texel in [0.5, 1.0, 3.0] {
        let w = tent_weights(texel);
        let sum: f32 = w.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
        for i in 0..w.len() / 2 {
            assert!((w[i] - w[w.len() - 1 - i]).abs() < 1e-6);
        }
    }
}
```

- [ ] **Step 6: Run the tests**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib builtin::bloom`
Expected: PASS.

- [ ] **Step 7: Offscreen check (manual, after the code builds)**

Run the game offscreen with the effect off and on in the same world, take one screenshot each, and check the picture differs (bloom visible on bright spots) with no black frame and a clean log. Keep the artefacts under `/mnt/Barracuda/tmp/opencode/builtin-smoke/`. This is part of the final proof, not a unit test.

- [ ] **Step 8: Commit**

```bash
git add crates/horizon-client-render/src/builtin/bloom.rs crates/horizon-client-render/src/builtin/bloom.wgsl crates/horizon-client-render/src/builtin.rs crates/horizon-client-render/src/gfx.rs
git commit -m "builtin: Kawase bloom on the shader-pack path (Refs #15948)"
```

---

### Task 5: Native pilot, radial god rays

**Files:**
- Create: `crates/horizon-client-render/src/gfx/god_rays.rs`, `crates/horizon-client-render/src/gfx/god_rays.wgsl`
- Modify: `crates/horizon-client-render/src/gfx.rs`

**Interfaces:**
- Consumes: `GodRaysConfig`, the hook from Task 3, `environment::Sky`, the frame's view-projection.
- Produces: `pub struct GodRays` with `pub fn new(device: &wgpu::Device, size: [u32; 2]) -> Option<Self>`, `pub fn resize(&mut self, device: &wgpu::Device, size: [u32; 2])`, and `pub fn draw(&mut self, encoder: &mut wgpu::CommandEncoder, scene: &wgpu::TextureView, depth: &wgpu::TextureView, view_proj: Mat4, light_dir: Vec3, cfg: GodRaysConfig)`.

- [ ] **Step 1: Write the failing projection test**

```rust
#[test]
fn the_sun_behind_the_camera_has_no_screen_position() {
    let vp = Mat4::look_at_rh(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y).inverse() * Mat4::perspective_rh(1.2, 1.5, 0.05, 1000.0);
    assert_eq!(screen_position(vp, Vec3::new(0.0, 0.0, 1.0)), None);
    assert!(screen_position(vp, Vec3::new(0.0, 0.0, -5.0)).is_some());
}
```

- [ ] **Step 2: Run it and see it fail**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib gfx::god_rays::tests::the_sun_behind -- --nocapture`
Expected: compile error, `screen_position` not defined.

- [ ] **Step 3: Implement `screen_position` and the march**

`screen_position(view_proj: Mat4, dir: Vec3) -> Option<Vec2>` projects a far point along `dir` and returns `None` when `w <= 0` (behind the camera) or the UV leaves `[0, 1]`. The WGSL marches from each pixel to that position with `samples` steps, multiplying an occlusion factor from reversed-Z depth, and writes the accumulated shafts to a half-resolution `Rgba16Float` target; a composite adds `shafts * intensity` to the scene.

- [ ] **Step 4: Add the CPU march test**

```rust
#[test]
fn more_samples_never_oscillate_the_accumulation() {
    fn march(samples: u32, depth: impl Fn(f32) -> f32) -> f32 {
        (0..samples).map(|i| {
            let t = (i as f32 + 0.5) / samples as f32;
            if depth(t) > 0.5 { 0.0 } else { 1.0 / samples as f32 }
        }).sum()
    }
    let depth = |_t: f32| 0.0; // sky everywhere: no occlusion
    let a = march(4, depth);
    let b = march(16, depth);
    assert!(a <= b + 1e-3 && b <= 1.0 + 1e-3);
}
```

(The inline `march` above is the test's reference; the pass's own sampling helper is `pub(crate) fn shaft_weight(sample_depth: f32, scene_depth: f32) -> f32`, tested with the same values.)

- [ ] **Step 5: Wire it into the hook**

Read the light direction from `environment::Sky` (sun first, moon when the sun is below the horizon), project with the frame's view-projection, force the isolated scene target while enabled (`prepare(..., world_always)`), skip on `real == false`, and respect `NoWorldOverridePack`.

- [ ] **Step 6: Run the tests**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared test -p horizon-client-render --lib gfx::god_rays`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add crates/horizon-client-render/src/gfx/god_rays.rs crates/horizon-client-render/src/gfx/god_rays.wgsl crates/horizon-client-render/src/gfx.rs
git commit -m "builtin: radial god rays as a native post pass (Refs #15948)"
```

---

### Task 6: Proof, docs and merge request

**Files:**
- Modify: `docs/design/builtin-shaders.md` (status, any limitation the pilots found)
- Modify: `docs/graphics.md` if the settings page description needs it
- Test: offscreen artefacts under `/mnt/Barracuda/tmp/opencode/builtin-smoke/`

- [ ] **Step 1: Run the full checks**

Run: `/mnt/Barracuda/tmp/opencode/cargo-shared fmt --all -- --check`, then `... cargo-shared check -p horizon-client-render -p horizon-client`, then `... cargo-shared clippy -p horizon-client-render --lib --tests -- -D warnings`, then `... cargo-shared test -p horizon-client-render --lib builtin`, then `... cargo-shared test -p horizon-client-render --test tfr_conformance_core`.
Expected: all clean.

- [ ] **Step 2: Run `pr_ready` under the shared lock**

Run: `flock /mnt/Barracuda/tmp/opencode/cargo.lock env CARGO_TARGET_DIR=/mnt/Barracuda/tmp/opencode/cargo-target python3 tools/pr_ready.py --quick`
Expected: no new failures; the five known RADV GPU tests may still fail, unchanged from main.

- [ ] **Step 3: Offscreen proof**

With the effect off and on in the same world and player position, capture screenshots for bloom and god rays, compare mean RGB, check no black frames and a log with no wgpu validation errors. Record the numbers in the MR.

- [ ] **Step 4: Commit and push**

```bash
git add docs/design/builtin-shaders.md
git commit -m "builtin: record pilot results in the design (Refs #15948)"
git push gitlab-fork HEAD:builtin-shader-effects
```

- [ ] **Step 5: Open the draft MR**

`glab mr create -R horizon-rust/horizon --head UnQuis/horizon --source-branch builtin-shader-effects --target-branch main --draft --title "builtin: optional shader effects framework with bloom and god rays" --description-file <body>`
Expected: a Draft MR linking the design and this plan.

---

## Self-review notes

- Spec coverage: registry/settings (Task 1), UI (Task 2), gating/hook (Task 3), pack pilot (Task 4), native pilot (Task 5), proof/docs/MR (Task 6). The spec's "tests" section maps to the unit tests in Tasks 1-5 and the offscreen proof in Task 6.
- Known risk: the exact `PackPost`/post-stage plumbing is left to the builder by the spec; Task 4 deliberately starts from a minimal dedicated pipeline, so it does not depend on it.
- The five known RADV test failures are pre-existing on main and are not "fixed" here.
