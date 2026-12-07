# Built-in shader effects: framework and first effects

Status: design, for review.

Clean room: the behaviour this design draws on comes from `SHADERS.md`, a behavioural
specification of Luxium's shader subsystem. No Luxium source code, assets or decompiled
output is read while designing or implementing this.

## Intent and why

Horizon already has a renderer with its own passes (HDR, TAA, TFR, frame generation, OIT,
native shadow/post/sky) and a shader pack API for player-installed packs in `shaderpacks/`.
What it does not have is a way for players to switch on individual optional visual effects
that ship with the game itself.

`SHADERS.md` describes what a complete suite looks like: HDR and post effects (fog, god rays,
lens flare, bloom), sky and local shadows, a baked sky, planar reflections, water, SSR and
vegetation waves, each with its own configuration. That suite is far too large to land at
once. This design builds the smallest framework that makes such effects first-class
built-ins with real settings, and proves it with two pilot effects. Later effects are then
added one at a time, by this team or by whoever picks the work up.

## Goals

- One registry of built-in effects. Each effect has an id, a translated name and
  description, a settings page and group, a cost label, a default (off), prerequisites and
  an order in the frame.
- Per-effect settings, persisted in `horizon-graphics.txt` with the same
  parse/clamp/sanitise discipline `Graphics` already uses (no NaN, no infinities, no
  out-of-range values), and shown in the graphics UI beside the other video settings.
- Two implementation paths behind one framework:
  - **pack path**: an effect written as Horizon shader stages (WGSL plus manifest data)
    that are validated and drawn by the same shader API machinery external packs use;
  - **native path**: an effect as a Rust/WGSL pass owned by the renderer.
- Safe gating and fallback. An effect runs only when its prerequisites hold (float frame
  where needed, readable depth, no incompatible pack override, ...). Otherwise it is
  skipped and its row says why. A failed pipeline or allocation disables the effect for the
  session; it never crashes the game.
- Off by default, no change to the vanilla look when off.
- v1 pilots: **Kawase bloom** on the pack path and **radial sun/moon god rays** on the
  native path, chosen because Horizon has neither today and both are post effects that can
  be verified offscreen.

## Non-goals

- Porting the rest of `SHADERS.md` (sky/local shadows, NGV, sky cache, planar reflections,
  water/SSR/wet surfaces, terrain shader overrides, LSR, ...). They come later, one at a
  time, if the framework proves itself.
- Changing TFR, LSR or frame generation.
- Matching Luxium's configuration keys or ranges one to one. We take behaviour, not its
  option names.
- A new public API for mods. Built-ins are the game's own; packs keep the existing API.
- Quality presets or per-effect profiles beyond what the pilots need.

## Anti-goals (this fails even if it ships)

- Any effect on by default, or any change to the picture when an effect is off.
- An effect that silently does nothing on unsupported hardware instead of falling back and
  saying why.
- Adding one effect by editing many unrelated places (settings struct, parser,
  serialiser, several UI matches, frame code). Adding an effect should be one registry
  entry, its settings, its stages/pass, and tests.
