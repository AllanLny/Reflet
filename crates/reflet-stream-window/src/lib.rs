//! Native stream surface.
//!
//! Dioxus Desktop renders inside a webview, which is not a good surface for
//! 60 fps video. The stream window is therefore a native `winit` + `wgpu`
//! window on every desktop platform. Decoded RGBA frames are published through
//! a [`FrameSink`]; the window keeps the latest one, uploads it as a texture
//! and draws it as a letterboxed fullscreen quad.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use glyphon::{
    Attrs, Buffer as TextBuffer, Cache, Color, Family, FontSystem, Metrics, Resolution, Shaping,
    SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
};
use reflet_core::video_frame::VideoFrame;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::Key;
use winit::window::{Window, WindowId};

const SHADER: &str = include_str!("shader.wgsl");
const HUD_SHADER: &str = include_str!("hud.wgsl");
const FRAME_BYTES_PER_ROW_ALIGNMENT: u32 = 256;

/// Control surface used by the Dioxus app to drive the stream window.
pub trait StreamSurface {
    /// Opens the native window and blocks until it is closed.
    fn open(&mut self) -> Result<(), String>;
}

/// Default native stream window implementation.
pub struct NativeStreamWindow;

impl StreamSurface for NativeStreamWindow {
    fn open(&mut self) -> Result<(), String> {
        open_demo_window()
    }
}

/// Latest-wins frame queue shared with the decoder.
#[derive(Clone, Default)]
pub struct FrameSink {
    frame: Arc<Mutex<Option<VideoFrame>>>,
}

impl FrameSink {
    /// Creates an empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes a frame, replacing any frame not yet presented.
    pub fn publish(&self, frame: VideoFrame) {
        if let Ok(mut slot) = self.frame.lock() {
            *slot = Some(frame);
        }
    }

    /// Takes the newest frame, if any.
    pub fn take_latest(&self) -> Option<VideoFrame> {
        self.frame.lock().ok().and_then(|mut slot| slot.take())
    }
}

struct FrameTexture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    hud_pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    texture_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    frame: Option<FrameTexture>,
}

/// Text overlay with live presentation statistics.
struct Hud {
    font_system: FontSystem,
    swash_cache: SwashCache,
    viewport: Viewport,
    atlas: TextAtlas,
    renderer: TextRenderer,
    buffer: TextBuffer,
    surface_width: u32,
    surface_height: u32,
    video_width: u32,
    video_height: u32,
    frames: u32,
    last_update: Instant,
    fps: f32,
    label: String,
    text: String,
}

impl Hud {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        label: String,
    ) -> Self {
        let mut font_system = FontSystem::new();
        let swash_cache = SwashCache::new();
        let cache = Cache::new(device);
        let viewport = Viewport::new(device, &cache);
        let mut atlas = TextAtlas::new(device, queue, &cache, format);
        let renderer =
            TextRenderer::new(&mut atlas, device, wgpu::MultisampleState::default(), None);
        let mut buffer = TextBuffer::new(&mut font_system, Metrics::new(17.0, 24.0));
        buffer.set_size(&mut font_system, Some(width as f32), Some(height as f32));
        let mut hud = Self {
            font_system,
            swash_cache,
            viewport,
            atlas,
            renderer,
            buffer,
            surface_width: width,
            surface_height: height,
            video_width: 0,
            video_height: 0,
            frames: 0,
            last_update: Instant::now(),
            fps: 0.0,
            label,
            text: String::new(),
        };
        hud.refresh_text();
        hud
    }

    fn fit_surface(&mut self, width: u32, height: u32) {
        if (self.surface_width, self.surface_height) != (width, height) {
            self.surface_width = width;
            self.surface_height = height;
            self.buffer.set_size(
                &mut self.font_system,
                Some(width as f32),
                Some(height as f32),
            );
        }
    }

    fn fit_video(&mut self, width: u32, height: u32) {
        if (self.video_width, self.video_height) != (width, height) {
            self.video_width = width;
            self.video_height = height;
            self.refresh_text();
        }
    }

    fn tick(&mut self) {
        self.frames += 1;
        let elapsed = self.last_update.elapsed();
        if elapsed >= Duration::from_millis(500) {
            self.fps = self.frames as f32 / elapsed.as_secs_f32();
            self.frames = 0;
            self.last_update = Instant::now();
            self.refresh_text();
        }
    }

    fn refresh_text(&mut self) {
        let next = if self.video_width == 0 {
            String::from("waiting for video")
        } else {
            let base = format!(
                "{:.0} fps · {}×{}",
                self.fps, self.video_width, self.video_height
            );
            if self.label.is_empty() {
                base
            } else {
                format!("{base} · {}", self.label)
            }
        };
        if next != self.text {
            self.text = next;
            self.buffer.set_text(
                &mut self.font_system,
                &self.text,
                Attrs::new().family(Family::Monospace),
                Shaping::Advanced,
            );
        }
    }

    fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        self.viewport.update(
            queue,
            Resolution {
                width: self.surface_width,
                height: self.surface_height,
            },
        );
        let area = TextArea {
            buffer: &self.buffer,
            left: 16.0,
            top: 10.0,
            scale: 1.0,
            bounds: TextBounds {
                left: 0,
                top: 0,
                right: self.surface_width as i32,
                bottom: 64,
            },
            default_color: Color::rgb(255, 255, 255),
            custom_glyphs: &[],
        };
        if let Err(error) = self.renderer.prepare(
            device,
            queue,
            &mut self.font_system,
            &mut self.atlas,
            &self.viewport,
            [area],
            &mut self.swash_cache,
        ) {
            eprintln!("hud: {error}");
        }
    }
}

