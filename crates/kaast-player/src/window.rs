//! Finestra del player: mostra l'immagine giusta per l'orologio di riproduzione.
//!
//! Le immagini arrivano in RGBA e vengono caricate in una texture; un triangolo che
//! copre lo schermo le disegna mantenendo le proporzioni (bande nere ai lati).
//! F o doppio clic: schermo intero. Esc: esce dallo schermo intero. Q: chiude.
//! Spazio o K: pausa e ripresa per tutti. Frecce sinistra e destra (o J e L): 10 s
//! indietro e avanti; frecce su e giù: 1 minuto avanti e indietro.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use kaast_net::Action;

use crate::Pipeline;

/// Salto con le frecce sinistra e destra.
const SEEK_SHORT_US: i64 = 10_000_000;
/// Salto con le frecce su e giù.
const SEEK_LONG_US: i64 = 60_000_000;

/// Tempo in formato h:mm:ss o m:ss.
pub fn format_time(us: i64) -> String {
    let s = us.max(0) / 1_000_000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

const SHADER: &str = r#"
struct Out { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    // Un triangolo grande che copre tutta l'area di disegno.
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: Out;
    o.pos = vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(xy.x, 1.0 - xy.y);
    return o;
}

@group(0) @binding(0) var img: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@fragment
fn fs(o: Out) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(img, samp, o.uv).rgb, 1.0);
}
"#;