- Settings that can store NaN, infinities or values outside the declared range.
- Two effects writing the same target without a defined order.
- Tests that read shader source text to pin declarations. They break on whitespace and pin
  implementation details (see `CLAUDE.md` and the review of #19650).

## Constraints

- Horizon-only features follow `docs/design-system.md`, are user-visible settings, and are
  off by default where they would change the vanilla look.
- No hardcoded user-facing strings: labels and descriptions are language keys in
  `en_us.json`. The graphics UI tests enforce that every shown string is in the language
  table and short enough for its row.
- Settings live in `Graphics` (`crates/horizon-client-render/src/graphics.rs`); rows live in
  `graphics_ui.rs`; the pack list is `shader_pack_list`.
- The frame formats and HDR path stay as they are. An effect that needs more than the
  frame offers degrades instead of forcing a format.
- On this machine there is one shared Rust compiler for every agent: builds go through
  `/mnt/Barracuda/tmp/opencode/cargo-shared` (shared `CARGO_TARGET_DIR` plus `flock`), never
  in parallel.

## Approaches considered

**A. Everything through the existing pack API.** Horizon's own packs are embedded in the
binary and appear in the pack list, toggled in settings.
- Pros: no renderer surgery, naga validation and pack option UI already exist.
- Cons: the API only exposes its stages, an effect is toggled as a whole pack rather than
  individually, and deep pipeline work (shadows, water, history) is impossible.

**B. A native effect registry only.** Each effect is a Rust module with a trait, metadata
and its own WGSL.
- Pros: full access, first-class per-effect settings, can reach anywhere in the frame.
- Cons: every effect is real renderer code plus tests, and post effects that the shader
  API could express anyway get reimplemented.

**C. Hybrid (chosen).** One registry, settings model and UI for all built-ins, and each
effect is implemented where it fits best: post-style effects as embedded shader stages
through the shader API, pipeline-integrated effects as native passes. The pilots exercise
both paths so the framework is proven end to end. A and B each leave half of the intended
effects without a home, and the split by capability is the one the renderer already makes
between its pack pipeline and its own passes.

## Design

### 1. Registry

A new module in `horizon-client-render` (working name `builtin.rs`) holds a static list:

```rust
pub struct BuiltinEffect {
    /// Stable id, also the settings key root: "bloom".
    pub id: &'static str,
    /// Language keys.
    pub name: &'static str,
    pub about: &'static str,
    /// Where its rows live in the graphics UI.
    pub page: Page,
    pub group: &'static str,
    pub cost: Cost,
    /// Prerequisites; each unmet one has a language key for its reason.
    pub requires: &'static [Requirement],
    /// Frame order among built-ins (lower runs first).
    pub order: u32,
    pub kind: Kind,
    pub settings: &'static [EffectSetting],
}

pub enum Kind {
    /// Embedded shader stages, through the shader API.
    Pack,
    /// A renderer pass.
    Native,
}

pub struct EffectSetting {
    pub key: &'static str,          // "intensity"
    pub label: &'static str,         // language key
    pub about: &'static str,         // language key
    pub range: RangeInclusive<f32>,
    pub step: f32,
    pub default: f32,
}
```

The on/off switch is implicit: every effect has one, stored as `0`/`1`.

Adding an effect touches: this entry, its settings, its stages or its native pass, and
tests. The UI builds its rows from the registry, so it needs no edit.

### 2. Settings model

`Graphics` gets one field:

```rust
/// Built-in effect values by "<effect id>" (0/1 for the switch) and
/// "<effect id>.<setting>". Defaults come from the registry.
pub builtin: BTreeMap<String, f32>,
```

- Serialised as `builtin.<id>:<value>` and `builtin.<id>.<setting>:<value>`.
- Parsed with `is_finite()` rejection, then clamped to the registry range (an unknown key
  is kept as-is so a newer file still round-trips; an unknown effect is simply never run).
- A `builtin_config()` accessor materialises typed per-effect configs for the renderer
  (`BloomConfig::read(&graphics)`), sanitised like `TfrConfig::sanitized()`.
- `Graphics::default()` has every effect off and every setting at its registry default.

Why a map rather than one struct field per effect: the registry is the single source of
truth, so an effect with six settings adds no parser, serialiser or default boilerplate.
Typed accessors keep call sites readable.

### 3. Graphics UI

`Page::Shaders` gains a "Built-in effects" area above the shader pack list:

```
Built-in effects
  Bloom                         Off        [toggle]
    Intensity                   0.55
    Radius                      2.45
    Levels                      7
    Threshold                   0.05
  God Rays                      Off
    Intensity                   0.97
    Samples                     13
    Max distance                144
```

- Toggle row: name, On/Off, the effect's description and cost (built from `name`,
  `about`, `cost`).
- One slider row per setting: label plus value, slider range and step from the registry.
- When a prerequisite is unmet the toggle is greyed and its description says why (the
  same pattern HDR rows use); turning it on anyway is impossible.
- Every effect appears exactly once. The existing UI tests (every video setting once,
  every text translated, every row text shorter than 80) extend to the generated rows for
  free.

### 4. Runtime

The renderer holds a `BuiltinState`, rebuilt whenever the built-in config changes
(`set_builtin`, modelled on `set_tfr`):

- It resolves the registry against the frame: enabled effects whose prerequisites hold,
  sorted by `order`.
- Pack-path effects are built once per configuration from their embedded WGSL through
  `horizon_shader_api::check` (the same validation external packs get) and drawn by a
  small dedicated post pipeline, not by the full `PackPost`/`World` plumbing. It reuses the
  shader API's colour convention (`line_helpers`: API 0.1 passes colours as they are, 0.2
  decodes into and encodes out of linear light), the intermediate `Rgba16Float` targets and
  the bind-group shape (frame, world colour and depth, previous output, two samplers). If
  reusing `PackPost` turns out cheap, the builder may, but must not depend on it: phase 2
  is sized as "dedicated minimal pipeline".
