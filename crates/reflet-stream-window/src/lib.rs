//! Native stream surface.
//!
//! Dioxus Desktop renders inside a webview, which is not a good surface for
//! 60 fps video. The stream window is therefore a native `winit` + `wgpu`
//! window on every desktop platform. Decoded RGBA frames are published through
//! a [`FrameSink`]; the window keeps the latest one, uploads it as a texture
//! and draws it as a letterboxed fullscreen quad.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::HostTrait;
use egui::{Color32, FontData, FontDefinitions, FontFamily, Stroke};
use glyphon::{
    Attrs, Buffer as TextBuffer, Cache, Color, Family, FontSystem, Metrics, Resolution, Shaping,
    SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
};
use reflet_core::audio_levels::AudioLevels;
use reflet_core::stream_controls::{InputDeviceInfo, StreamControls};
use reflet_core::video_frame::{PixelFormat, VideoFrame};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

const SHADER: &str = include_str!("shader.wgsl");
const HUD_SHADER: &str = include_str!("hud.wgsl");
const FRAME_BYTES_PER_ROW_ALIGNMENT: u32 = 256;
const SPACE_GROTESK: &[u8] = include_bytes!("../assets/space-grotesk.ttf");
const PLUS_JAKARTA: &[u8] = include_bytes!("../assets/plus-jakarta-sans.ttf");
const ACCENT: Color32 = Color32::from_rgb(37, 99, 235);
const PANEL: Color32 = Color32::from_rgba_premultiplied(9, 9, 10, 150);
const HAIRLINE: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
const TEXT: Color32 = Color32::from_rgb(244, 244, 245);

fn aspect_fit_scale(
    surface_width: u32,
    surface_height: u32,
    video_width: u32,
    video_height: u32,
) -> (f32, f32) {
    if surface_width == 0 || surface_height == 0 || video_width == 0 || video_height == 0 {
        return (1.0, 1.0);
    }
    let surface_aspect = surface_width as f32 / surface_height as f32;
    let video_aspect = video_width as f32 / video_height as f32;
    if surface_aspect > video_aspect {
        (video_aspect / surface_aspect, 1.0)
    } else {
        (1.0, surface_aspect / video_aspect)
    }
}

fn aligned_row_bytes(row_bytes: u32) -> u32 {
    row_bytes.div_ceil(FRAME_BYTES_PER_ROW_ALIGNMENT) * FRAME_BYTES_PER_ROW_ALIGNMENT
}

fn pad_frame_rows(
    staging: &mut Vec<u8>,
    pixels: &[u8],
    width: u32,
    height: u32,
    row_bytes: u32,
    padded_row: u32,
) {
    let row_bytes = row_bytes as usize;
    let padded_row = padded_row as usize;
    let height = height as usize;
    debug_assert_eq!(row_bytes, width as usize * 4);
    debug_assert_eq!(pixels.len(), row_bytes * height);
    staging.clear();
    staging.resize(padded_row * height, 0);
    for row in 0..height {
        let src = row * row_bytes;
        let dst = row * padded_row;
        staging[dst..dst + row_bytes].copy_from_slice(&pixels[src..src + row_bytes]);
    }
}

fn configure_egui(ctx: &egui::Context) {
    // SVG icons (lucide) and the PlayStation logo render through egui_extras.
    egui_extras::install_image_loaders(ctx);
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "plus-jakarta".to_string(),
        FontData::from_static(PLUS_JAKARTA).into(),
    );
    fonts.font_data.insert(
        "space-grotesk".to_string(),
        FontData::from_static(SPACE_GROTESK).into(),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "plus-jakarta".to_string());
    fonts.families.insert(
        FontFamily::Name("display".into()),
        vec!["space-grotesk".to_string()],
    );
    ctx.set_fonts(fonts);

    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = Color32::TRANSPARENT;
    style.visuals.window_fill = PANEL;
    style.visuals.extreme_bg_color = Color32::from_rgba_unmultiplied(255, 255, 255, 8);
    style.visuals.selection.bg_fill = ACCENT;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, TEXT);
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgba_unmultiplied(255, 255, 255, 10);
    style.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, HAIRLINE);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(255, 255, 255, 20);
    style.visuals.widgets.hovered.bg_stroke =
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 36));
    style.visuals.widgets.active.bg_fill = ACCENT;
    style.spacing.item_spacing = egui::vec2(9.0, 8.0);
    style.spacing.button_padding = egui::vec2(11.0, 6.0);
    ctx.set_style(style);
}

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

type FrameWaker = Box<dyn Fn() + Send + Sync>;

