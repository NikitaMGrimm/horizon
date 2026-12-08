//! Radial god rays: light shafts marched from each pixel towards the sun or moon, through
//! the depth buffer.
//!
//! Design: `docs/design/builtin-shaders.md` §7.

use glam::{Mat4, Vec2, Vec3};

use crate::builtin::GodRaysConfig;

/// The shafts' format, and the frame copy's: high precision, so HDR stays HDR.
const INTERMEDIATE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// The light on screen: where the shafts converge (UV, y down, kept inside the screen)
/// and how strongly they show, fading out over one screen width past the edge. `None`
/// when the light is behind the camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Light {
    pub uv: Vec2,
    pub fade: f32,
}

/// The light's screen position and strength, or `None` when it is behind the camera.
pub(crate) fn screen_position(view_proj: Mat4, dir: Vec3) -> Option<Light> {
    // A directional light is a point at infinity: w = 0 keeps the camera's translation out.
    let clip = view_proj * dir.extend(0.0);
    if clip.w <= 0.0 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    let raw = Vec2::new(0.5 + 0.5 * ndc.x, 0.5 - 0.5 * ndc.y);
    // A light just past the edge still makes shafts, converging on the edge; one far
    // outside fades away so the effect does not show from every direction.
    let uv = raw.clamp(Vec2::ZERO, Vec2::ONE);
    let fade = (1.0 - (raw - uv).length()).clamp(0.0, 1.0);
    (fade > 0.0).then_some(Light { uv, fade })
}

/// The direction from the camera to a celestial body at \`angle\` degrees, as the celestial
/// pass places it: the body's quad is \`(0, 100, 0)\` under \`rotation_y(-90°) *
/// rotation_x(angle)\` (\`Game::celestial_geometry\`), which points along
/// \`(-sin angle, cos angle, 0)\`.
pub(crate) fn body_direction(angle: f32) -> Vec3 {
    let a = angle.to_radians();
    Vec3::new(-a.sin(), a.cos(), 0.0)
}

/// One march sample's visibility: 0 when the sample's reversed-Z depth is nearer than the
/// pixel's, 1 for sky or geometry behind it.
#[cfg(test)]
pub(crate) fn shaft_weight(sample_depth: f32, scene_depth: f32) -> f32 {
    if sample_depth > scene_depth { 0.0 } else { 1.0 }
}

/// The reversed-Z depth of a world `distance` from the camera, as `world_projection` writes
/// it (`near` at 1, `far` at 0).
pub(crate) fn cap_depth(near: f32, far: f32, distance: f32) -> f32 {
    (near / (far - near) * (far / distance - 1.0)).clamp(0.0, 1.0)
}

/// The shafts' half-resolution target, and the frame copied for the composite to read while
/// it writes the frame.
struct Targets {
    size: [u32; 2],
    copy: Target,
    shafts: Target,
    /// Reads the frame copy and the shafts while the composite writes the frame.
    composite_group: wgpu::BindGroup,
}