- No filesystem pack is created: built-ins are not entries in `shaderpacks/` and never
  appear in the player's pack list. In-memory reading is possible
  (`horizon_shader_api::Pack::from_files`), if the builder wants the pack manifest parser
  and option model rather than a bespoke one.
- Native-path effects own their pipelines and targets inside `gfx/` and are called from
  explicit hooks in the frame.
- Allocation and pipeline creation run under `GpuChecks`-style scopes; a failure logs once,
  disables the effect for the session and leaves the frame as if it were off. "For the
  session" means until the built-in state is rebuilt (graphics config change, resize, world
  reload, pack change), not until the process restarts: a transient out-of-memory does not
  keep the effect off after the next natural rebuild.

Frame order for v1 (post chain, after particles and weather, before the HDR resolve):

```
world → god rays (native) → bloom (pack path) → HDR resolve → HUD
```

The hook sits exactly where the vanilla post chain runs today: inside `draw_overlay`, after
the first person pass and the entity outline, before `hdr.tonemap` and the HUD backdrop
(`gfx.rs` around 13890-14032). It runs once per presented frame. Frames that frame
generation made (`draw_generated` with `real: false`) skip built-ins entirely, since they
already carry the effects of the real frame they were made from; an effect must never be
applied twice to a shown frame. Bloom reads the world colour target, never the HUD or the
hand; an effect that needs the hand would say so in the registry.

Effects run on both real and synthetic TFR frames: they read the presented frame, not
history, and are not part of history capture.

### 5. Prerequisites

`Requirement` is a small enum with a language key each:

- `FloatFrame` — the frame is `Rgba16Float` (HDR on a capable device).
- `DepthReadable` — the world depth is available to post passes **this frame**. This is a
  per-frame check, not a static one: on a synthetic TFR frame the world pass is skipped and
  the depth target still holds the previous real frame, and `tfr_synthetic` is local to
  `gfx.rs`. The frame context therefore carries an explicit "world depth is current this
  frame" flag (set from the TFR decision), and depth-reading built-ins are skipped when it
  is false. No built-in may infer this from a static requirement.
- `NoWorldOverridePack` — no active pack owns this dimension's world post chain:
  `pack_post` for the dimension is `Some`, or the native pack executor is `Some`. A pack
  that is merely selected, with no post programs, does not block built-ins.
- `NotTitle` — a world frame is drawn.

The set is per effect in the registry. The UI shows the first unmet reason; the runtime
skips the effect.

### 6. Pilot 1: Kawase bloom (pack path)

Scoped to what the shader API actually expresses (checked against `stages.rs`,
`manifest.rs`, `native_post.rs`): post targets are full, half and quarter resolution, at most
four named targets plus two full-resolution chain targets, at most twelve post passes, and a
pass writes exactly one target with no hardware additive blend.

- Source pass: thresholds the frame colour at `threshold` into a half-resolution target.
- Blur: a tent ping-pong over the half and quarter targets, `levels` tent iterations (not a
  separate pass per pyramid level).
- Composite: a final pass that returns the blurred pyramid added to the frame, scaled by
  `intensity` and a `radius`-driven sample offset. It is a pass, not a blend.
- Settings: on/off, intensity `0..3` (default 0.55), radius `0.5..4` (2.45), levels `2..7`
  (7, labelled as tent iterations), threshold `0..1` (0.05).
- Colour: the stages follow the shader API's convention for the frame they read (API 0.1:
  colours as they are; 0.2: decoded to linear light and encoded back), write every channel
  so alpha marks survive, and draw before the HUD. They add no new frame format
  requirement, so bloom is eligible on SDR and float frames alike; on a layered HDR frame
  it works on the world layer.
- The numeric defaults are the ones `SHADERS.md` §17.1 gives for Kawase bloom, so the pilot
  is comparable with the spec's behaviour while the option names stay Horizon's. The spec is
  available to the builder at `/home/alexquasar/Проекты/MCModsFin/Horizon/SHADERS.md`
  (§12 for the bloom pipeline). Where it describes the maths only qualitatively (kernel
  weights, upsample weights), the builder picks a standard Kawase implementation and tests
  it from first principles (energy conservation, no NaN, monotonic radius), not against the
  spec's prose.
- A true seven-level pyramid is out of scope for v1 and would be a native follow-up; this is
  recorded in the limitations rather than pretended.

### 7. Pilot 2: radial god rays (native path)

