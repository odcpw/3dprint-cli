use super::*;
use crate::modeller::camera::{Projection, dot, norm, normalized_plane, sub};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc;

static NEXT_RENDERER: AtomicU64 = AtomicU64::new(1);
const CAMERA_BYTES: u64 = 288;
const FORMATS: [wgpu::TextureFormat; 4] = [
    wgpu::TextureFormat::Rgba8UnormSrgb,
    wgpu::TextureFormat::R32Uint,
    wgpu::TextureFormat::R32Float,
    wgpu::TextureFormat::Rgba32Float,
];
const PIXEL_BYTES: [u32; 4] = [4, 4, 4, 16];

#[derive(Debug)]
pub(super) struct Batch {
    vertices: wgpu::Buffer,
    count: u32,
    material: usize,
}
#[derive(Debug, Clone)]
pub(super) struct GpuMaterial {
    group: wgpu::BindGroup,
}
#[derive(Debug)]
pub(super) struct Targets {
    width: u32,
    height: u32,
    textures: [wgpu::Texture; 4],
    views: [wgpu::TextureView; 4],
    depth_view: wgpu::TextureView,
    buffers: [wgpu::Buffer; 4],
    rows: [u32; 4],
    _lease: Lease,
}

fn remaining(start: Instant, limits: &RenderLimits) -> ModelResult<Duration> {
    let remaining = Duration::from_millis(limits.max_elapsed_ms).saturating_sub(start.elapsed());
    if remaining.is_zero() {
        Err(budget(
            "max_elapsed_ms",
            start.elapsed().as_millis().min(u64::MAX as u128) as u64,
            limits.max_elapsed_ms,
        ))
    } else {
        Ok(remaining)
    }
}
fn scoped<T>(
    device: &wgpu::Device,
    start: Instant,
    limits: &RenderLimits,
    f: impl FnOnce() -> ModelResult<T>,
) -> ModelResult<T> {
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let result = f();
    let mut fault = None;
    for scope in [validation, oom, internal] {
        // Pop every scope, including when the operation returned an input error.
        let future = scope.pop();
        match remaining(start, limits).and_then(|timeout| wait(future, timeout)) {
            Ok(Some(e)) => {
                if fault.is_none() {
                    fault = Some(error("render_gpu_error", "backend", e.to_string(), 4));
                }
            }
            Ok(None) => {}
            Err(e) => {
                if fault.is_none() {
                    fault = Some(e);
                }
            }
        }
    }
    if let Some(e) = fault { Err(e) } else { result }
}
fn poll(device: &wgpu::Device, start: Instant, limits: &RenderLimits) -> ModelResult<()> {
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(remaining(start, limits)?),
        })
        .map_err(|e| error("render_gpu_error", "backend", e.to_string(), 4))?;
    Ok(())
}
fn record_fault(faults: &Arc<Mutex<Vec<String>>>, message: String) {
    eprintln!("fmodeller renderer: {message}");
    let mut sink = faults.lock().unwrap_or_else(|p| p.into_inner());
    if sink.len() < 16 {
        sink.push(message);
    }
}
fn healthy(faults: &Arc<Mutex<Vec<String>>>) -> ModelResult<()> {
    let faults = faults.lock().unwrap_or_else(|p| p.into_inner());
    if faults.is_empty() {
        Ok(())
    } else {
        Err(error("render_gpu_error", "backend", faults.join("; "), 4))
    }
}
fn finish_gpu_operation<T>(
    faults: &Arc<Mutex<Vec<String>>>,
    result: ModelResult<T>,
) -> ModelResult<T> {
    if let Err(e) = &result {
        if e.code == "render_gpu_error" {
            // Scoped errors bypass on_uncaptured_error, and the device-lost
            // callback may arrive later. Retain the known failure immediately.
            if healthy(faults).is_ok() {
                record_fault(faults, e.message.clone());
            }
            return result;
        }
    }
    healthy(faults)?;
    result
}
fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}
fn texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("fmodeller texture"),
        size: extent(width, height),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}