/// Latest-wins frame queue shared with the decoder.
#[derive(Clone, Default)]
pub struct FrameSink {
    frame: Arc<Mutex<Option<VideoFrame>>>,
    generation: Arc<AtomicU64>,
    waker: Arc<Mutex<Option<FrameWaker>>>,
}

impl FrameSink {
    /// Creates an empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the callback invoked after a frame is published to wake the window.
    pub fn set_waker(&self, waker: FrameWaker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(waker);
        }
    }

    /// Publishes a frame, replacing any frame not yet presented.
    pub fn publish(&self, frame: VideoFrame) {
        if let Ok(mut slot) = self.frame.lock() {
            *slot = Some(frame);
            self.generation.fetch_add(1, Ordering::Release);
        }
        if let Ok(waker) = self.waker.lock() {
            if let Some(waker) = waker.as_ref() {
                waker();
            }
        }
    }

    /// Takes the newest frame, if any.
    pub fn take_latest(&self) -> Option<VideoFrame> {
        self.frame.lock().ok().and_then(|mut slot| slot.take())
    }

    /// Monotonic counter incremented for every published frame.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

struct FrameTexture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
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
    staging: Vec<u8>,
    egui_renderer: egui_wgpu::Renderer,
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
    last_present: Option<Instant>,
    intervals_short: u32,
    intervals_long: u32,
    fps: f32,
    label: String,
    text: String,
    dirty: bool,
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
            last_present: None,
            intervals_short: 0,
            intervals_long: 0,
            fps: 0.0,
            label,
            text: String::new(),
            dirty: true,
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
            self.dirty = true;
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
        let now = Instant::now();
        if let Some(previous) = self.last_present {
            let interval = now.duration_since(previous);
            if interval < Duration::from_millis(12) {
                self.intervals_short += 1;
            } else if interval > Duration::from_millis(20) {
                self.intervals_long += 1;
            }
        }
        self.last_present = Some(now);
        let elapsed = now.duration_since(self.last_update);
        if elapsed >= Duration::from_millis(500) {
            let measured = self.frames as f32 / elapsed.as_secs_f32();
            self.fps = if self.fps == 0.0 {
                measured
            } else {
                self.fps * 0.8 + measured * 0.2
            };
            self.frames = 0;
            self.last_update = now;
            if std::env::var_os("REFLET_STREAM_TRACE").is_some() {
                eprintln!(
                    "stream-window: presented {:.1} fps (measured {:.1}, short={} long={})",
                    self.fps, measured, self.intervals_short, self.intervals_long
                );
            }
            self.intervals_short = 0;
            self.intervals_long = 0;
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
            self.dirty = true;
        }
    }

    fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if !self.dirty {
            return;
        }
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
        } else {
            self.dirty = false;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayAction {
    ToggleFullscreen,
    Close,
}

/// Intents collected by one overlay frame, applied after the egui pass.
#[derive(Default)]
struct OverlayIntents {
    mute: bool,
    ps: bool,
    action: Option<OverlayAction>,
    audio_device: Option<String>,
    controller: Option<String>,
}

/// Read-only view of the state the bar renders.
struct OverlayBar<'a> {
    muted: bool,
    fullscreen: bool,
    has_controls: bool,
    audio_devices: &'a [String],
    audio_device: Option<&'a str>,
    controller_devices: &'a [InputDeviceInfo],
    controller_request: Option<&'a str>,
}

impl OverlayBar<'_> {
    fn show(&self, ctx: &egui::Context, volume: &mut f32, intents: &mut OverlayIntents) -> bool {
        let area = egui::Area::new(egui::Id::new("reflet-controls"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -22.0))
            .interactable(true);
        let response = area.show(ctx, |ui| {
            egui::Frame::new()
                .fill(PANEL)
                .stroke(Stroke::new(1.0_f32, HAIRLINE))
                .corner_radius(14)
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.spacing_mut().interact_size.y = 26.0;
                        if ps_button(ui).clicked() {
                            intents.ps = true;
                        }
                        ui.separator();
                        let volume_icon = if self.muted {
                            svg_image("volume-x", ICON_VOLUME_MUTED)
                        } else {
                            svg_image("volume-2", ICON_VOLUME)
                        };
                        if icon_button(ui, "Mute (M)", volume_icon).clicked() {
                            intents.mute = true;
                        }
                        ui.spacing_mut().slider_width = 110.0;
                        ui.add(
                            egui::Slider::new(volume, 0.0..=100.0)
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        ui.separator();
                        if self.has_controls {
                            audio_combo(ui, self.audio_devices, self.audio_device, intents);
                            controller_combo(
                                ui,
                                self.controller_devices,
                                self.controller_request,
                                intents,
                            );
                            ui.separator();
                        }
                        let fullscreen_icon = if self.fullscreen {
                            svg_image("minimize-2", ICON_FULLSCREEN_EXIT)
                        } else {
                            svg_image("maximize-2", ICON_FULLSCREEN_ENTER)
                        };
                        if icon_button(ui, "Fullscreen (F)", fullscreen_icon).clicked() {
                            intents.action = Some(OverlayAction::ToggleFullscreen);
                        }
                        if icon_button(ui, "Stop the stream", svg_image("close", ICON_CLOSE))
                            .clicked()
                        {
                            intents.action = Some(OverlayAction::Close);
                        }
                    });
                });
        });
        response.response.hovered()
    }
}