/// Apre la finestra e la tiene aggiornata finché l'utente la chiude o la trasmissione
/// finisce. Va chiamata dal thread principale.
/// `waiting` è il testo da mostrare prima che la riproduzione parta.
pub fn run(pipeline: Arc<Pipeline>, title: String, waiting: &str) -> Result<(), String> {
    let event_loop = EventLoop::new().map_err(|e| e.to_string())?;
    let mut app = App {
        pipeline,
        title,
        waiting: waiting.to_owned(),
        window: None,
        gfx: None,
        last_title_update: Instant::now(),
        last_click: None,
        error: None,
        refresh_us: 16_667,
        last_shown: None,
    };
    event_loop.run_app(&mut app).map_err(|e| e.to_string())?;
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

struct App {
    pipeline: Arc<Pipeline>,
    title: String,
    waiting: String,
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    last_title_update: Instant,
    last_click: Option<Instant>,
    error: Option<String>,
    /// Durata di un aggiornamento dello schermo, in µs.
    refresh_us: i64,
    /// Ultima immagine mostrata: PTS e istante.
    last_shown: Option<(i64, Instant)>,
}

impl App {
    fn update_refresh(&mut self) {
        let mhz = self
            .window
            .as_ref()
            .and_then(|w| w.current_monitor())
            .and_then(|m| m.refresh_rate_millihertz())
            .filter(|&r| r >= 20_000);
        self.refresh_us = mhz.map_or(16_667, |r| 1_000_000_000 / i64::from(r));
    }

    fn toggle_fullscreen(&self) {
        if let Some(w) = &self.window {
            let full = w.fullscreen().is_some();
            w.set_fullscreen((!full).then_some(Fullscreen::Borderless(None)));
        }
    }

    fn update_title(&mut self) {
        if self.last_title_update.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_title_update = Instant::now();
        let Some(w) = &self.window else { return };
        let p = &self.pipeline;
        let position = p.playback_state().map(|s| {
            let mut t = format_time(s.position_us);
            if s.duration_us > 0 {
                t = format!("{t} / {}", format_time(s.duration_us));
            }
            t
        });
        let state = if p.ended.load(Ordering::Relaxed) {
            "trasmissione finita".to_owned()
        } else if p.is_paused() && p.started.load(Ordering::Relaxed) {
            format!("in pausa · {}", position.unwrap_or_default())
        } else if p.started.load(Ordering::Relaxed) {
            let dropped = p.video.lock().expect("coda video").dropped;
            let stats = format!(
                "decodifica {}, {} pacchetti persi, {dropped} immagini saltate",
                p.backend().map_or("…".into(), |b| b.to_string()),
                p.stats.gaps.load(Ordering::Relaxed)
            );
            match position {
                Some(t) => format!("{t} · {stats}"),
                None => stats,
            }
        } else {
            self.waiting.clone()
        };
        w.set_title(&format!("ICARO · {} · {state}", self.title));
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let (w, h) = match (self.pipeline.info.width, self.pipeline.info.height) {
            (0, _) | (_, 0) => (1280, 720),
            // Finestra iniziale al massimo 1280 px di larghezza, con le proporzioni del video.
            (w, h) if w > 1280 => (1280, 1280 * h / w),
            (w, h) => (w, h),
        };
        let attrs = Window::default_attributes()
            .with_title(format!("ICARO · {}", self.title))
            .with_inner_size(winit::dpi::LogicalSize::new(w, h));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.error = Some(format!("impossibile aprire la finestra: {e}"));
                event_loop.exit();
                return;
            }
        };
        match pollster::block_on(Gfx::new(event_loop, window.clone())) {
            Ok(gfx) => self.gfx = Some(gfx),
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
                return;
            }
        }
        window.request_redraw();
        self.window = Some(window);
        self.update_refresh();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => self.update_refresh(),
            WindowEvent::Resized(size) => {
                if let Some(g) = self.gfx.as_mut() {
                    g.resize(size.width, size.height);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let action = match event.logical_key.as_ref() {
                    Key::Named(NamedKey::Space) | Key::Character("k" | "K") => {
                        Some(Action::TogglePause)
                    }
                    Key::Named(NamedKey::ArrowLeft) | Key::Character("j" | "J") => {
                        Some(Action::SeekBy {
                            delta_us: -SEEK_SHORT_US,
                        })
                    }
                    Key::Named(NamedKey::ArrowRight) | Key::Character("l" | "L") => {
                        Some(Action::SeekBy {
                            delta_us: SEEK_SHORT_US,
                        })
                    }
                    Key::Named(NamedKey::ArrowUp) => Some(Action::SeekBy {
                        delta_us: SEEK_LONG_US,
                    }),
                    Key::Named(NamedKey::ArrowDown) => Some(Action::SeekBy {
                        delta_us: -SEEK_LONG_US,
                    }),
                    _ => None,
                };
                if let Some(a) = action {
                    // Niente ripetizioni a tasto premuto: ogni salto riparte dal keyframe.
                    if !event.repeat {
                        self.pipeline.request(a);
                        self.last_title_update = Instant::now() - Duration::from_secs(1);
                    }
                    return;
                }
                match event.logical_key.as_ref() {
                    Key::Character("f") | Key::Character("F") => self.toggle_fullscreen(),
                    Key::Character("q") | Key::Character("Q") => event_loop.exit(),
                    Key::Named(NamedKey::Escape) => {
                        if let Some(w) = &self.window {
                            w.set_fullscreen(None);
                        }
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let now = Instant::now();
                if self
                    .last_click
                    .is_some_and(|t| now - t < Duration::from_millis(400))
                {
                    self.toggle_fullscreen();
                    self.last_click = None;
                } else {
                    self.last_click = Some(now);
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(g) = self.gfx.as_mut() {
                    let now = Instant::now();
                    if let Some(clock) = self.pipeline.clock.now_us(now) {
                        // L'immagine comparirà al prossimo aggiornamento dello schermo: si sceglie
                        // quella più vicina a quel momento invece dell'ultima già passata, così
                        // il ritmo resta regolare anche quando il suo tempo cade a metà.
                        let frame = self
                            .pipeline
                            .video
                            .lock()
                            .expect("coda video")
                            .take_due(clock + self.refresh_us / 2);
                        if let Some(f) = frame {
                            let stats = &self.pipeline.stats;
                            stats.shown.fetch_add(1, Ordering::Relaxed);
                            if clock - f.pts_us > 50_000 {
                                stats.shown_late.fetch_add(1, Ordering::Relaxed);
                            }
                            // Mostrata dopo un intervallo diverso da quello del video di oltre
                            // un aggiornamento e mezzo: uno scatto visibile.
                            if let Some((pts, at)) = self.last_shown {
                                let expected = f.pts_us - pts;
                                let actual = now.duration_since(at).as_micros() as i64;
                                if expected > 0
                                    && expected < 200_000
                                    && (actual - expected).abs() > self.refresh_us * 3 / 2
                                {
                                    stats.shown_uneven.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            self.last_shown = Some((f.pts_us, now));
                            g.upload(&f);
                        }
                    }
                    g.draw();
                }
                self.update_title();
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            _ => {}
        }
    }
}

struct Gfx {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    texture_format: wgpu::TextureFormat,
    image: Option<(wgpu::Texture, wgpu::BindGroup, u32, u32)>,
}

impl Gfx {
    async fn new(event_loop: &ActiveEventLoop, window: Arc<Window>) -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(
            Box::new(event_loop.owned_display_handle()),
        ));
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| e.to_string())?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(|e| format!("nessuna GPU utilizzabile: {e}"))?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .map_err(|e| e.to_string())?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("la finestra non è compatibile con la GPU")?;
        config.present_mode = wgpu::PresentMode::AutoVsync;
        surface.configure(&device, &config);
        // L'RGBA del video è già codificato in sRGB: la texture lo deve sapere se la
        // superficie converte, altrimenti i colori verrebbero corretti due volte.
        let texture_format = if config.format.remove_srgb_suffix() != config.format {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kaast-video"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kaast-video"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(config.format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Ok(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            sampler,
            texture_format,
            image: None,
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn upload(&mut self, frame: &kaast_media::play::VideoFrame) {
        let (w, h) = (frame.width, frame.height);
        if !matches!(&self.image, Some((_, _, iw, ih)) if *iw == w && *ih == h) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("kaast-frame"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.texture_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let view = texture.create_view(&Default::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kaast-frame"),
                layout: &self.pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.image = Some((texture, bind_group, w, h));
        }
        let (texture, ..) = self.image.as_ref().expect("texture appena creata");
        self.queue.write_texture(
            texture.as_image_copy(),
            &frame.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    fn draw(&mut self) {
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = output.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kaast-video"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if let Some((_, bind_group, iw, ih)) = &self.image {
                let (x, y, w, h) = letterbox(self.config.width, self.config.height, *iw, *ih);
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(output);
    }
}

/// Area in cui disegnare l'immagine mantenendo le proporzioni: (x, y, larghezza, altezza).
fn letterbox(win_w: u32, win_h: u32, img_w: u32, img_h: u32) -> (f32, f32, f32, f32) {
    let (ww, wh, iw, ih) = (win_w as f32, win_h as f32, img_w as f32, img_h as f32);
    let scale = (ww / iw).min(wh / ih);
    let (w, h) = (iw * scale, ih * scale);
    ((ww - w) / 2.0, (wh - h) / 2.0, w, h)
}

#[cfg(test)]
mod tests {
    use super::{format_time, letterbox};

    #[test]
    fn times() {
        assert_eq!(format_time(0), "0:00");
        assert_eq!(format_time(75_400_000), "1:15");
        assert_eq!(format_time(3_725_000_000), "1:02:05");
    }

    #[test]
    fn letterbox_keeps_aspect_ratio() {
        // 16:9 in una finestra 4:3: bande sopra e sotto.
        assert_eq!(
            letterbox(1200, 900, 1920, 1080),
            (0.0, 112.5, 1200.0, 675.0)
        );
        // 2.39:1 in 16:9.
        let (x, _, w, h) = letterbox(1920, 1080, 1920, 804);
        assert_eq!((x, w), (0.0, 1920.0));
        assert!((h - 804.0).abs() < 0.01);
        // Video 4:3 in 16:9: bande ai lati.
        assert_eq!(
            letterbox(1920, 1080, 1440, 1080),
            (240.0, 0.0, 1440.0, 1080.0)
        );
    }
}