fn upload_image(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> wgpu::TextureView {
    let texture = texture(
        device,
        width,
        height,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        extent(width, height),
    );
    texture.create_view(&Default::default())
}
fn initialized_buffer(
    device: &wgpu::Device,
    label: &str,
    bytes: &[u8],
    usage: wgpu::BufferUsages,
) -> ModelResult<wgpu::Buffer> {
    // The standard DeviceExt helper expects mapping to succeed. Keep allocation,
    // device-loss and mapping failures within our typed refusal path instead.
    if bytes.is_empty() || bytes.len() as u64 % wgpu::COPY_BUFFER_ALIGNMENT != 0 {
        return Err(error(
            "render_buffer_layout",
            "buffers",
            "Uploads must be nonempty and four-byte aligned",
            2,
        ));
    }
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: bytes.len() as u64,
        usage,
        mapped_at_creation: true,
    });
    let mut mapped = buffer.get_mapped_range_mut(..).map_err(|e| {
        error(
            "render_gpu_error",
            "backend",
            format!("Cannot initialize {label}: {e}"),
            4,
        )
    })?;
    mapped.copy_from_slice(bytes);
    drop(mapped);
    buffer.unmap();
    Ok(buffer)
}

fn material_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    spec: &material::Spec,
    view: &wgpu::TextureView,
) -> ModelResult<GpuMaterial> {
    let mut bytes = Vec::with_capacity(32);
    for v in
        spec.factor
            .into_iter()
            .chain([spec.cutoff, if spec.mask { 1.0 } else { 0.0 }, 0.0, 0.0])
    {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    let buffer = initialized_buffer(
        device,
        "base-colour material",
        &bytes,
        wgpu::BufferUsages::UNIFORM,
    )?;
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("base-colour sampler"),
        address_mode_u: spec.wrap_s,
        address_mode_v: spec.wrap_t,
        mag_filter: spec.mag,
        min_filter: spec.min,
        ..Default::default()
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("base-colour material"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
        ],
    });
    Ok(GpuMaterial { group })
}