/// Builds the egui overlay frame and applies its intents to the session
/// handles; returns the pieces the GPU pass needs.
fn overlay_frame(
    app: &mut StreamApp,
) -> Option<(
    egui::TexturesDelta,
    Vec<egui::epaint::ClippedPrimitive>,
    f32,
)> {
    app.refresh_audio_devices();
    let controller_devices = app
        .controls
        .as_ref()
        .map(|controls| controls.input.devices())
        .unwrap_or_default();
    let controller_request = app
        .controls
        .as_ref()
        .and_then(|controls| controls.input.requested());
    let audio_devices = app.audio_devices.clone();
    let audio_device = app.audio_device.clone();
    let has_controls = app.controls.is_some();
    let fullscreen = app.fullscreen;
    let muted = app.levels.muted();
    let mut volume = app.levels.volume() * 100.0;
    let mut intents = OverlayIntents::default();
    let mut hovered = false;

    let window = app.window.clone()?;
    let egui_state = app.egui_state.as_mut()?;
    let raw = egui_state.take_egui_input(window.as_ref());
    let egui_ctx = app.egui_ctx.clone();
    let bar = OverlayBar {
        muted,
        fullscreen,
        has_controls,
        audio_devices: &audio_devices,
        audio_device: audio_device.as_deref(),
        controller_devices: &controller_devices,
        controller_request: controller_request.as_deref(),
    };
    let mut output = egui_ctx.run(raw, |ctx| {
        hovered = bar.show(ctx, &mut volume, &mut intents);
    });
    egui_state.handle_platform_output(window.as_ref(), output.platform_output.clone());
    app.controls_hovered = hovered;
    app.levels.set_volume(volume / 100.0);
    if intents.mute {
        app.levels.set_muted(!muted);
    }
    if intents.ps {
        if let Some(controls) = &app.controls {
            controls.buttons.press(reflet_core::feedback::PS);
        }
    }
    if let Some(device) = intents.audio_device {
        app.audio_device = if device.is_empty() {
            None
        } else {
            Some(device.clone())
        };
        if let Some(controls) = &app.controls {
            controls.audio.set_device(device);
        }
    }
    if let Some(device) = intents.controller {
        if let Some(controls) = &app.controls {
            controls.input.set_requested(if device.is_empty() {
                None
            } else {
                Some(device)
            });
        }
    }
    match intents.action {
        Some(OverlayAction::ToggleFullscreen) => app.toggle_fullscreen(),
        Some(OverlayAction::Close) => app.close_requested = true,
        None => {}
    }
    let pixels_per_point = window.scale_factor() as f32;
    let primitives = egui_ctx.tessellate(std::mem::take(&mut output.shapes), pixels_per_point);
    Some((output.textures_delta, primitives, pixels_per_point))
}

impl StreamApp {
    /// Refreshes the cached output device list every few seconds.
    fn refresh_audio_devices(&mut self) {
        if self.audio_devices_at.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.audio_devices_at = Instant::now();
        let host = cpal::default_host();
        let mut devices = Vec::new();
        if let Ok(list) = host.output_devices() {
            for device in list {
                devices.push(device.to_string());
            }
        }
        self.audio_devices = devices;
    }
}

const ICON_VOLUME: &[u8] = include_bytes!("../assets/icons/volume-2.svg");
const ICON_VOLUME_MUTED: &[u8] = include_bytes!("../assets/icons/volume-x.svg");
const ICON_FULLSCREEN_ENTER: &[u8] = include_bytes!("../assets/icons/maximize-2.svg");
const ICON_FULLSCREEN_EXIT: &[u8] = include_bytes!("../assets/icons/minimize-2.svg");
const ICON_CLOSE: &[u8] = include_bytes!("../assets/icons/x.svg");
const ICON_PLAYSTATION: &[u8] = include_bytes!("../assets/icons/playstation.svg");

