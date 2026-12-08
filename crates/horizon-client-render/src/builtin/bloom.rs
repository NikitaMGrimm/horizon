//! Kawase bloom: threshold the bright parts of the world, blur them with a tent, add them
//! back. Written as shader-API post stages and drawn by a small dedicated pipeline, so the
//! stages get the same validation external packs do without the pack post chain.
//!
//! Design: `docs/design/builtin-shaders.md` §6.

use std::borrow::Cow;

use crate::builtin::BloomConfig;

/// One stage of the in-memory pack `new` validates and runs.
const SOURCE_WGSL: &str = include_str!("bloom_source.wgsl");
const BLUR_WGSL: &str = include_str!("bloom_blur.wgsl");
const COMPOSITE_WGSL: &str = include_str!("bloom_composite.wgsl");

const STAGE_FILES: [&str; 3] = ["source.wgsl", "blur.wgsl", "composite.wgsl"];

/// The stages' format, for the pyramid; the composite writes the frame's.
const INTERMEDIATE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// The pack the stages are checked as: manifest data only, never written to disk.
const MANIFEST: &str = r#"
schema = 1
id = "builtin_bloom"
name = "Built-in bloom"
version = "1"
api = "0.2"

[[options]]
id = "threshold"
name = "Threshold"
description = "How bright a pixel must be to glow."
type = "float"
default = 0.05
min = 0.0
max = 1.0
step = 0.01

[[options]]
id = "radius"
name = "Radius"
description = "How wide the glow spreads."
type = "float"
default = 2.45
min = 0.5
max = 4.0
step = 0.05

[[options]]
id = "intensity"
name = "Intensity"
description = "How strong the glow is."
type = "float"
default = 0.55
min = 0.0
max = 3.0
step = 0.05

[[options]]
id = "linear"
name = "Linear frame"
description = "The frame holds linear light (HDR)."
type = "bool"
default = false

[[post]]
file = "source.wgsl"
output = "half"
scale = 0.5

[[post]]
file = "blur.wgsl"
output = "quarter"
scale = 0.25

[[post]]
file = "composite.wgsl"
"#;

/// The stages as one pack, for the shader API's checker and for the pipelines built from
/// its checked modules.
fn pack() -> horizon_shader_api::Pack {
    let files = [
        (horizon_shader_api::MANIFEST, MANIFEST),
        ("source.wgsl", SOURCE_WGSL),
        ("blur.wgsl", BLUR_WGSL),
        ("composite.wgsl", COMPOSITE_WGSL),
    ];
    let files = files
        .into_iter()
        .map(|(name, text)| (name.to_owned(), text.as_bytes().to_vec()))
        .collect();
    horizon_shader_api::Pack::from_files(files).expect("the built-in bloom pack parses")
}