impl Renderer {
    pub fn new(limits: &RenderLimits) -> ModelResult<Self> {
        let start = Instant::now();
        if limits.max_elapsed_ms == 0
            || !limits.max_position_error_mm.is_finite()
            || limits.max_position_error_mm < 0.0
        {
            return Err(error(
                "invalid_render_limits",
                "limits",
                "A positive deadline and finite nonnegative position error bound are required",
                2,
            ));
        }
        let backends = match limits.backend {
            RenderBackend::Auto => {
                wgpu::Backends::VULKAN
                    | wgpu::Backends::GL
                    | wgpu::Backends::METAL
                    | wgpu::Backends::DX12
            }
            RenderBackend::Vulkan => wgpu::Backends::VULKAN,
            RenderBackend::Gl => wgpu::Backends::GL,
            RenderBackend::Metal => wgpu::Backends::METAL,
            RenderBackend::Dx12 => wgpu::Backends::DX12,
        };
        if !wgpu::Instance::enabled_backend_features().intersects(backends) {
            return Err(error(
                "render_backend_unavailable",
                "backend",
                "Requested backend is not compiled for this platform",
                3,
            ));
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = wait(
            instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: limits.force_fallback_adapter,
                compatible_surface: None,
                apply_limit_buckets: false,
            }),
            remaining(start, limits)?,
        )?
        .map_err(|e| error("render_backend_unavailable", "backend", e.to_string(), 3))?;
        let info = adapter.get_info();
        let backend = BackendInfo {
            name: info.name,
            backend: format!("{:?}", info.backend),
            device_type: format!("{:?}", info.device_type),
            driver: info.driver,
            driver_info: info.driver_info,
            wgpu_version: "30.0.1".into(),
        };
        let mut required = wgpu::Limits::downlevel_defaults();
        // Request supported dimensions; actual targets and decoded source images
        // have separate explicit budgets. A tiny texture limit must not disable
        // neutral geometry at an otherwise admissible image resolution.
        required.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d;
        let (device, queue) = wait(
            adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("fmodeller headless renderer"),
                required_features: wgpu::Features::empty(),
                required_limits: required,
                ..Default::default()
            }),
            remaining(start, limits)?,
        )?
        .map_err(|e| error("render_backend_unavailable", "backend", e.to_string(), 3))?;
        let faults = Arc::new(Mutex::new(Vec::new()));
        let sink = faults.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            record_fault(&sink, e.to_string())
        }));
        let sink = faults.clone();
        device.set_device_lost_callback(move |reason, message| {
            record_fault(&sink, format!("Device lost ({reason:?}): {message}"))
        });
        let resident = Arc::new(AtomicU64::new(0));
        let base_lease = Lease::acquire(&resident, CAMERA_BYTES + 32 + 4, limits.max_gpu_bytes)?;
        let (pipeline, camera_buffer, camera_group, material_layout, neutral) = scoped(
            &device,
            start,
            limits,
            || {
                let camera_layout =
                    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("camera"),
                        entries: &[wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: wgpu::BufferSize::new(CAMERA_BYTES),
                            },
                            count: None,
                        }],
                    });
                let material_layout =
                    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("material"),
                        entries: &[
                            wgpu::BindGroupLayoutEntry {
                                binding: 0,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Buffer {
                                    ty: wgpu::BufferBindingType::Uniform,
                                    has_dynamic_offset: false,
                                    min_binding_size: wgpu::BufferSize::new(32),
                                },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 1,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Texture {
                                    sample_type: wgpu::TextureSampleType::Float {
                                        filterable: true,
                                    },
                                    view_dimension: wgpu::TextureViewDimension::D2,
                                    multisampled: false,
                                },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 2,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                                count: None,
                            },
                        ],
                    });
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("fmodeller surface"),
                    bind_group_layouts: &[Some(&camera_layout), Some(&material_layout)],
                    immediate_size: 0,
                });
                let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("fmodeller surface"),
                    source: wgpu::ShaderSource::Wgsl(include_str!("surface.wgsl").into()),
                });
                let attributes = wgpu::vertex_attr_array![0=>Float32x3,1=>Float32x3,2=>Float32x2,3=>Float32x4,4=>Uint32,5=>Float32x4];
                let targets = FORMATS.map(|format| {
                    Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })
                });
                let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("fmodeller surface"),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_main"),
                        compilation_options: Default::default(),
                        buffers: &[Some(wgpu::VertexBufferLayout {
                            array_stride: geometry::STRIDE,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &attributes,
                        })],
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_main"),
                        compilation_options: Default::default(),
                        targets: &targets,
                    }),
                    primitive: wgpu::PrimitiveState {
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: wgpu::TextureFormat::Depth32Float,
                        depth_write_enabled: Some(true),
                        depth_compare: Some(wgpu::CompareFunction::Less),
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                });
                let camera_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("camera uniform"),
                    size: CAMERA_BYTES,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let camera_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("camera"),
                    layout: &camera_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: camera_buffer.as_entire_binding(),
                    }],
                });
                let white = upload_image(&device, &queue, 1, 1, &[255; 4]);
                let neutral = material_group(
                    &device,
                    &material_layout,
                    &material::Spec::default(),
                    &white,
                )?;
                queue.submit([]);
                poll(&device, start, limits)?;
                Ok((
                    pipeline,
                    camera_buffer,
                    camera_group,
                    material_layout,
                    neutral,
                ))
            },
        )?;
        healthy(&faults)?;
        Ok(Self {
            limits: limits.clone(),
            id: NEXT_RENDERER.fetch_add(1, Ordering::Relaxed),
            device,
            queue,
            pipeline,
            camera_buffer,
            camera_group,
            material_layout,
            neutral,
            targets: None,
            resident,
            _base_lease: base_lease,
            backend,
            initialization_ms: millis(start),
            faults,
        })
    }

    pub fn prepare(&mut self, asset: &ModelAsset) -> ModelResult<PreparedScene> {
        let result = self.prepare_inner(asset);
        finish_gpu_operation(&self.faults, result)
    }

    fn prepare_inner(&mut self, asset: &ModelAsset) -> ModelResult<PreparedScene> {
        let start = Instant::now();
        healthy(&self.faults)?;
        let mut batches = Vec::new();
        let mut leases = Vec::new();
        let geometry = scoped(&self.device, start, &self.limits, || {
            geometry::build(asset, &self.limits, start, |bytes, material| {
                enforce(
                    "max_draw_calls",
                    batches.len() as u64 + 1,
                    self.limits.max_draw_calls as u64,
                )?;
                enforce(
                    "device.max_buffer_size",
                    bytes.len() as u64,
                    self.device.limits().max_buffer_size,
                )?;
                let lease = Lease::acquire(
                    &self.resident,
                    bytes.len() as u64,
                    self.limits.max_gpu_bytes,
                )?;
                let vertices = initialized_buffer(
                    &self.device,
                    "full-resolution attributed triangles",
                    bytes,
                    wgpu::BufferUsages::VERTEX,
                )?;
                batches.push(Batch {
                    vertices,
                    count: (bytes.len() as u64 / geometry::STRIDE) as u32,
                    material,
                });
                leases.push(lease);
                Ok(())
            })
        })?;
        let mut approximations=vec!["Full-resolution triangles; two-sided diagnostic visibility; no geometry validity or printability claim.".into()];
        if geometry.fallback_normals {
            approximations.push("Singular/zero source normals use geometric face normals; degenerate normals remain zero.".into());
        }
        let mut source_error = geometry.appearance_error.clone();
        let mut materials = Vec::new();
        if source_error.is_none() {
            let appearance = scoped(&self.device, start, &self.limits, || {
                self.prepare_materials(asset, &batches, geometry.cpu_bytes, start)
            });
            match appearance {
                Ok((m, l)) => {
                    materials = m;
                    leases.extend(l);
                }
                Err(e) if e.code == "render_gpu_error" || e.code == "render_timeout" => {
                    return Err(e);
                }
                Err(e) => source_error = Some(e),
            }
        }
        self.queue.submit([]);
        poll(&self.device, start, &self.limits)?;
        healthy(&self.faults)?;
        deadline(start, &self.limits)?;
        Ok(PreparedScene {
            renderer_id: self.id,
            geometry,
            batches,
            materials,
            source_error,
            approximations,
            leases,
            prepare_ms: millis(start),
        })
    }

    fn prepare_materials(
        &self,
        asset: &ModelAsset,
        batches: &[Batch],
        geometry_cpu: u64,
        start: Instant,
    ) -> ModelResult<(Vec<GpuMaterial>, Vec<Lease>)> {
        let mut specs = BTreeMap::new();
        let mut images = BTreeSet::new();
        for batch in batches {
            if specs.contains_key(&batch.material) {
                continue;
            }
            let spec = if batch.material == asset.materials.len() {
                material::Spec::default()
            } else {
                material::parse(&asset.materials[batch.material], asset.textures.len())?
            };
            if let Some(image) = spec.texture {
                images.insert(image);
            }
            specs.insert(batch.material, spec);
        }
        for object in &asset.objects {
            let mesh = &asset.meshes[object.mesh];
            if mesh.corner_uv0.is_none()
                && mesh.face_materials.iter().flatten().any(|&m| {
                    specs
                        .get(&(m as usize))
                        .is_some_and(|s| s.texture.is_some())
                })
            {
                return Err(error(
                    "unsupported_appearance",
                    "corner_uv0",
                    "Base-colour texture requires the missing UV0 corner attribute; neutral geometry remains available",
                    2,
                ));
            }
        }
        let encoded = images.iter().try_fold(0u64, |n, &i| {
            n.checked_add(asset.textures[i].bytes.len() as u64)
                .ok_or_else(|| budget("max_texture_bytes", u64::MAX, self.limits.max_texture_bytes))
        })?;
        enforce("max_texture_bytes", encoded, self.limits.max_texture_bytes)?;
        let mut leases = Vec::new();
        let mut views = BTreeMap::new();
        let mut decoded_bytes = 0u64;
        let mut decode_limits = self.limits.clone();
        decode_limits.max_cpu_bytes = decode_limits.max_cpu_bytes.saturating_sub(geometry_cpu);
        decode_limits.max_texture_dimension = decode_limits
            .max_texture_dimension
            .min(self.device.limits().max_texture_dimension_2d);
        for i in images {
            deadline(start, &self.limits)?;
            let decoded = material::decode(
                &asset.textures[i],
                &decode_limits,
                self.limits
                    .max_decoded_texture_bytes
                    .saturating_sub(decoded_bytes),
            )?;
            decoded_bytes += decoded.rgba.len() as u64;
            let lease = Lease::acquire(
                &self.resident,
                decoded.rgba.len() as u64,
                self.limits.max_gpu_bytes,
            )?;
            views.insert(
                i,
                upload_image(
                    &self.device,
                    &self.queue,
                    decoded.width,
                    decoded.height,
                    &decoded.rgba,
                ),
            );
            leases.push(lease);
            // Flush each upload so queued transfer allocations do not accumulate.
            self.queue.submit([]);
            poll(&self.device, start, &self.limits)?;
        }
        leases.push(Lease::acquire(
            &self.resident,
            4,
            self.limits.max_gpu_bytes,
        )?);
        let white = upload_image(&self.device, &self.queue, 1, 1, &[255; 4]);
        enforce(
            "max_cpu_bytes",
            geometry_cpu.saturating_add(
                (asset.materials.len() as u64 + 1) * std::mem::size_of::<GpuMaterial>() as u64,
            ),
            self.limits.max_cpu_bytes,
        )?;
        let mut materials = reserved(asset.materials.len() + 1)?;
        materials.resize(asset.materials.len() + 1, self.neutral.clone());
        for (index, spec) in specs {
            leases.push(Lease::acquire(
                &self.resident,
                32,
                self.limits.max_gpu_bytes,
            )?);
            let view = spec.texture.map(|i| &views[&i]).unwrap_or(&white);
            materials[index] = material_group(&self.device, &self.material_layout, &spec, view)?;
        }
        Ok((materials, leases))
    }

    pub fn render(
        &mut self,
        scene: &PreparedScene,
        camera: &Camera,
        mode: RenderMode,
    ) -> ModelResult<RenderedView> {
        let result = self.render_inner(scene, camera, mode);
        let result = finish_gpu_operation(&self.faults, result);
        // Failed/partial mappings are never recycled into a subsequent observation.
        if result.is_err() {
            self.targets = None;
        }
        result
    }

    fn render_inner(
        &mut self,
        scene: &PreparedScene,
        camera: &Camera,
        mode: RenderMode,
    ) -> ModelResult<RenderedView> {
        let start = Instant::now();
        healthy(&self.faults)?;
        if scene.renderer_id != self.id {
            return Err(error(
                "render_scene_mismatch",
                "scene",
                "Prepared scene belongs to a different renderer/device",
                2,
            ));
        }
        if mode == RenderMode::SourceColour {
            if let Some(e) = &scene.source_error {
                return Err(e.clone());
            }
        }
        let frame = camera.frame()?;
        enforce(
            "max_clip_planes",
            camera.clip_planes.len() as u64,
            self.limits.max_clip_planes.min(8) as u64,
        )?;
        let pixels = checked_mul(camera.width as u64, camera.height as u64, "max_pixels")?;
        enforce("max_pixels", pixels, self.limits.max_pixels)?;
        enforce(
            "device.max_texture_dimension_2d",
            camera.width.max(camera.height) as u64,
            self.device.limits().max_texture_dimension_2d as u64,
        )?;
        // Outputs (24 bytes/pixel), transient readbacks (28), face table and padding.
        enforce(
            "max_cpu_bytes",
            pixels
                .saturating_mul(52)
                .saturating_add(camera.height as u64 * 1024)
                .saturating_add(scene.geometry.cpu_bytes),
            self.limits.max_cpu_bytes,
        )?;
        let (uniform, position_error) = camera_bytes(scene, &frame, camera, mode, &self.limits)?;
        if self
            .targets
            .as_ref()
            .is_none_or(|t| t.width != camera.width || t.height != camera.height)
        {
            self.targets = None;
            self.targets = Some(scoped(&self.device, start, &self.limits, || {
                Targets::new(
                    &self.device,
                    &self.resident,
                    &self.limits,
                    camera.width,
                    camera.height,
                )
            })?);
        }
        let targets = self.targets.as_ref().unwrap();
        let begin = Instant::now();
        let raw = scoped(&self.device, start, &self.limits, || {
            self.queue.write_buffer(&self.camera_buffer, 0, &uniform);
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("fmodeller observation"),
                });
            let attachments = targets.views.each_ref().map(|view| {
                Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("all surface attachments"),
                    color_attachments: &attachments,
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &targets.depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.camera_group, &[]);
                for batch in &scene.batches {
                    let material = if mode == RenderMode::Neutral {
                        &self.neutral
                    } else {
                        &scene.materials[batch.material]
                    };
                    pass.set_bind_group(1, &material.group, &[]);
                    pass.set_vertex_buffer(0, batch.vertices.slice(..));
                    pass.draw(0..batch.count, 0..1);
                }
            }
            for i in 0..4 {
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture: &targets.textures[i],
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &targets.buffers[i],
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(targets.rows[i]),
                            rows_per_image: Some(camera.height),
                        },
                    },
                    extent(camera.width, camera.height),
                );
            }
            self.queue.submit([encoder.finish()]);
            let encode = millis(begin);
            let read_start = Instant::now();
            let (tx, rx) = mpsc::channel();
            for (i, buffer) in targets.buffers.iter().enumerate() {
                let tx = tx.clone();
                buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                    let _ = tx.send((i, r.map_err(|e| e.to_string())));
                });
            }
            drop(tx);
            poll(&self.device, start, &self.limits)?;
            for _ in 0..4 {
                let (i, r) = rx
                    .recv_timeout(remaining(start, &self.limits)?)
                    .map_err(|e| {
                        error(
                            "render_gpu_error",
                            "backend",
                            format!("Readback callback failed: {e}"),
                            4,
                        )
                    })?;
                r.map_err(|e| {
                    error(
                        "render_gpu_error",
                        "backend",
                        format!("Attachment {i}: {e}"),
                        4,
                    )
                })?;
            }
            let mut raw = Vec::with_capacity(4);
            for (i, buffer) in targets.buffers.iter().enumerate() {
                let mapped = buffer.slice(..).get_mapped_range().map_err(|e| {
                    error(
                        "render_gpu_error",
                        "backend",
                        format!("Cannot map readback attachment {i}: {e}"),
                        4,
                    )
                })?;
                let mut dense = reserved(pixels as usize * PIXEL_BYTES[i] as usize)?;
                for row in mapped.chunks_exact(targets.rows[i] as usize) {
                    dense
                        .extend_from_slice(&row[..camera.width as usize * PIXEL_BYTES[i] as usize]);
                }
                drop(mapped);
                buffer.unmap();
                raw.push(dense);
            }
            Ok((raw, encode, millis(read_start)))
        })?;
        let (mut raw, encode_submit, readback) = raw;
        let (face_ids, depth_mm, normals_world) =
            decode_readback(&raw, pixels as usize, camera.width, &scene.geometry.faces)?;
        let rgba = std::mem::take(&mut raw[0]);
        healthy(&self.faults)?;
        deadline(start, &self.limits)?;
        let mut approximations = scene.approximations.clone();
        approximations.push("Metric depth evaluates the original geometric face plane at the pixel-centre ray; hardware coverage/occlusion and source IDs remain authoritative for the raster image. CPU face/edge/nearest-hit verification remains required; grazing or unrepresentable foreground depth refuses the observation.".into());
        if mode == RenderMode::SourceColour {
            approximations.push("Unlit base-colour preview: linear factor × corner colour × sRGB PNG/JPEG UV0 texture. PBR metallic/roughness, normal maps, emission, occlusion, ICC profiles and mip chains are not evaluated; this is not photorealistic shading.".into());
        } else {
            approximations.push("Neutral two-sided headlight geometry; material colour and alpha coverage are intentionally not evaluated.".into());
        }
        Ok(RenderedView {
            width: camera.width,
            height: camera.height,
            rgba,
            face_ids,
            face_table: scene.geometry.faces.clone(),
            depth_mm,
            normals_world,
            camera: camera.clone(),
            mode,
            world_to_clip: frame.world_to_clip(),
            camera_origin_mm: frame.origin_mm,
            camera_forward: frame.forward,
            geometry_origin_mm: scene.geometry.origin,
            position_error_estimate_mm: position_error,
            backend: self.backend.clone(),
            timings: RenderTimings {
                prepare: scene.prepare_ms,
                encode_submit,
                readback,
                total: millis(start),
            },
            approximations,
        })
    }
}