/// Builds an egui image from embedded SVG bytes (rendered by egui_extras).
fn svg_image(name: &'static str, bytes: &'static [u8]) -> egui::Image<'static> {
    egui::Image::new(egui::ImageSource::Bytes {
        uri: format!("bytes:///{name}.svg").into(),
        bytes: egui::load::Bytes::Static(bytes),
    })
}

/// Round PlayStation button, like the one on the controller.
fn ps_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(30.0, 26.0), egui::Sense::click());
    let painter = ui.painter_at(rect);
    let center = rect.center();
    let radius = rect.height() * 0.5;
    painter.circle_filled(
        center,
        radius,
        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 14),
    );
    painter.circle_stroke(center, radius, Stroke::new(1.0_f32, HAIRLINE));
    let logo = svg_image("playstation", ICON_PLAYSTATION)
        .fit_to_exact_size(egui::vec2(13.0, 13.0))
        .tint(TEXT);
    logo.paint_at(
        ui,
        egui::Rect::from_center_size(center, egui::vec2(13.0, 13.0)),
    );
    response.on_hover_text("PlayStation button")
}

/// A small lucide icon button, uniformly sized so the bar stays aligned.
fn icon_button(ui: &mut egui::Ui, tooltip: &str, icon: egui::Image<'static>) -> egui::Response {
    let image = icon.fit_to_exact_size(egui::vec2(16.0, 16.0)).tint(TEXT);
    let button =
        egui::Button::image(image).fill(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 8));
    ui.add_sized(egui::vec2(30.0, 26.0), button)
        .on_hover_text(tooltip)
}

/// Audio output picker.
fn audio_combo(
    ui: &mut egui::Ui,
    devices: &[String],
    current: Option<&str>,
    intents: &mut OverlayIntents,
) {
    let selected = current.unwrap_or("");
    let label = if selected.is_empty() {
        "Default output".to_string()
    } else {
        selected.to_string()
    };
    egui::ComboBox::from_id_salt("reflet-audio-device")
        .width(150.0)
        .selected_text(label)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(selected.is_empty(), "Default output")
                .clicked()
            {
                intents.audio_device = Some(String::new());
            }
            for device in devices {
                if ui
                    .selectable_label(device == selected, device.as_str())
                    .clicked()
                {
                    intents.audio_device = Some(device.clone());
                }
            }
        });
}

/// Controller picker; "Automatic" keeps the USB-preferred default.
fn controller_combo(
    ui: &mut egui::Ui,
    devices: &[InputDeviceInfo],
    current: Option<&str>,
    intents: &mut OverlayIntents,
) {
    let selected = current.unwrap_or("");
    let label = if selected.is_empty() {
        "Automatic controller".to_string()
    } else {
        selected.to_string()
    };
    egui::ComboBox::from_id_salt("reflet-controller")
        .width(150.0)
        .selected_text(label)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(selected.is_empty(), "Automatic")
                .clicked()
            {
                intents.controller = Some(String::new());
            }
            for device in devices {
                let text = format!("{} · {}", device.name, device.transport);
                if ui.selectable_label(device.name == selected, text).clicked() {
                    intents.controller = Some(device.name.clone());
                }
            }
        });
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
    levels: AudioLevels,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    controls_visible: bool,
    controls_hovered: bool,
    last_activity: Instant,
    fullscreen: bool,
    close_requested: bool,
    modifiers: ModifiersState,
    last_click: Option<Instant>,
    last_drawn_generation: u64,
    last_redraw_generation: u64,
    render_count: u64,
    upload_count: u64,
    upload_ns: u64,
    acquire_ns: u64,
    submit_ns: u64,
    summary_at: Instant,
    controls: Option<Arc<StreamControls>>,
    audio_devices: Vec<String>,
    audio_devices_at: Instant,
    audio_device: Option<String>,
}

impl StreamApp {
    fn new(
        sink: FrameSink,
        hud_label: String,
        stop: Option<Arc<std::sync::atomic::AtomicBool>>,
        levels: AudioLevels,
        controls: Option<Arc<StreamControls>>,
    ) -> Self {
        let egui_ctx = egui::Context::default();
        configure_egui(&egui_ctx);
        Self {
            window: None,
            gpu: None,
            sink,
            stop,
            hud: None,
            hud_visible: std::env::var("REFLET_HUD").map_or(true, |value| value != "0"),
            hud_label,
            error: None,
            levels,
            egui_ctx,
            egui_state: None,
            controls_visible: true,
            controls_hovered: false,
            last_activity: Instant::now(),
            fullscreen: false,
            close_requested: false,
            modifiers: ModifiersState::empty(),
            last_click: None,
            last_drawn_generation: 0,
            last_redraw_generation: 0,
            render_count: 0,
            upload_count: 0,
            upload_ns: 0,
            acquire_ns: 0,
            submit_ns: 0,
            summary_at: Instant::now(),
            controls,
            audio_devices: Vec::new(),
            audio_devices_at: Instant::now() - Duration::from_secs(10),
            audio_device: None,
        }
    }