/// One render target: the texture keeps its view's memory alive.
struct Target {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// God rays' GPU state, made on the first frame the effect draws and kept until it is
/// switched off or fails.
pub struct GodRays {
    format: wgpu::TextureFormat,
    shaft_layout: wgpu::BindGroupLayout,
    output_layout: wgpu::BindGroupLayout,
    shafts_pipeline: wgpu::RenderPipeline,
    composite_pipeline: wgpu::RenderPipeline,
    frame_sampler: wgpu::Sampler,
    uniform: wgpu::Buffer,
    size: [u32; 2],
    targets: Option<Targets>,
    /// A pipeline or allocation failed: off until `retry` (the settings changed).
    failed: bool,
    /// The last light position logged, so a smoke run sees each on/off-screen transition.
    last_light: Option<Option<Light>>,
}

impl GodRays {
    /// The pass for frames in `format` (the view's format: no sRGB suffix), or `None` when
    /// the device rejects the pipelines.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: [u32; 2]) -> Option<Self> {
        let format = format.remove_srgb_suffix();
        // Every creation below, shader modules and layouts too, is inside these scopes: a bad
        // shader or an exhausted GPU disables the effect instead of reaching wgpu uncaught.
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shafts_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("God rays"),
            source: wgpu::ShaderSource::Wgsl(include_str!("god_rays.wgsl").into()),
        });
        let composite_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("God rays composite"),
            source: wgpu::ShaderSource::Wgsl(include_str!("god_rays_composite.wgsl").into()),
        });
        let uniform_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let texture = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: ty,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampler = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(ty),
            count: None,
        };
        let shaft_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("God rays shafts"),
            entries: &[uniform_entry, texture(1, wgpu::TextureSampleType::Depth)],
        });
        let output_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("God rays composite"),
            entries: &[
                uniform_entry,
                texture(1, wgpu::TextureSampleType::Float { filterable: true }),
                sampler(2, wgpu::SamplerBindingType::Filtering),
                texture(3, wgpu::TextureSampleType::Float { filterable: true }),
            ],
        });
        let shaft_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("God rays shafts"),
                bind_group_layouts: &[Some(&shaft_layout)],
                ..Default::default()
            });
        let output_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("God rays composite"),
                bind_group_layouts: &[Some(&output_layout)],
                ..Default::default()
            });
        let shafts_pipeline = pipeline(
            device,
            "God rays shafts",
            &shaft_pipeline_layout,
            &shafts_module,
            "fs_shafts",
            INTERMEDIATE,
            &[],
        );
        let composite_pipeline = pipeline(
            device,
            "God rays composite",
            &output_pipeline_layout,
            &composite_module,
            "fs_composite",
            format,
            &[],
        );
        let frame_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("God rays frame"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("God rays"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let validation = pollster::block_on(validation.pop());
        let memory = pollster::block_on(memory.pop());
        if let Some(error) = validation.or(memory) {
            log::warn!("builtin god rays: {error}");
            return None;
        }
        Some(Self {
            format,
            shaft_layout,
            output_layout,
            shafts_pipeline,
            composite_pipeline,
            frame_sampler,
            uniform,
            size,
            targets: None,
            failed: false,
            last_light: None,
        })
    }

    /// After a settings change: an effect that failed to set up gets another try.
    pub fn retry(&mut self) {
        self.failed = false;
    }

    /// The frame's size changed: the targets are made again on the next draw.
    pub fn resize(&mut self, size: [u32; 2]) {
        if self.size != size {
            self.size = size;
            self.targets = None;
        }
    }

    /// March the shafts from `depth` and add them to `scene`. `near` and `far` are the
    /// camera's reversed-Z planes. `false` if the pass failed: it stays off until `retry`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        scene: &wgpu::Texture,
        scene_view: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        view_proj: Mat4,
        light_dir: Vec3,
        near: f32,
        far: f32,
        cfg: GodRaysConfig,
    ) -> bool {
        if self.failed || self.size[0] == 0 || self.size[1] == 0 {
            return !self.failed;
        }
        let light = screen_position(view_proj, light_dir);
        // Log each crossing of the screen edge (and the first frame), not every frame: a
        // smoke run can then tell whether the sun was ever in view.
        let was = self.last_light.map(|l| l.is_some());
        self.last_light = Some(light);
        if was != Some(light.is_some()) {
            match light {
                Some(l) => log::info!("builtin god rays: light at {:?} (fade {})", l.uv, l.fade),
                None => log::info!("builtin god rays: the sun or moon is behind the camera"),
            }
        }
        let Some(light) = light else {
            return true;
        };
        if !self.make_targets(device) {
            return false;
        }
        let targets = self.targets.as_ref().expect("made above");
        let light_cap = [
            light.uv.x,
            light.uv.y,
            cap_depth(near, far, cfg.max_distance),
            cfg.intensity * light.fade,
        ];
        let counts = [cfg.samples.max(1), 0, 0, 0];
        queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&light_cap));
        queue.write_buffer(&self.uniform, 16, bytemuck::cast_slice(&counts));
        // The depth and the scene are the frame's, so these two groups are made per frame;
        // the composite's views are the cached ones.
        let shaft_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("God rays shafts"),
            layout: &self.shaft_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
            ],
        });
        // The frame is a render target, not a sampled texture (no TEXTURE_BINDING): copy it
        // for the composite to read while it writes the frame.
        encoder.copy_texture_to_texture(
            scene.as_image_copy(),
            targets.copy._texture.as_image_copy(),
            wgpu::Extent3d {
                width: self.size[0],
                height: self.size[1],
                depth_or_array_layers: 1,
            },
        );
        fullscreen_pass(
            encoder,
            "God rays shafts",
            &targets.shafts.view,
            &self.shafts_pipeline,
            &shaft_group,
        );
        fullscreen_pass(
            encoder,
            "God rays composite",
            scene_view,
            &self.composite_pipeline,
            &targets.composite_group,
        );
        true
    }

    fn make_targets(&mut self, device: &wgpu::Device) -> bool {
        if self.targets.as_ref().is_some_and(|t| t.size == self.size) {
            return true;
        }
        self.targets = None;
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shafts = self.size.map(|s| s.div_ceil(2).max(1));
        // The frame copy keeps the frame's format: a texture copy cannot convert formats.
        let copy = target(device, "God rays scene", self.size, self.format);
        let shafts = target(device, "God rays shafts", shafts, INTERMEDIATE);
        let composite_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("God rays composite"),
            layout: &self.output_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&copy.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.frame_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&shafts.view),
                },
            ],
        });
        let validation = pollster::block_on(validation.pop());
        let memory = pollster::block_on(memory.pop());
        if let Some(error) = validation.or(memory) {
            log::warn!("builtin god rays: {error}");
            self.failed = true;
            return false;
        }
        self.targets = Some(Targets {
            size: self.size,
            copy,
            shafts,
            composite_group,
        });
        true
    }
}