impl Targets {
    fn new(
        device: &wgpu::Device,
        resident: &Arc<AtomicU64>,
        limits: &RenderLimits,
        width: u32,
        height: u32,
    ) -> ModelResult<Self> {
        let rows = PIXEL_BYTES.map(|b| {
            (width * b).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
                * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
        });
        let buffer_bytes = rows.map(|r| r as u64 * height as u64);
        for n in buffer_bytes {
            enforce("device.max_buffer_size", n, device.limits().max_buffer_size)?;
        }
        let size = width as u64 * height as u64 * 32 + buffer_bytes.iter().sum::<u64>();
        let lease = Lease::acquire(resident, size, limits.max_gpu_bytes)?;
        let textures = FORMATS.map(|format| {
            texture(
                device,
                width,
                height,
                format,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            )
        });
        let views = textures
            .each_ref()
            .map(|t| t.create_view(&Default::default()));
        let depth = texture(
            device,
            width,
            height,
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let depth_view = depth.create_view(&Default::default());
        let buffers = buffer_bytes.map(|size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("observation readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        });
        Ok(Self {
            width,
            height,
            textures,
            views,
            depth_view,
            buffers,
            rows,
            _lease: lease,
        })
    }
}

fn camera_bytes(
    scene: &PreparedScene,
    frame: &crate::modeller::camera::CameraFrame,
    camera: &Camera,
    mode: RenderMode,
    limits: &RenderLimits,
) -> ModelResult<(Vec<u8>, f64)> {
    let delta = sub(scene.geometry.origin, frame.origin_mm);
    let delta32 = delta.map(|x| x as f32);
    let roundoff = norm(std::array::from_fn(|i| delta[i] - delta32[i] as f64));
    // Retain the existing camera-distance-scaled admission estimate
    // even though the shader now avoids interpolating the large camera offset.
    // This is not a certified raster/interpolation or CPU pick-depth error bound.
    let magnitude = norm(std::array::from_fn(|i| {
        scene.geometry.max_abs[i] + delta[i].abs()
    }));
    let position_error =
        scene.geometry.conversion_error + roundoff + 16.0 * f32::EPSILON as f64 * magnitude;
    if !position_error.is_finite() || position_error > limits.max_position_error_mm {
        return Err(error(
            "render_precision",
            "max_position_error_mm",
            format!(
                "Camera-relative f32 admission estimate {position_error} mm exceeds requested {} mm; move/limit the scene or explicitly increase the limit",
                limits.max_position_error_mm
            ),
            2,
        ));
    }
    let mut bytes = Vec::with_capacity(CAMERA_BYTES as usize);
    let push = |bytes: &mut Vec<u8>, values: &[f64]| -> ModelResult<()> {
        for &x in values {
            let f = x as f32;
            if !f.is_finite() {
                return Err(error(
                    "render_precision",
                    "camera",
                    "Camera uniform is not finite f32",
                    2,
                ));
            }
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        Ok(())
    };
    // M * (scene_relative + delta, 1): compose the constant term in f64 before
    // casting. Adding delta in the vertex shader needlessly loses local position
    // precision and forces large cancelling terms through every clip-row dot.
    for mut row in frame.relative_world_to_clip() {
        row[3] += dot([row[0], row[1], row[2]], delta);
        push(&mut bytes, &row)?;
    }
    let depth_offset = dot(delta, frame.forward);
    // The probe-qualified guard is a refusal policy, not a depth error bound.
    push(
        &mut bytes,
        &[
            depth_offset,
            f64::from(camera.width) / 2.0,
            f64::from(camera.height) / 2.0,
            2.0_f64.powi(-20),
        ],
    )?;
    push(
        &mut bytes,
        &[frame.forward[0], frame.forward[1], frame.forward[2], 0.0],
    )?;
    let perspective = matches!(camera.projection, Projection::Perspective { .. });
    for value in [
        u32::from(mode == RenderMode::SourceColour),
        camera.clip_planes.len() as u32,
        u32::from(perspective),
        0,
    ] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    for i in 0..8 {
        let plane = if let Some(&p) = camera.clip_planes.get(i) {
            let mut p = normalized_plane(p)?;
            p[3] += dot([p[0], p[1], p[2]], scene.geometry.origin);
            p
        } else {
            [0.0; 4]
        };
        for x in plane {
            let f = x as f32;
            if !f.is_finite() {
                return Err(error(
                    "render_precision",
                    "clip_planes",
                    "Scene-relative clipping plane exceeds f32",
                    2,
                ));
            }
            bytes.extend_from_slice(&f.to_le_bytes());
        }
    }
    let aspect = f64::from(camera.width) / f64::from(camera.height);
    let (half_width, half_height) = match camera.projection {
        Projection::Orthographic { width_mm } => (width_mm / 2.0, width_mm / (2.0 * aspect)),
        Projection::Perspective {
            vertical_fov_degrees,
        } => {
            let tangent = (vertical_fov_degrees.to_radians() / 2.0).tan();
            (tangent * aspect, tangent)
        }
    };
    for vector in [
        std::array::from_fn(|i| frame.forward[i] * depth_offset - delta[i]),
        frame
            .right
            .map(|v| v * 2.0 * half_width / f64::from(camera.width)),
        frame
            .up
            .map(|v| v * (-2.0) * half_height / f64::from(camera.height)),
    ] {
        push(&mut bytes, &[vector[0], vector[1], vector[2], 0.0])?;
    }
    Ok((bytes, position_error))
}

fn decode_readback(
    raw: &[Vec<u8>],
    pixels: usize,
    width: u32,
    faces: &[FaceRef],
) -> ModelResult<(Vec<u32>, Vec<f32>, Vec<[f32; 3]>)> {
    if raw.len() != 4
        || raw
            .iter()
            .zip(PIXEL_BYTES)
            .any(|(b, n)| b.len() != pixels * n as usize)
    {
        return Err(error(
            "render_readback",
            "buffers",
            "Unexpected attachment byte lengths",
            4,
        ));
    }
    let mut ids = reserved(pixels)?;
    let mut depths = reserved(pixels)?;
    let mut normals = reserved(pixels)?;
    for i in 0..pixels {
        let id = u32::from_le_bytes(raw[1][i * 4..i * 4 + 4].try_into().unwrap());
        let depth = f32::from_le_bytes(raw[2][i * 4..i * 4 + 4].try_into().unwrap());
        let n: [f32; 4] = std::array::from_fn(|j| {
            f32::from_le_bytes(
                raw[3][i * 16 + j * 4..i * 16 + j * 4 + 4]
                    .try_into()
                    .unwrap(),
            )
        });
        if id as usize > faces.len()
            || n.iter().any(|x| !x.is_finite())
            || (id == 0 && (depth != 0.0 || n != [0.0; 4] || raw[0][i * 4..i * 4 + 4] != [0; 4]))
            || (id != 0 && (n[3] != 1.0 || raw[0][i * 4 + 3] != 255))
        {
            return Err(error(
                "render_readback",
                "buffers",
                format!("Inconsistent ID/depth/colour/normal visibility at pixel index {i}"),
                4,
            ));
        }
        if id != 0 && (!depth.is_finite() || depth <= 0.0) {
            let face = faces[(id - 1) as usize];
            return Err(error(
                "render_precision",
                "depth_mm",
                format!(
                    "Analytic forward depth unresolved at pixel [{}, {}], ID {id} (object {}, mesh {}, face {}): singular/grazing geometric plane or unrepresentable depth; hardware foreground was retained",
                    i % width as usize,
                    i / width as usize,
                    face.object,
                    face.mesh,
                    face.face
                ),
                2,
            ));
        }
        ids.push(id);
        depths.push(depth);
        normals.push([n[0], n[1], n[2]]);
    }
    Ok((ids, depths, normals))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_gpu_failure_is_latched_without_a_device_loss_callback() {
        // Error-state unit test, not simulated GPU output. The separate headless
        // test still destroys an actual device and requires render_gpu_error.
        let faults = Arc::new(Mutex::new(Vec::new()));
        let appearance = error(
            "unsupported_appearance",
            "materials.alphaMode",
            "BLEND is unsupported",
            2,
        );
        let refused = finish_gpu_operation::<()>(&faults, Err(appearance)).unwrap_err();
        assert_eq!(refused.code, "unsupported_appearance");
        assert!(faults.lock().unwrap().is_empty());

        let gpu = error(
            "render_gpu_error",
            "backend",
            "Scoped initialization failure",
            4,
        );
        let refused = finish_gpu_operation::<()>(&faults, Err(gpu)).unwrap_err();
        assert_eq!(refused.code, "render_gpu_error");
        assert_eq!(refused.exit_code, 4);
        assert_eq!(&*faults.lock().unwrap(), &["Scoped initialization failure"]);
        let prior = healthy(&faults).unwrap_err();
        assert_eq!(prior.code, "render_gpu_error");
        assert_eq!(prior.field.as_deref(), Some("backend"));

        // Subsequent attempts neither forget the failure nor amplify its stored text.
        let repeated = finish_gpu_operation::<()>(&faults, Err(prior)).unwrap_err();
        assert_eq!(repeated.code, "render_gpu_error");
        assert_eq!(faults.lock().unwrap().len(), 1);
    }
}