/// One render target: the texture keeps its view's memory alive.
struct Target {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// The frame copied for the composite to read while it writes the frame, and the two
/// pyramid levels.
struct Targets {
    size: [u32; 2],
    scene: Target,
    half: Target,
    quarter: Target,
}

/// The four pipelines for one set of options: pipeline constants are baked in, so a
/// settings change makes them again.
struct Pipelines {
    source: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
}

/// The built-in bloom effect's GPU state, made on the first frame it draws and kept until
/// the effect is switched off or fails.
pub struct BloomPass {
    format: wgpu::TextureFormat,
    linear: bool,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    depth: wgpu::TextureView,
    _depth_texture: wgpu::Texture,
    modules: [wgpu::ShaderModule; 3],
    pipelines: Option<Pipelines>,
    cfg: Option<BloomConfig>,
    targets: Option<Targets>,
    /// A pipeline or allocation failed: off until `retry` (the settings changed).
    failed: bool,
}

impl BloomPass {
    /// The pass for frames in `format` (the view's format: no sRGB suffix), or `None` if
    /// the stages fail the shader API's checker or the device rejects its bindings.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Option<Self> {
        let pack = pack();
        let mut stages = Vec::with_capacity(STAGE_FILES.len());
        for file in STAGE_FILES {
            match horizon_shader_api::check::check_stage(
                &pack,
                horizon_shader_api::StageKind::Post,
                file,
            ) {
                Ok(stage) => stages.push(stage.module),
                Err(problems) => {
                    for problem in problems {
                        log::error!("builtin bloom {}: {}", problem.file, problem.message);
                    }
                    return None;
                }
            }
        }
        let mut modules = stages.into_iter();
        let mut module = |label: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Naga(Cow::Owned(
                    modules.next().expect("one module per stage"),
                )),
            })
        };

        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Built-in bloom bindings"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Built-in bloom"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        // The API's generated entry reads the depth for `input.depth` even where the
        // stage ignores it; one sky texel keeps that binding valid.
        let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Built-in bloom depth"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth = depth_texture.create_view(&Default::default());
        let modules = [
            module("Built-in bloom source"),
            module("Built-in bloom blur"),
            module("Built-in bloom composite"),
        ];
        let validation = pollster::block_on(validation.pop());
        let memory = pollster::block_on(memory.pop());
        if validation.or(memory).is_some() {
            return None;
        }
        Some(Self {
            format,
            linear: format == wgpu::TextureFormat::Rgba16Float,
            layout,
            sampler,
            depth,
            _depth_texture: depth_texture,
            modules,
            pipelines: None,
            cfg: None,
            targets: None,
            failed: false,
        })
    }

    /// After a settings change: an effect that failed to set up gets another try.
    pub fn retry(&mut self) {
        self.failed = false;
        self.cfg = None;
    }

    /// Threshold and blur the bright parts of `src` and add them back into it. `false` if
    /// the pass failed: it stays off until `retry`.
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        src: &wgpu::Texture,
        src_view: &wgpu::TextureView,
        size: [u32; 2],
        cfg: BloomConfig,
    ) -> bool {
        if self.failed {
            return false;
        }
        if size[0] == 0 || size[1] == 0 {
            return true;
        }
        if (self.cfg != Some(cfg) || self.pipelines.is_none()) && !self.make_pipelines(device, cfg)
        {
            return false;
        }
        if !self.make_targets(device, size) {
            return false;
        }
        let targets = self.targets.as_ref().expect("made above");
        let pipelines = self.pipelines.as_ref().expect("made above");
        // The frame into the scene target: the composite reads it while writing the frame.
        // A texture copy, not a sampling pass: the frame is a render target, not a sampled
        // texture (it has no TEXTURE_BINDING usage).
        encoder.copy_texture_to_texture(
            src.as_image_copy(),
            targets.scene._texture.as_image_copy(),
            wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
        );
        self.pass(
            device,
            encoder,
            &pipelines.source,
            &targets.half.view,
            &targets.scene.view,
            &targets.scene.view,
            false,
        );
        // The tent over the half and quarter targets, `levels` times.
        let mut current = &targets.half.view;
        for i in 0..cfg.levels.max(1) {
            let next = if i % 2 == 0 {
                &targets.quarter.view
            } else {
                &targets.half.view
            };
            self.pass(
                device,
                encoder,
                &pipelines.blur,
                next,
                &targets.scene.view,
                current,
                false,
            );
            current = next;
        }
        // Added to the frame itself; the pipeline writes RGB only, so its alpha marks stay.
        self.pass(
            device,
            encoder,
            &pipelines.composite,
            src_view,
            &targets.scene.view,
            current,
            true,
        );
        true
    }

    fn make_pipelines(&mut self, device: &wgpu::Device, cfg: BloomConfig) -> bool {
        let empty = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Built-in bloom empty group"),
            entries: &[],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Built-in bloom"),
            bind_group_layouts: &[Some(&empty), Some(&empty), Some(&empty), Some(&self.layout)],
            ..Default::default()
        });
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let linear = if self.linear { 1.0 } else { 0.0 };
        let pipelines = Pipelines {
            source: pipeline(
                device,
                "Built-in bloom source",
                &layout,
                &self.modules[0],
                INTERMEDIATE,
                &[("threshold", f64::from(cfg.threshold)), ("linear", linear)],
                wgpu::ColorWrites::ALL,
            ),
            blur: pipeline(
                device,
                "Built-in bloom blur",
                &layout,
                &self.modules[1],
                INTERMEDIATE,
                &[("radius", f64::from(cfg.radius))],
                wgpu::ColorWrites::ALL,
            ),
            composite: pipeline(
                device,
                "Built-in bloom composite",
                &layout,
                &self.modules[2],
                self.format,
                &[("intensity", f64::from(cfg.intensity)), ("linear", linear)],
                wgpu::ColorWrites::COLOR,
            ),
        };
        let validation = pollster::block_on(validation.pop());
        let memory = pollster::block_on(memory.pop());
        if let Some(error) = validation.or(memory) {
            log::warn!("builtin bloom: {error}");
            self.failed = true;
            return false;
        }
        self.pipelines = Some(pipelines);
        self.cfg = Some(cfg);
        true
    }

    fn make_targets(&mut self, device: &wgpu::Device, size: [u32; 2]) -> bool {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return true;
        }
        self.targets = None;
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let half = size.map(|s| s.div_ceil(2).max(1));
        let quarter = size.map(|s| s.div_ceil(4).max(1));
        let targets = Targets {
            size,
            // The scene copy keeps the frame's format: a texture copy cannot convert formats.
            scene: target(device, "Built-in bloom scene", size, self.format),
            half: target(device, "Built-in bloom half", half, INTERMEDIATE),
            quarter: target(device, "Built-in bloom quarter", quarter, INTERMEDIATE),
        };
        let validation = pollster::block_on(validation.pop());
        let memory = pollster::block_on(memory.pop());
        if let Some(error) = validation.or(memory) {
            log::warn!("builtin bloom: {error}");
            self.failed = true;
            return false;
        }
        self.targets = Some(targets);
        true
    }

    /// One pass: `scene` and `previous` feed the stage's group 3, `target` receives it.
    #[allow(clippy::too_many_arguments)]
    fn pass(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        target: &wgpu::TextureView,
        scene: &wgpu::TextureView,
        previous: &wgpu::TextureView,
        load: bool,
    ) {
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Built-in bloom pass"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(scene),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&self.depth),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(previous),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let attachments = [Some(wgpu::RenderPassColorAttachment {
            view: target,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: if load {
                    wgpu::LoadOp::Load
                } else {
                    wgpu::LoadOp::Clear(wgpu::Color::BLACK)
                },
                store: wgpu::StoreOp::Store,
            },
        })];
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Built-in bloom pass"),
            color_attachments: &attachments,
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(3, &group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// One full-screen stage of `module`, entries `horizon_vs_post`/`horizon_fs_post`.
fn pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    constants: &[(&str, f64)],
    write_mask: wgpu::ColorWrites,
) -> wgpu::RenderPipeline {
    let options = wgpu::PipelineCompilationOptions {
        constants,
        ..Default::default()
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("horizon_vs_post"),
            buffers: &[],
            compilation_options: options.clone(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("horizon_fs_post"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask,
            })],
            compilation_options: options,
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// A sampled render target of `size` at the stages' format.
fn target(
    device: &wgpu::Device,
    label: &str,
    size: [u32; 2],
    format: wgpu::TextureFormat,
) -> Target {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    Target {
        _texture: texture,
        view,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bloom_stages_validate() {
        let pack = pack();
        horizon_shader_api::check(&pack)
            .unwrap_or_else(|problems| panic!("bloom pack: {problems:?}"));
        for file in ["source.wgsl", "blur.wgsl", "composite.wgsl"] {
            horizon_shader_api::check::check_stage(
                &pack,
                horizon_shader_api::StageKind::Post,
                file,
            )
            .unwrap_or_else(|problems| panic!("{file}: {problems:?}"));
        }
    }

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

    /// The nine tap weights of a tent of `texel` texels, row by row, normalised to sum to 1.
    fn tent_weights(texel: f32) -> [f32; 9] {
        let mut weights = [0.0; 9];
        let mut sum = 0.0;
        for (i, w) in weights.iter_mut().enumerate() {
            let x = (i % 3) as f32 - 1.0;
            let y = (i / 3) as f32 - 1.0;
            *w = (1.0 - x.abs() / texel).max(0.0) * (1.0 - y.abs() / texel).max(0.0);
            sum += *w;
        }
        for w in &mut weights {
            *w /= sum;
        }
        weights
    }
}