struct StreamApp {
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    sink: FrameSink,
    stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    hud: Option<Hud>,
    hud_visible: bool,
    hud_label: String,
    error: Option<String>,
}

impl StreamApp {
    fn new(
        sink: FrameSink,
        hud_label: String,
        stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Self {
        Self {
            window: None,
            gpu: None,
            sink,
            stop,
            hud: None,
            hud_visible: std::env::var("REFLET_HUD").map_or(true, |value| value != "0"),
            hud_label,
            error: None,
        }
    }

    fn initialize(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("Reflet — Stream")
                        .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 720.0)),
                )
                .map_err(|error| format!("window creation failed: {error}"))?,
        );
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let surface = instance
            .create_surface(window.clone())
            .map_err(|error| format!("surface creation failed: {error}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .ok_or_else(|| "no GPU adapter available".to_string())?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
                .map_err(|error| format!("device creation failed: {error}"))?;
        let caps = surface.get_capabilities(&adapter);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: caps.formats[0],
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reflet-video-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("reflet-uniform-layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("reflet-texture-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("reflet-aspect"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("reflet-aspect-bind-group"),
            layout: &uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("reflet-frame-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("reflet-pipeline-layout"),
            bind_group_layouts: &[&uniform_layout, &texture_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("reflet-video-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let hud_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reflet-hud-shader"),
            source: wgpu::ShaderSource::Wgsl(HUD_SHADER.into()),
        });
        let hud_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("reflet-hud-layout"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let hud_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("reflet-hud-pipeline"),
            layout: Some(&hud_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &hud_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &hud_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let hud = Hud::new(
            &device,
            &queue,
            config.format,
            config.width,
            config.height,
            self.hud_label.clone(),
        );

        self.window = Some(window);
        self.hud = Some(hud);
        self.gpu = Some(Gpu {
            surface,
            device,
            queue,
            config,
            pipeline,
            hud_pipeline,
            uniform_buffer,
            uniform_bind_group,
            texture_layout,
            sampler,
            frame: None,
        });
        Ok(())
    }

    fn upload(&mut self, frame: &VideoFrame) {
        let Some(gpu) = &mut self.gpu else {
            return;
        };
        let recreate = match &gpu.frame {
            Some(existing) => existing.width != frame.width || existing.height != frame.height,
            None => true,
        };
        if recreate {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("reflet-frame"),
                size: wgpu::Extent3d {
                    width: frame.width,
                    height: frame.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("reflet-frame-bind-group"),
                layout: &gpu.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&gpu.sampler),
                    },
                ],
            });
            gpu.frame = Some(FrameTexture {
                texture,
                bind_group,
                width: frame.width,
                height: frame.height,
            });
        }

        let row_bytes = frame.width * 4;
        let padded_row =
            row_bytes.div_ceil(FRAME_BYTES_PER_ROW_ALIGNMENT) * FRAME_BYTES_PER_ROW_ALIGNMENT;
        let mut padded = vec![0_u8; padded_row as usize * frame.height as usize];
        for row in 0..frame.height as usize {
            let src = row * row_bytes as usize;
            let dst = row * padded_row as usize;
            padded[dst..dst + row_bytes as usize]
                .copy_from_slice(&frame.rgba[src..src + row_bytes as usize]);
        }
        let Some(frame_texture) = &gpu.frame else {
            return;
        };
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &frame_texture.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &padded,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row),
                rows_per_image: Some(frame.height),
            },
            wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
        );
    }

    fn render(&mut self) {
        if let Some(frame) = self.sink.take_latest() {
            self.upload(&frame);
            if let Some(hud) = &mut self.hud {
                hud.fit_video(frame.width, frame.height);
                hud.tick();
            }
            if let Some(gpu) = &self.gpu {
                let surface_aspect = gpu.config.width as f32 / gpu.config.height as f32;
                let video_aspect = frame.width as f32 / frame.height as f32;
                let (scale_x, scale_y) = if surface_aspect > video_aspect {
                    (video_aspect / surface_aspect, 1.0)
                } else {
                    (1.0, surface_aspect / video_aspect)
                };
                let mut uniform = [0_u8; 16];
                uniform[0..4].copy_from_slice(&scale_x.to_ne_bytes());
                uniform[4..8].copy_from_slice(&scale_y.to_ne_bytes());
                gpu.queue.write_buffer(&gpu.uniform_buffer, 0, &uniform);
            }
        }

        let Some(gpu) = &mut self.gpu else {
            return;
        };
        let frame = match gpu.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                return;
            }
            Err(_) => return,
        };
        if let Some(hud) = &mut self.hud {
            hud.fit_surface(gpu.config.width, gpu.config.height);
            if self.hud_visible {
                hud.prepare(&gpu.device, &gpu.queue);
            }
        }
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("reflet-video-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.043,
                            g: 0.055,
                            b: 0.078,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(frame_texture) = &gpu.frame {
                pass.set_pipeline(&gpu.pipeline);
                pass.set_bind_group(0, &gpu.uniform_bind_group, &[]);
                pass.set_bind_group(1, &frame_texture.bind_group, &[]);
                pass.draw(0..6, 0..1);
            }
            if self.hud_visible {
                pass.set_pipeline(&gpu.hud_pipeline);
                pass.draw(0..6, 0..1);
                if let Some(hud) = &self.hud {
                    if let Err(error) = hud.renderer.render(&hud.atlas, &hud.viewport, &mut pass) {
                        eprintln!("hud render: {error}");
                    }
                }
            }
        }
        gpu.queue.submit([encoder.finish()]);
        frame.present();
    }
}