    fn initialize(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("REFLET — Stream")
                        .with_active(true)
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
        let present_mode = match std::env::var("REFLET_PRESENT_MODE").as_deref() {
            Ok("fifo") => wgpu::PresentMode::Fifo,
            Ok("immediate") if caps.present_modes.contains(&wgpu::PresentMode::Immediate) => {
                wgpu::PresentMode::Immediate
            }
            Ok("auto") if caps.present_modes.contains(&wgpu::PresentMode::AutoNoVsync) => {
                wgpu::PresentMode::AutoNoVsync
            }
            _ if caps.present_modes.contains(&wgpu::PresentMode::AutoNoVsync) => {
                wgpu::PresentMode::AutoNoVsync
            }
            _ if caps.present_modes.contains(&wgpu::PresentMode::Immediate) => {
                wgpu::PresentMode::Immediate
            }
            _ => wgpu::PresentMode::Fifo,
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: caps.formats[0],
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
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
        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            None,
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let egui_renderer = egui_wgpu::Renderer::new(&device, config.format, None, 1, false);
        window.set_cursor_visible(true);

        self.window = Some(window.clone());
        self.hud = Some(hud);
        self.egui_state = Some(egui_state);
        if let Some(window) = &self.window {
            window.request_redraw();
        }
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
            staging: Vec::new(),
            egui_renderer,
        });
        window.focus_window();
        window.request_redraw();
        Ok(())
    }

    fn upload(&mut self, frame: &VideoFrame) {
        let Some(gpu) = &mut self.gpu else {
            return;
        };
        let texture_format = match frame.format {
            PixelFormat::Rgba8 => wgpu::TextureFormat::Rgba8UnormSrgb,
            PixelFormat::Bgra8 => wgpu::TextureFormat::Bgra8UnormSrgb,
        };
        let recreate = match &gpu.frame {
            Some(existing) => {
                existing.width != frame.width
                    || existing.height != frame.height
                    || existing.format != texture_format
            }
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
                format: texture_format,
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
                format: texture_format,
            });
        }

        let row_bytes = frame.width * 4;
        let padded_row = aligned_row_bytes(row_bytes);
        let (data, bytes_per_row): (&[u8], u32) = if padded_row == row_bytes {
            (&frame.pixels, row_bytes)
        } else {
            pad_frame_rows(
                &mut gpu.staging,
                &frame.pixels,
                frame.width,
                frame.height,
                row_bytes,
                padded_row,
            );
            (&gpu.staging, padded_row)
        };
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
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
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
        let render_started = Instant::now();
        let generation = self.sink.generation();
        let mut frame_taken = false;
        if generation != self.last_drawn_generation {
            if let Some(frame) = self.sink.take_latest() {
                frame_taken = true;
                self.upload(&frame);
                if let Some(hud) = &mut self.hud {
                    hud.fit_video(frame.width, frame.height);
                    hud.tick();
                }
                if let Some(gpu) = &self.gpu {
                    let (scale_x, scale_y) = aspect_fit_scale(
                        gpu.config.width,
                        gpu.config.height,
                        frame.width,
                        frame.height,
                    );
                    let mut uniform = [0_u8; 16];
                    uniform[0..4].copy_from_slice(&scale_x.to_ne_bytes());
                    uniform[4..8].copy_from_slice(&scale_y.to_ne_bytes());
                    gpu.queue.write_buffer(&gpu.uniform_buffer, 0, &uniform);
                }
                self.last_drawn_generation = generation;
            }
        }

        let mut overlay = None;
        if self.controls_visible {
            overlay = overlay_frame(self);
        } else {
            self.controls_hovered = false;
        }

        let Some(gpu) = &mut self.gpu else {
            return;
        };
        let upload_elapsed = render_started.elapsed();
        let acquire_started = Instant::now();
        let frame = match gpu.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                return;
            }
            Err(_) => return,
        };
        let acquire_elapsed = acquire_started.elapsed();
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
        let egui_screen =
            overlay
                .as_ref()
                .map(|(_, _, pixels_per_point)| egui_wgpu::ScreenDescriptor {
                    size_in_pixels: [gpu.config.width, gpu.config.height],
                    pixels_per_point: *pixels_per_point,
                });
        if let (Some((textures, primitives, _)), Some(screen)) = (&overlay, &egui_screen) {
            for (id, delta) in &textures.set {
                gpu.egui_renderer
                    .update_texture(&gpu.device, &gpu.queue, *id, delta);
            }
            let commands = gpu.egui_renderer.update_buffers(
                &gpu.device,
                &gpu.queue,
                &mut encoder,
                primitives.as_slice(),
                screen,
            );
            gpu.queue.submit(commands);
        }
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
        if let (Some((_, primitives, _)), Some(screen)) = (&overlay, &egui_screen) {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("reflet-overlay-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            gpu.egui_renderer
                .render(&mut pass.forget_lifetime(), primitives.as_slice(), screen);
        }
        let submit_started = Instant::now();
        gpu.queue.submit([encoder.finish()]);
        frame.present();
        let submit_elapsed = submit_started.elapsed();
        let render_elapsed = render_started.elapsed();
        if std::env::var_os("REFLET_STREAM_TRACE").is_some() && self.render_count < 40 {
            eprintln!(
                "stream-window: render #{} gen={generation} last_drawn={} taken={frame_taken} acquire={acquire_elapsed:?}",
                self.render_count, self.last_drawn_generation
            );
        }
        self.render_count += 1;
        if frame_taken {
            self.upload_count += 1;
        }
        self.upload_ns += upload_elapsed.as_nanos() as u64;
        self.acquire_ns += acquire_elapsed.as_nanos() as u64;
        self.submit_ns += submit_elapsed.as_nanos() as u64;
        if std::env::var_os("REFLET_STREAM_TRACE").is_some()
            && render_elapsed >= Duration::from_millis(20)
        {
            eprintln!(
                "stream-window: render took {render_elapsed:?} (taken={frame_taken} upload={upload_elapsed:?} acquire={acquire_elapsed:?} submit={submit_elapsed:?} surface={}x{})",
                gpu.config.width, gpu.config.height
            );
        }
        if self.summary_at.elapsed() >= Duration::from_secs(2) {
            if std::env::var_os("REFLET_STREAM_TRACE").is_some() {
                let seconds = self.summary_at.elapsed().as_secs_f64();
                let renders = self.render_count.max(1) as f64;
                eprintln!(
                    "stream-window: {:.1} renders/s, {:.1} uploads/s, avg upload {:.2}ms acquire {:.2}ms submit {:.2}ms",
                    self.render_count as f64 / seconds,
                    self.upload_count as f64 / seconds,
                    self.upload_ns as f64 / 1e6 / renders,
                    self.acquire_ns as f64 / 1e6 / renders,
                    self.submit_ns as f64 / 1e6 / renders,
                );
            }
            self.render_count = 0;
            self.upload_count = 0;
            self.upload_ns = 0;
            self.acquire_ns = 0;
            self.submit_ns = 0;
            self.summary_at = Instant::now();
        }
        if let Some((textures, _, _)) = &overlay {
            for id in &textures.free {
                gpu.egui_renderer.free_texture(id);
            }
        }
    }
    fn show_controls(&mut self) {
        self.controls_visible = true;
        self.last_activity = Instant::now();
        if let Some(window) = &self.window {
            window.set_cursor_visible(true);
            window.request_redraw();
        }
    }

    fn set_fullscreen(&mut self, value: bool) {
        if let Some(window) = &self.window {
            window.set_fullscreen(if value {
                Some(Fullscreen::Borderless(None))
            } else {
                None
            });
            self.fullscreen = value;
        }
        self.show_controls();
    }

    fn toggle_fullscreen(&mut self) {
        self.set_fullscreen(!self.fullscreen);
    }
}