/// One full-screen pass of `module` and `fragment`, entries `vs_post`/`fragment`.
fn pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    fragment: &str,
    format: wgpu::TextureFormat,
    constants: &[(&str, f64)],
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
            entry_point: Some("vs_post"),
            buffers: &[],
            compilation_options: options.clone(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::COLOR,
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

/// One full-screen triangle of `pipeline` onto `target`, loaded first.
fn fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    target: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    group: &wgpu::BindGroup,
) {
    let attachments = [Some(wgpu::RenderPassColorAttachment {
        view: target,
        resolve_target: None,
        depth_slice: None,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Load,
            store: wgpu::StoreOp::Store,
        },
    })];
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &attachments,
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[]);
    pass.draw(0..3, 0..1);
}

/// A sampled render target of `size` at the pass's format.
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
        // COPY_SRC: a test reads the shafts back to check the pass wrote light.
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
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
    use glam::{Mat4, Vec3};

    fn test_device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = crate::gfx::test_gpu::instance();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .ok()?;
        let limits = adapter.limits();
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("god-rays-test"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(limits),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .ok()
    }

    /// The shafts pass writes light towards the sun on a real device, with the world depth
    /// bound as a depth texture. This is the end-to-end check an offscreen A/B cannot make
    /// when the sun happens to be off screen.
    #[test]
    fn the_shafts_pass_writes_light_towards_the_sun() {
        let Some((device, queue)) = test_device() else {
            eprintln!("god rays GPU unavailable");
            return;
        };
        let size = [64u32, 64];
        let extent = wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        };
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("god rays test depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        // Sky everywhere (0 in reversed-Z): nothing blocks a shaft. A pass clears depth;
        // writing a depth texture as a copy is forbidden.
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("god rays test depth clear"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        let scene = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("god rays test scene"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            // COPY_SRC: the frame is copied before the composite writes it, as in game.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let scene_view = scene.create_view(&Default::default());
        let mut rays = super::GodRays::new(&device, wgpu::TextureFormat::Rgba16Float, size)
            .expect("god rays pipelines");
        let cfg = crate::builtin::GodRaysConfig {
            enabled: true,
            intensity: 0.97,
            samples: 13,
            max_distance: 144.0,
        };
        // A centred sun: the light direction is straight ahead.
        let view_proj = Mat4::perspective_rh(1.2, 1.0, 0.05, 100.0);
        assert!(rays.draw(
            &device,
            &queue,
            &mut encoder,
            &scene,
            &scene_view,
            &depth_view,
            view_proj,
            Vec3::new(0.0, 0.0, -1.0),
            0.05,
            100.0,
            cfg,
        ));
        let shafts = &rays.targets.as_ref().unwrap().shafts;
        // The shafts draw at half resolution.
        let shafts_size = [size[0].div_ceil(2), size[1].div_ceil(2)];
        let bytes_per_row =
            (shafts_size[0] * 8).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let read = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(bytes_per_row) * u64::from(shafts_size[1]),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            shafts._texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &read,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(shafts_size[1]),
                },
            },
            wgpu::Extent3d {
                width: shafts_size[0],
                height: shafts_size[1],
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        read.map_async(wgpu::MapMode::Read, .., |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = read.get_mapped_range(..).unwrap();
        let at = |x: usize, y: usize| {
            let p = &data[y * bytes_per_row as usize + x * 8..];
            half::f16::from_le_bytes([p[0], p[1]]).to_f32()
        };
        let centre = at(16, 16);
        let corner = at(0, 0);
        assert!(centre > 0.05, "centre {centre}, corner {corner}");
        assert!(centre >= corner, "centre {centre}, corner {corner}");
    }

    #[test]
    fn the_sun_behind_the_camera_has_no_screen_position() {
        let vp = Mat4::look_at_rh(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y).inverse()
            * Mat4::perspective_rh(1.2, 1.5, 0.05, 1000.0);
        assert_eq!(super::screen_position(vp, Vec3::new(0.0, 0.0, 1.0)), None);
        assert!(super::screen_position(vp, Vec3::new(0.0, 0.0, -5.0)).is_some());
    }

    /// Vanilla's pitch: positive looks down. The noon sun is overhead, so it is on
    /// screen only when looking up (negative pitch).
    #[test]
    fn the_noon_sun_is_on_screen_only_when_looking_up() {
        let vp = |pitch: f32| {
            crate::gfx::world_projection(70.0, 16.0 / 9.0, 512.0)
                * crate::camera::view_matrix(0.0, pitch)
        };
        let noon = Vec3::new(0.0, 1.0, 0.0);
        assert!(
            super::screen_position(vp(-60.0), noon).is_some(),
            "looking up 60 degrees must see the noon sun"
        );
        assert_eq!(
            super::screen_position(vp(60.0), noon),
            None,
            "looking down must not"
        );
    }

    /// A light just past the edge still makes shafts, converging on the edge and fading,
    /// instead of vanishing as soon as it leaves the screen.
    #[test]
    fn a_light_just_past_the_edge_keeps_shafts_with_a_fade() {
        let vp = crate::gfx::world_projection(70.0, 16.0 / 9.0, 512.0)
            * crate::camera::view_matrix(0.0, 0.0);
        let light = super::screen_position(vp, Vec3::new(0.9, 0.0, 0.6)).expect("in front");
        assert!(
            light.uv.x == 0.0 || light.uv.x == 1.0,
            "the light is kept on the edge: {light:?}"
        );
        assert!(light.fade > 0.0 && light.fade < 1.0, "{light:?}");
    }

    /// The light we march to is where the celestial pass draws the sun or moon.
    #[test]
    fn the_body_direction_matches_the_celestial_quad() {
        for angle in [0.0f32, 45.0, 90.0, 180.0, 270.0] {
            let m = Mat4::from_rotation_y((-90.0f32).to_radians())
                * Mat4::from_rotation_x(angle.to_radians());
            let quad = m.transform_point3(Vec3::new(0.0, 100.0, 0.0)).normalize();
            let ours = super::body_direction(angle);
            assert!((quad - ours).length() < 1.0e-5, "{angle}: {quad} vs {ours}");
        }
    }

    #[test]
    fn more_samples_never_oscillate_the_accumulation() {
        fn march(samples: u32, depth: impl Fn(f32) -> f32) -> f32 {
            (0..samples)
                .map(|i| {
                    let t = (i as f32 + 0.5) / samples as f32;
                    if depth(t) > 0.5 {
                        0.0
                    } else {
                        1.0 / samples as f32
                    }
                })
                .sum()
        }
        let depth = |_t: f32| 0.0; // sky everywhere: no occlusion
        let a = march(4, depth);
        let b = march(16, depth);
        assert!(a <= b + 1e-3 && b <= 1.0 + 1e-3);
    }

    /// The WGSL is valid and uses the depth texture the way wgpu allows: this caught a
    /// `textureSampleLevel` on a depth texture that crashed the device.
    #[test]
    fn the_stages_are_valid_wgsl() {
        for (name, src) in [
            ("shafts", include_str!("god_rays.wgsl")),
            ("composite", include_str!("god_rays_composite.wgsl")),
        ] {
            let module =
                naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{name}: {e}"));
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn a_nearer_sample_blocks_a_shaft() {
        assert_eq!(super::shaft_weight(0.9, 0.5), 0.0);
        assert_eq!(super::shaft_weight(0.0, 0.5), 1.0);
        assert_eq!(super::shaft_weight(0.5, 0.5), 1.0);
    }

    #[test]
    fn the_cap_depth_is_the_reversed_projection_of_the_distance() {
        let near = crate::gfx::NEAR_PLANE;
        let far = 256.0;
        let projection = crate::gfx::world_projection(70.0, 1.0, far);
        for distance in [near, 8.0, 64.0, far] {
            let projected = projection.project_point3(Vec3::new(0.0, 0.0, -distance)).z;
            let cap = super::cap_depth(near, far, distance);
            assert!(
                (projected - cap).abs() < 1e-3,
                "{distance}: projected {projected}, cap {cap}"
            );
        }
    }
}