impl ApplicationHandler for StreamApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(error) = self.initialize(event_loop) {
            self.error = Some(error);
            event_loop.exit();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.config.width = size.width.max(1);
                    gpu.config.height = size.height.max(1);
                    gpu.surface.configure(&gpu.device, &gpu.config);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed && !event.repeat {
                    if let Key::Character(character) = &event.logical_key {
                        if character.as_str().eq_ignore_ascii_case("h") {
                            self.hud_visible = !self.hud_visible;
                        }
                    }
                }
            }
            WindowEvent::RedrawRequested => self.render(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(stop) = &self.stop {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                event_loop.exit();
                return;
            }
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

/// Opens the native stream window with a caller-provided frame sink.
pub fn open_window(sink: FrameSink) -> Result<(), String> {
    open_window_with_label(sink, "")
}

/// Opens the native stream window with a HUD label (codec, source).
pub fn open_window_with_label(sink: FrameSink, label: &str) -> Result<(), String> {
    open_window_with_label_and_stop(sink, label, None)
}

/// Opens the window and closes it when `stop` is set by the session.
pub fn open_window_with_label_and_stop(
    sink: FrameSink,
    label: &str,
    stop: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<(), String> {
    let event_loop = EventLoop::new().map_err(|error| format!("event loop failed: {error}"))?;
    let mut app = StreamApp::new(sink, label.to_string(), stop);
    event_loop
        .run_app(&mut app)
        .map_err(|error| format!("stream window failed: {error}"))?;
    if let Some(error) = app.error {
        return Err(error);
    }
    Ok(())
}

/// Opens the stream window with an animated test pattern.
pub fn open_demo_window() -> Result<(), String> {
    let sink = FrameSink::new();
    let producer = sink.clone();
    std::thread::spawn(move || {
        let mut tick = 0_u32;
        loop {
            producer.publish(test_pattern(960, 540, tick));
            tick = tick.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(33));
        }
    });
    open_window_with_label(sink, "test pattern")
}

fn test_pattern(width: u32, height: u32, tick: u32) -> VideoFrame {
    const BARS: [(u8, u8, u8); 7] = [
        (235, 64, 52),
        (242, 148, 48),
        (244, 214, 72),
        (96, 200, 96),
        (72, 156, 240),
        (132, 96, 220),
        (220, 120, 200),
    ];
    let mut rgba = vec![0_u8; VideoFrame::byte_len(width, height)];
    let bar_width = (width / BARS.len() as u32).max(1);
    let band = (tick * 7) % width;
    for y in 0..height {
        for x in 0..width {
            let mut color = BARS[((x / bar_width) as usize).min(BARS.len() - 1)];
            if x >= band && x < band.saturating_add(40) {
                color = (245, 245, 245);
            }
            if y > height * 2 / 3 {
                color = (24, 28, 36);
            }
            let index = ((y * width + x) * 4) as usize;
            rgba[index] = color.0;
            rgba[index + 1] = color.1;
            rgba[index + 2] = color.2;
            rgba[index + 3] = 255;
        }
    }
    VideoFrame::new(width, height, rgba).expect("frame size matches")
}