impl ApplicationHandler<()> for StreamApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(error) = self.initialize(event_loop) {
            self.error = Some(error);
            event_loop.exit();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        let generation = self.sink.generation();
        if generation != self.last_redraw_generation {
            self.last_redraw_generation = generation;
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        // egui-winit reports `repaint: true` for RedrawRequested itself; waking
        // the overlay on a redraw would schedule the next redraw forever and
        // spin the render loop twice per presented frame.
        if !matches!(event, WindowEvent::RedrawRequested) {
            if let (Some(window), Some(egui_state)) = (&self.window, self.egui_state.as_mut()) {
                let response = egui_state.on_window_event(window.as_ref(), &event);
                if response.repaint {
                    window.request_redraw();
                }
            }
        }

        match event {
            WindowEvent::CloseRequested => self.close_requested = true,
            WindowEvent::Resized(size) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.config.width = size.width.max(1);
                    gpu.config.height = size.height.max(1);
                    gpu.surface.configure(&gpu.device, &gpu.config);
                }
            }
            WindowEvent::CursorMoved { .. } | WindowEvent::MouseWheel { .. } => {
                self.show_controls();
            }
            WindowEvent::Focused(true) => {
                self.show_controls();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.show_controls();
                if state == ElementState::Pressed
                    && button == MouseButton::Left
                    && !self.controls_hovered
                {
                    if let Some(last) = self.last_click {
                        if last.elapsed() <= Duration::from_millis(320) {
                            self.last_click = None;
                            self.toggle_fullscreen();
                        } else {
                            self.last_click = Some(Instant::now());
                        }
                    } else {
                        self.last_click = Some(Instant::now());
                    }
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed && !event.repeat {
                    self.show_controls();
                    match &event.logical_key {
                        Key::Character(character) => match character.to_lowercase().as_str() {
                            "h" => self.hud_visible = !self.hud_visible,
                            "f" => self.toggle_fullscreen(),
                            "m" => self.levels.set_muted(!self.levels.muted()),
                            "w" if self.modifiers.super_key() => self.close_requested = true,
                            _ => {}
                        },
                        Key::Named(NamedKey::Escape) => {
                            if self.fullscreen {
                                self.set_fullscreen(false);
                            } else {
                                self.close_requested = true;
                            }
                        }
                        Key::Named(NamedKey::ArrowUp) => {
                            let volume = (self.levels.volume() + 0.05).min(1.0);
                            self.levels.set_volume(volume);
                        }
                        Key::Named(NamedKey::ArrowDown) => {
                            let volume = (self.levels.volume() - 0.05).max(0.0);
                            self.levels.set_volume(volume);
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::RedrawRequested => self.render(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.close_requested {
            if let Some(stop) = &self.stop {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            event_loop.exit();
            return;
        }
        if let Some(stop) = &self.stop {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                event_loop.exit();
                return;
            }
        }
        // Keep the overlay and close request responsive.
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(4),
        ));
        if self.controls_visible
            && !self.controls_hovered
            && self.last_activity.elapsed() > Duration::from_millis(5000)
        {
            self.controls_visible = false;
            if let Some(window) = &self.window {
                window.set_cursor_visible(false);
                window.request_redraw();
            }
        }
        let generation = self.sink.generation();
        if generation != self.last_redraw_generation {
            self.last_redraw_generation = generation;
            if let Some(window) = &self.window {
                window.request_redraw();
            }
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
    open_window_with_label_and_stop_and_levels(sink, label, stop, AudioLevels::default(), None)
}

/// Opens the window with shared live audio levels and the stream controls.
pub fn open_window_with_label_and_stop_and_levels(
    sink: FrameSink,
    label: &str,
    stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    levels: AudioLevels,
    controls: Option<Arc<StreamControls>>,
) -> Result<(), String> {
    let event_loop = EventLoop::with_user_event()
        .build()
        .map_err(|error| format!("event loop failed: {error}"))?;
    let proxy = event_loop.create_proxy();
    sink.set_waker(Box::new(move || {
        let _ = proxy.send_event(());
    }));
    let mut app = StreamApp::new(sink, label.to_string(), stop, levels, controls);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_fit_scales_the_shorter_axis() {
        let (x, y) = aspect_fit_scale(1920, 1080, 1920, 1080);
        assert!((x - 1.0).abs() < 1e-6);
        assert!((y - 1.0).abs() < 1e-6);

        // 4:3 video in a 16:9 surface gets pillarboxed horizontally.
        let (x, y) = aspect_fit_scale(1920, 1080, 1024, 768);
        assert!((x - 0.75).abs() < 1e-5);
        assert!((y - 1.0).abs() < 1e-6);

        // 16:9 video in a 4:3 surface gets letterboxed vertically.
        let (x, y) = aspect_fit_scale(1024, 768, 1920, 1080);
        assert!((x - 1.0).abs() < 1e-6);
        assert!((y - 0.75).abs() < 1e-5);

        // Portrait video stays inside a landscape surface.
        let (x, y) = aspect_fit_scale(1600, 900, 1080, 1920);
        assert!(x < 0.5 && x > 0.3);
        assert!((y - 1.0).abs() < 1e-6);

        assert_eq!(aspect_fit_scale(0, 1080, 1920, 1080), (1.0, 1.0));
        assert_eq!(aspect_fit_scale(1920, 1080, 0, 0), (1.0, 1.0));
    }

    #[test]
    fn row_padding_matches_wgpu_alignment_rules() {
        assert_eq!(aligned_row_bytes(4), 256);
        assert_eq!(aligned_row_bytes(256), 256);
        assert_eq!(aligned_row_bytes(260), 512);
        assert_eq!(aligned_row_bytes(7680), 7680);

        let pixels: Vec<u8> = (0..24_u8).collect();
        let mut staging = vec![9_u8; 7];
        pad_frame_rows(&mut staging, &pixels, 2, 3, 8, 256);
        assert_eq!(staging.len(), 256 * 3);
        assert_eq!(&staging[0..8], &pixels[0..8]);
        assert_eq!(&staging[256..264], &pixels[8..16]);
        assert_eq!(&staging[512..520], &pixels[16..24]);
        assert!(staging[8..256].iter().all(|byte| *byte == 0));
        assert!(staging[520..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn frame_sink_is_latest_wins_and_wakes_the_window() {
        let sink = FrameSink::new();
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let woken_clone = Arc::clone(&woken);
        sink.set_waker(Box::new(move || {
            woken_clone.fetch_add(1, Ordering::Relaxed);
        }));
        assert_eq!(sink.generation(), 0);
        assert!(sink.take_latest().is_none());

        let first = VideoFrame::new(2, 2, vec![1; 16]).expect("frame");
        let second = VideoFrame::new(2, 2, vec![2; 16]).expect("frame");
        sink.publish(first);
        sink.publish(second.clone());
        assert_eq!(sink.generation(), 2);
        assert_eq!(woken.load(Ordering::Relaxed), 2);

        let latest = sink.take_latest().expect("latest frame");
        assert_eq!(latest, second);
        assert!(sink.take_latest().is_none());
    }

    #[test]
    fn wgpu_video_pipeline_renders_an_offscreen_frame() {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::default(),
            force_fallback_adapter: false,
            compatible_surface: None,
        }))
        .or_else(|| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::default(),
                force_fallback_adapter: true,
                compatible_surface: None,
            }))
        });
        let Some(adapter) = adapter else {
            if std::env::var_os("REFLET_E2E_GPU").is_some() {
                panic!("no wgpu adapter available while REFLET_E2E_GPU is set");
            }
            eprintln!("skipping wgpu offscreen test: no adapter available");
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
                .expect("wgpu device");

        let _hud_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reflet-hud-test"),
            source: wgpu::ShaderSource::Wgsl(HUD_SHADER.into()),
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reflet-video-test"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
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
            label: None,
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
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (scale_x, scale_y) = aspect_fit_scale(64, 36, 64, 64);
        let mut uniform = [0_u8; 16];
        uniform[0..4].copy_from_slice(&scale_x.to_ne_bytes());
        uniform[4..8].copy_from_slice(&scale_y.to_ne_bytes());
        queue.write_buffer(&uniform_buffer, 0, &uniform);
        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&uniform_layout, &texture_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("reflet-video-test-pipeline"),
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
                    format,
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

        let source = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("reflet-source-test"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let red = [255_u8, 0, 0, 255].repeat(64 * 64);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &source,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &red,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(64 * 4),
                rows_per_image: Some(64),
            },
            wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
        );
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let texture_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("reflet-target-test"),
            size: wgpu::Extent3d {
                width: 64,
                height: 36,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("reflet-test-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 1.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &uniform_bind_group, &[]);
            pass.set_bind_group(1, &texture_bind_group, &[]);
            pass.draw(0..6, 0..1);
        }
        let row_bytes: u32 = 64 * 4;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("reflet-readback-test"),
            size: u64::from(row_bytes) * 36,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(36),
                },
            },
            wgpu::Extent3d {
                width: 64,
                height: 36,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        device.poll(wgpu::Maintain::Wait);
        rx.recv_timeout(Duration::from_secs(5))
            .expect("map callback")
            .expect("map readback");
        let data = slice.get_mapped_range();
        let pixel = |x: usize, y: usize| {
            let offset = y * row_bytes as usize + x * 4;
            (data[offset], data[offset + 1], data[offset + 2])
        };
        let center = pixel(32, 18);
        assert!(
            center.0 > 200 && center.1 < 40 && center.2 < 40,
            "{center:?}"
        );
        let left = pixel(0, 18);
        assert!(left.0 < 40 && left.2 > 200, "{left:?}");
        drop(data);
        readback.unmap();
    }
}