- The sun/moon screen position comes from the sky's angles
  (`horizon-client-render/src/environment.rs` `Sky { sun_angle, moon_angle, .. }`), projected
  with the frame's view-projection; the pack `Frame` already exposes sun/moon/light
  directions if a stage wants them.
- A radial occlusion mask is marched from each pixel towards the light with `samples`
  steps over a distance capped at `max_distance`, using depth to stop at geometry
  (reversed-Z: near 1, far/sky 0). The native post chain has the world colour and a depth
  view today (`native_post.rs`), so depth is readable.
- The result is accumulated into a half-resolution `Rgba16Float` target and added back with
  `intensity`. The last pass writes the screen's format, so the effect works in SDR and HDR.
- Preconditions and conflicts: it needs an isolated scene target, so while enabled it asks
  for one (`prepare(..., world_always)`), and is skipped with a reason if none can be had.
  It runs only on real frames: frame generation's made frames take no native post. A pack
  that owns the world's post chain takes precedence (`NoWorldOverridePack`).
- Settings: on/off, intensity `0..3` (0.97), samples `8..32` (13), max distance `16..384`
  (144, in world units).
- A pack could express a simpler version, but bloom already proves the pack path, and a
  many-sample ray march is better owned by the renderer than by a WGSL stage.

### 8. Ordering and interaction

- Built-ins sort by `order` inside the post chain; the two pilots do not share a target
  (god rays writes its own half-resolution buffer, bloom its pyramid), so order matters
  only for what bloom sees.
- TFR: effects run on presented frames, including synthetic ones. They are excluded from
  history capture, so they never feed a later synthetic frame.
- Frame generation: effects draw on real frames before generation; generated frames are
  the generator's output. Document this in the effect's `about` where it matters.
- Shader packs with their own post chain take the world: compatible built-ins are skipped
  (`NoWorldOverridePack`).

### 9. Tests

- Registry invariants: unique ids, every setting key unique per effect, defaults inside
  their ranges, every effect off by default.
- Settings: round-trip through `serialize`/`parse`; NaN, infinities and out-of-range values are
  rejected or clamped; unknown keys survive.
- UI: generated rows appear exactly once, each text is translated and shorter than 80
  characters (existing tests extended to the registry).
- Pack pilot: every WGSL stage validates through `horizon_shader_api::check`; the pyramid
  maths has CPU tests against an independent expected value.
- Native pilot: the ray-march sampling has CPU tests; where a GPU is available, a smoke
  test checks the pipeline creates and one frame encodes without validation errors.
- Offscreen smoke: a world screenshot with the effect off and on, compared for "changed as
  expected, no black frames, clean log", as the TFR proof did.

### 10. Phasing

1. **Framework**: registry, settings map with parse/serialise/sanitise, generated UI rows,
   gating, docs. No effect yet (a test-only effect proves the plumbing).
2. **Pack pilot**: bloom stages, options, toggle; offscreen check.
3. **Native pilot**: god rays pass; offscreen check.
4. **Proof and PR**: screenshots off/on, `pr_ready.py --quick`, draft merge request.

Each phase is independently reviewable; phases 2 and 3 depend on 1, otherwise they are
independent.

### 11. Calls made while writing this up

These were open in the first draft; they are settled here so the builder does not have to
guess:

- The hook runs where the vanilla post chain runs, once per presented frame, and frames
  frame generation made are skipped (§4).
- Depth-dependent effects use a per-frame "world depth is current" flag, not a static
  requirement (§5).
- `NoWorldOverridePack` means an active pack with post programs for this dimension, or the
  native pack executor (§5).
- The pack path uses a small dedicated post pipeline over the shader API's checked stages;
  reusing `PackPost` is allowed but not required (§4).
- The session-disabled flag is cleared when the built-in state is rebuilt, not only by a
  restart (§4).
- `SHADERS.md` is available at `/home/alexquasar/Проекты/MCModsFin/Horizon/SHADERS.md`;
  where it is qualitative, the maths is a standard implementation tested from first
  principles (§6).
- The bloom pilot is a tent ping-pong within the API's limits (three resolutions, four
  targets, no additive blend), not a seven-level pyramid; a full pyramid is a native
  follow-up (§6). The god-rays pilot forces an isolated scene target while enabled and
  never runs on generated frames (§7).

### 12. What is left to the builder

- Exact module names and file layout inside `horizon-client-render`.
- The exact shape of the native-effect hook (trait versus explicit call sites).
- Where the sky light position is read from for god rays.
- Whether the pack-path stages share the external pack's pipeline builder or get a small
  dedicated one.
- How the settings map is shown in the options file (grouping, ordering).
