use crate::engine::{Engine, Fix, State};
use crate::link::normalise_code;
use crate::model::{Camera, Decoding, Settings, Transport};
use crate::{adb, sink};
#[cfg(windows)]
use crate::windows_app::{self, Event, Tray};
#[cfg(windows)]
use std::cell::{Cell, RefCell};
#[cfg(windows)]
use std::rc::Rc;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use eframe::egui::{self, Color32, RichText};
use phoka_frame::placement;
use std::sync::{Arc, Mutex};

const ACCENT: Color32 = Color32::from_rgb(242, 184, 75);
const PREVIEW_WIDTH: usize = 1280;
const WARN: Color32 = Color32::from_rgb(240, 120, 100);

// Camera2 constants, in menu order.
const WHITE_BALANCE: &[(i32, &str)] =
    &[(1, "Auto"), (5, "Daylight"), (6, "Cloudy"), (8, "Shade"), (7, "Twilight"), (2, "Incandescent"), (3, "Fluorescent"), (4, "Warm fluorescent")];
const STABILIZATION: &[(i32, &str)] = &[(0, "Off"), (1, "On"), (2, "Strong")];
const QUALITY: &[(i32, &str)] = &[(0, "Off"), (3, "Minimal"), (1, "Fast"), (2, "High quality")];
const EDGE: &[(i32, &str)] = &[(0, "Off"), (1, "Fast"), (2, "High quality")];
const ANTIBANDING: &[(i32, &str)] = &[(3, "Auto"), (1, "50 Hz"), (2, "60 Hz"), (0, "Off")];
const EFFECT: &[(i32, &str)] =
    &[(0, "None"), (1, "Mono"), (2, "Negative"), (3, "Solarize"), (4, "Sepia"), (5, "Posterize"), (6, "Whiteboard"), (7, "Blackboard"), (8, "Aqua")];

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Camera,
    Picture,
    Connection,
}

pub struct Ui {
    tab: Tab,
    /// Pairing code being typed.
    code: String,
    engine: Arc<Engine>,
    texture: Option<egui::TextureHandle>,
    /// Size of the upright phone frame inside the texture.
    source: (usize, usize),
    saved: Settings,
    save_error: Option<String>,
    #[cfg(windows)]
    tray: Rc<RefCell<Option<Tray>>>,
    #[cfg(windows)]
    starts_with_windows: bool,
    /// Quit was chosen, so closing really closes.
    #[cfg(windows)]
    pub quit: Rc<Cell<bool>>,
    #[cfg(windows)]
    adb_installed: Arc<AtomicBool>,
    #[cfg(windows)]
    pub size: Rc<Cell<Option<egui::Vec2>>>,
    /// Result of a setup button; None inside while running.
    task: Arc<Mutex<Option<Option<Result<(), String>>>>>,
}

impl Ui {
    pub fn new(cc: &eframe::CreationContext, engine: Arc<Engine>, #[cfg(windows)] tray: Rc<RefCell<Option<Tray>>>) -> Self {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        cc.egui_ctx.global_style_mut(|s| {
            s.spacing.item_spacing = egui::vec2(8.0, 8.0);
            s.spacing.slider_width = 150.0;
            s.visuals.selection.bg_fill = ACCENT.gamma_multiply(0.45);
            s.visuals.slider_trailing_fill = true;
        });
        let settings = engine.state().settings.clone();
        engine.set_window(Some(cc.egui_ctx.clone()));
        Self {
            engine,
            #[cfg(windows)]
            tray,
            #[cfg(windows)]
            starts_with_windows: windows_app::starts_with_windows(),
            #[cfg(windows)]
            quit: Default::default(),
            #[cfg(windows)]
            adb_installed: Default::default(),
            #[cfg(windows)]
            size: Default::default(),
            tab: Tab::Camera,
            code: String::new(),
            texture: None,
            source: (0, 0),
            saved: settings,
            save_error: None,
            task: Default::default(),
        }
    }

    fn save(&mut self, now: &Settings) {
        self.save_error = now.save().err().map(|e| format!("Settings not saved: {e}"));
        self.saved = now.clone();
    }

    /// Slow setup steps run off the UI thread.
    fn run_task(&self, ctx: &egui::Context, job: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let (task, ctx, engine) = (self.task.clone(), ctx.clone(), self.engine.clone());
        *task.lock().unwrap() = Some(None);
        std::thread::spawn(move || {
            let result = job();
            *task.lock().unwrap() = Some(Some(result));
            engine.notify();
            ctx.request_repaint();
        });
    }

    fn header(&self, ui: &mut egui::Ui, s: &mut State) {
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 5.0, if s.via.is_some() { Color32::from_rgb(110, 200, 130) } else { Color32::GRAY });
            ui.label(RichText::new(&s.status).strong());
            if let Some(via) = s.via {
                let p = &s.phone_status;
                ui.label(format!("over {via}"));
                if let Some((mean, worst)) = s.delay {
                    ui.separator();
                    ui.label(format!("{mean:.0} ms delay")).on_hover_text(format!(
                        "From the camera to this PC. {:.0} ms of it is inside the phone.\nWorst in the last second: {worst:.0} ms",
                        p.phone_ms
                    ));
                }
                ui.separator();
                ui.label(format!("{:.0} fps", s.fps)).on_hover_text(format!("{:.1} Mbit/s", s.mbps));
                ui.separator();
                let battery = format!("{}%{}", p.battery, if p.charging { " charging" } else { "" });
                let low = !p.charging && p.battery <= 20;
                ui.label(if low { RichText::new(battery).color(WARN) } else { battery.into() }).on_hover_text(format!("Phone battery, {:.0} °C", p.temperature));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(if s.enabled { "Turn off" } else { "Turn on" }).clicked() {
                    s.toggle();
                }
            });
        });
        let running = matches!(*self.task.lock().unwrap(), Some(None));
        // The pairing code is asked for in the middle of the window.
        if let Some(fix) = s.fix.clone().filter(|f| *f != Fix::Pair) {
            ui.horizontal(|ui| match fix {
                Fix::Pair => {}
                #[cfg(windows)]
                Fix::InstallAdb => {
                    if ui.add_enabled(!running, egui::Button::new("Install adb from Google (winget)")).clicked() {
                        let done = self.adb_installed.clone();
                        self.run_task(ui.ctx(), move || adb::install_adb().map(|()| done.store(true, Relaxed)));
                    }
                }
                #[cfg(not(windows))]
                Fix::InstallAdb => {
                    ui.label("Run: sudo pacman -S android-tools");
                }
                Fix::InstallApp(serial) => {
                    if ui.add_enabled(!running, egui::Button::new("Install Phoka on the phone")).clicked() {
                        self.run_task(ui.ctx(), move || adb::install_app(&serial));
                    }
                }
            });
        }
        #[cfg(windows)]
        if self.adb_installed.load(Relaxed) {
            ui.horizontal(|ui| {
                ui.label("adb is installed. Restart Phoka to finish.");
                if ui.button(RichText::new("Restart Phoka").strong()).clicked() {
                    match windows_app::start_again() {
                        Ok(()) => {
                            self.quit.set(true);
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(e) => *self.task.lock().unwrap() = Some(Some(Err(e))),
                    }
                }
            });
        }
        if running {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Installing");
            });
        } else if let Some(Some(Err(e))) = &*self.task.lock().unwrap() {
            ui.colored_label(WARN, e);
        }
        if let Some(e) = &s.phone_status.error
            && s.via.is_some()
        {
            ui.colored_label(WARN, format!("Phone camera: {e}"));
        }
        if let Some(e) = &self.save_error {
            ui.colored_label(WARN, e);
        }
        if let Some(update) = &s.update {
            ui.horizontal(|ui| {
                ui.colored_label(ACCENT, format!("Phoka {} is available.", update.version));
                #[cfg(windows)]
                if ui.add_enabled(!running, egui::Button::new("Update")).on_hover_text("Asks for admin, then restarts Phoka. The camera stops for a moment.").clicked() {
                    let update = update.clone();
                    self.run_task(ui.ctx(), move || crate::update::install(&update));
                }
                #[cfg(not(windows))]
                ui.hyperlink_to("Open the download page", crate::update::PAGE);
            });
        }
        match &s.sink {
            Ok(name) => drop(ui.weak(format!("Virtual camera: {name}"))),
            Err(e) => {
                ui.colored_label(WARN, e);
                #[cfg(windows)]
                if e.contains("not installed") && ui.add_enabled(!running, egui::Button::new("Install virtual camera (asks for admin once)")).clicked() {
                    self.run_task(ui.ctx(), sink::request_register);
                }
                #[cfg(not(windows))]
                if e.contains("No virtual camera") {
                    ui.collapsing("Set up v4l2loopback", |ui| {
                        ui.label("Run these once in a terminal:");
                        ui.code(sink::SETUP);
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(sink::SETUP.into());
                        }
                    });
                }
            }
        }
    }

    /// Converted here, not while decoding, so a hidden window costs nothing. Takes milliseconds, and the
    /// decoder needs the state too, so call it without holding that.
    fn load_preview(&mut self, ctx: &egui::Context) {
        let new = self.engine.state().preview.take();
        let Some(p) = new else { return };
        let (w, h, rgb) = p.frame.to_rgb(PREVIEW_WIDTH);
        let image = egui::ColorImage::from_rgb([w, h], &rgb);
        self.source = p.source;
        match &mut self.texture {
            Some(t) => t.set(image, egui::TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("preview", image, egui::TextureOptions::LINEAR)),
        }
    }

    /// True if a pairing code was entered.
    fn preview(&mut self, ui: &mut egui::Ui, s: &mut State) -> bool {
        if s.via.is_none() || !s.settings.preview {
            self.texture = None;
        }
        let Some(texture) = &self.texture else {
            let title = match (s.via, s.settings.preview) {
                (Some(_), false) => "Preview is off",
                (Some(_), true) => "Starting the camera",
                _ if !s.enabled => "Phoka is off",
                _ => s.status.as_str(),
            }
            .to_owned();
            let hint = match s.via {
                Some(_) if !s.settings.preview => "The virtual camera still runs.",
                Some(_) => "",
                None if !s.enabled => "Press Turn on to use the camera.",
                None if s.status.starts_with("Connect") => "",
                None if s.fix == Some(Fix::Pair) => "Type the code shown in Phoka on the phone. Only needed once.",
                None => "Open Phoka on the phone and keep it open. The phone must be\non the same network as this PC, or plugged in by USB.",
            };
            let busy = s.enabled && s.fix.is_none() && (s.via.is_none() || s.settings.preview);
            return ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() / 2.0 - 70.0).max(0.0));
                if busy {
                    ui.add(egui::Spinner::new().size(28.0).color(ACCENT));
                    ui.add_space(8.0);
                }
                ui.label(RichText::new(title).size(20.0).strong());
                ui.label(hint);
                let mut entered = false;
                if s.enabled && s.via.is_none() && s.fix == Some(Fix::Pair) {
                    ui.add_space(8.0);
                    let field = egui::TextEdit::singleline(&mut self.code).hint_text("XXXX-XXXX-XXXX").font(egui::FontId::monospace(20.0)).desired_width(200.0);
                    let field = ui.add(field.align(egui::Align2::CENTER_CENTER));
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.memory(|m| m.focused().is_none()) {
                        field.request_focus();
                    }
                    let complete = normalise_code(&self.code).len() == 12;
                    if ui.add_enabled(complete, egui::Button::new("Connect")).clicked() || (enter && complete) {
                        s.settings.wifi_code = self.code.trim().to_uppercase();
                        s.status = "Connecting over Wi-Fi".into();
                        s.fix = None;
                        entered = true;
                    }
                }
                entered
            })
            .inner;
        };
        let size = texture.resolution_vec2();
        let scale = (ui.available_width() / size.x).min(ui.available_height() / size.y);
        let image = egui::Image::new((texture.id(), size * scale)).sense(egui::Sense::click());
        let response = ui.centered_and_justified(|ui| ui.add(image)).inner;
        // The response can cover more than the image, so work out where the picture really is.
        let rect = egui::Rect::from_center_size(response.rect.center(), size * scale);
        if let Some(pos) = response.interact_pointer_pos().filter(|_| response.clicked()) {
            let (sw, sh) = self.source;
            let (cw, ch) = if sh > sw { (sh, sw) } else { (sw, sh) };
            let (k, ox, oy) = placement(sw, sh, cw, ch, s.settings.fill);
            let at = (pos - rect.min) / rect.size();
            let (x, y) = ((at.x as f64 * cw as f64 - ox) / k / sw as f64, (at.y as f64 * ch as f64 - oy) / k / sh as f64);
            if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
                let (x, y) = s.settings.orient(s.phone_status.rotation).source_point(x, y);
                s.settings.camera.meter_point = Some([x, y]);
            }
        }
        response.on_hover_cursor(egui::CursorIcon::Crosshair);
        false
    }
}

fn row<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(104.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(104.0);
            ui.label(label);
        });
        add(ui)
    })
    .inner
}

/// Menu of the modes this camera supports. Hidden when there is no choice.
fn modes(ui: &mut egui::Ui, label: &str, names: &[(i32, &str)], available: &[i32], value: &mut i32) {
    let options: Vec<_> = names.iter().filter(|(v, _)| available.contains(v)).collect();
    if options.len() < 2 {
        return;
    }
    let current = names.iter().find(|(v, _)| v == value).map_or("Default", |(_, n)| n);
    row(ui, label, |ui| {
        egui::ComboBox::from_id_salt(label).selected_text(current).width(150.0).show_ui(ui, |ui| {
            for (v, name) in options {
                ui.selectable_value(value, *v, *name);
            }
        });
    });
}

fn tone(ui: &mut egui::Ui, label: &str, value: &mut f32) {
    row(ui, label, |ui| {
        let percent = |v: f64, _: std::ops::RangeInclusive<usize>| if v == 0.0 { "0".into() } else { format!("{:+.0}", v * 100.0) };
        let parse = |t: &str| t.trim().parse::<f64>().ok().map(|v| v / 100.0);
        ui.add(egui::Slider::new(value, -1.0..=1.0).trailing_fill(false).custom_formatter(percent).custom_parser(parse));
        if *value != 0.0 && ui.small_button("Reset").clicked() {
            *value = 0.0;
        }
    });
}

fn section(ui: &mut egui::Ui, title: &str, open: bool, add: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new(RichText::new(title).strong()).default_open(open).show(ui, add);
}

/// Typed centimetres to the 1/metres the camera wants.
fn parse_distance(text: &str) -> Option<f64> {
    match text.trim().trim_end_matches("cm").trim_end() {
        "far" => Some(0.0),
        cm => cm.parse().ok().filter(|v| *v > 0.0).map(|v: f64| 100.0 / v),
    }
}

fn camera_controls(ui: &mut egui::Ui, s: &mut State) {
    let Some(phone) = &s.phone else { return };
    let c = &mut s.settings.camera;
    let live = &s.phone_status.live;
    let before = c.camera.clone();
    section(ui, "Camera", true, |ui| {
        let name = |cam: &Camera| {
            let side = if cam.front { "Front" } else { "Back" };
            if cam.focal_mm > 0 { format!("{side} {} mm", cam.focal_mm) } else { format!("{side} {}", cam.id) }
        };
        let current = phone.cameras.iter().find(|x| x.id == c.camera).map(name).unwrap_or_default();
        row(ui, "Lens", |ui| {
            egui::ComboBox::from_id_salt("lens").selected_text(current).width(150.0).show_ui(ui, |ui| {
                for cam in &phone.cameras {
                    ui.selectable_value(&mut c.camera, cam.id.clone(), name(cam));
                }
            });
        });
        let Some(cam) = phone.cameras.iter().find(|x| x.id == c.camera) else { return };
        row(ui, "Resolution", |ui| {
            egui::ComboBox::from_id_salt("size").selected_text(format!("{} x {}", c.width, c.height)).width(150.0).show_ui(ui, |ui| {
                for size in &cam.sizes {
                    if ui.selectable_label((c.width, c.height) == (size.w, size.h), format!("{} x {}", size.w, size.h)).clicked() {
                        (c.width, c.height) = (size.w, size.h);
                    }
                }
            });
        });
        row(ui, "Frame rate", |ui| {
            for fps in cam.sizes.iter().find(|x| (x.w, x.h) == (c.width, c.height)).map_or(&[][..], |x| &x.fps) {
                ui.selectable_value(&mut c.fps, *fps, fps.to_string());
            }
        });
        let fastest = cam.sizes.iter().filter(|x| x.w >= 1280).flat_map(|x| &x.fps).max().copied().unwrap_or(0);
        if fastest >= 2 * c.fps {
            let here = cam.sizes.iter().any(|x| (x.w, x.h) == (c.width, c.height) && x.fps.contains(&fastest));
            let how = if here { "" } else { " at a lower resolution" };
            ui.label(RichText::new(format!("{fastest} fps{how} has much less delay.")).color(ACCENT));
        }
        row(ui, "Max quality", |ui| {
            let mut mbit = c.bitrate as f32 / 1e6;
            if ui.add(egui::Slider::new(&mut mbit, 1.0..=60.0).logarithmic(true).fixed_decimals(0).suffix(" Mbit/s")).changed() {
                c.bitrate = (mbit * 1e6) as u32;
            }
        });
        if cam.zoom[1] > cam.zoom[0] {
            row(ui, "Zoom", |ui| ui.add(egui::Slider::new(&mut c.zoom, cam.zoom[0]..=cam.zoom[1]).logarithmic(true).fixed_decimals(1).suffix("x")));
        }
        if cam.torch_levels > 0 {
            row(ui, "Light", |ui| {
                if cam.torch_levels == 1 {
                    let mut on = c.torch > 0;
                    ui.checkbox(&mut on, "");
                    c.torch = on as i32;
                } else {
                    ui.add(egui::Slider::new(&mut c.torch, 0..=cam.torch_levels).custom_formatter(|v, _| if v == 0.0 { "off".into() } else { format!("{v}") }));
                }
            });
        }
        modes(ui, "Stabilization", STABILIZATION, &cam.stabilization, &mut c.stabilization);
    });
    if c.camera != before {
        c.meter_point = None;
        c.fix(phone);
    }
    let Some(cam) = phone.cameras.iter().find(|x| x.id == c.camera) else { return };

    section(ui, "Exposure", true, |ui| {
        if let (Some(iso), Some(exposure)) = (cam.iso, cam.exposure_ns) {
            let was_auto = c.auto_exposure;
            ui.checkbox(&mut c.auto_exposure, "Automatic");
            let longest = exposure[1].min(1_000_000_000 / c.fps.max(1) as i64);
            if was_auto && !c.auto_exposure && live.iso > 0 {
                // Start from what the camera had chosen, so the picture does not jump.
                (c.iso, c.exposure_ns) = (live.iso, live.exposure_ns.clamp(exposure[0], longest));
            }
            if !c.auto_exposure {
                row(ui, "ISO", |ui| ui.add(egui::Slider::new(&mut c.iso, iso[0]..=iso[1]).logarithmic(true)));
                row(ui, "Shutter", |ui| {
                    let text = |v: f64, _: std::ops::RangeInclusive<usize>| format!("1/{:.0}", 1e9 / v);
                    let parse = |t: &str| t.trim_start_matches("1/").parse::<f64>().ok().map(|v| 1e9 / v);
                    // Below 1/10000 is only useful for staring at the sun.
                    ui.add(egui::Slider::new(&mut c.exposure_ns, exposure[0].max(100_000)..=longest).logarithmic(true).custom_formatter(text).custom_parser(parse));
                });
            }
        }
        if c.auto_exposure {
            if cam.ev[1] > cam.ev[0] {
                let step = cam.ev_step as f64;
                row(ui, "Compensation", |ui| {
                    ui.add(egui::Slider::new(&mut c.ev, cam.ev[0]..=cam.ev[1]).trailing_fill(false).custom_formatter(move |v, _| format!("{:+.1} EV", v * step)).custom_parser(move |t| {
                        t.trim_end_matches(" EV").parse::<f64>().ok().map(|v| v / step)
                    }));
                });
            }
            ui.checkbox(&mut c.exposure_lock, "Lock exposure");
            ui.checkbox(&mut c.low_light_fps, "Allow lower frame rate in the dark");
            if live.exposure_ns > 0 {
                ui.weak(format!("Now: ISO {}, 1/{:.0} s", live.iso, 1e9 / live.exposure_ns as f64));
            }
        }
        modes(ui, "Flicker", ANTIBANDING, &cam.antibanding, &mut c.antibanding);
    });

    section(ui, "Focus", true, |ui| {
        if cam.min_focus > 0.0 {
            let was_auto = c.auto_focus;
            ui.checkbox(&mut c.auto_focus, "Automatic");
            if was_auto && !c.auto_focus {
                c.focus = live.focus.clamp(0.0, cam.min_focus);
            }
            if !c.auto_focus {
                let text = |v: f64, _: std::ops::RangeInclusive<usize>| if v < 0.05 { "far".into() } else { format!("{:.0} cm", 100.0 / v) };
                row(ui, "Distance", |ui| ui.add(egui::Slider::new(&mut c.focus, 0.0..=cam.min_focus).custom_formatter(text).custom_parser(parse_distance)));
            }
        }
        if c.meter_point.is_none() {
            ui.label("Click the picture to focus and expose there.");
        } else if ui.button("Clear focus point").clicked() {
            c.meter_point = None;
        }
    });
}

fn colour_controls(ui: &mut egui::Ui, s: &mut State) {
    let c = &mut s.settings.camera;
    let Some(cam) = s.phone.as_ref().and_then(|p| p.cameras.iter().find(|x| x.id == c.camera)) else { return };
    section(ui, "Colour", true, |ui| {
        modes(ui, "White balance", WHITE_BALANCE, &cam.white_balance, &mut c.white_balance);
        ui.checkbox(&mut c.white_balance_lock, "Lock white balance");
        tone(ui, "Warmth", &mut s.settings.warmth);
        tone(ui, "Tint", &mut s.settings.tint);
        tone(ui, "Brightness", &mut s.settings.brightness);
        tone(ui, "Contrast", &mut s.settings.contrast);
        tone(ui, "Saturation", &mut s.settings.saturation);
    });

    section(ui, "Processing", false, |ui| {
        modes(ui, "Noise reduction", QUALITY, &cam.noise_reduction, &mut c.noise_reduction);
        modes(ui, "Sharpening", EDGE, &cam.sharpening, &mut c.sharpening);
        modes(ui, "Effect", EFFECT, &cam.effect, &mut c.effect);
    });
}

/// True if the connection must be made again.
fn connection_controls(ui: &mut egui::Ui, s: &mut State) -> bool {
    let mut again = false;
    section(ui, "Connection", true, |ui| {
        row(ui, "Use", |ui| {
            for (value, label) in [(Transport::Auto, "Auto"), (Transport::Usb, "USB"), (Transport::Wifi, "Wi-Fi")] {
                again |= ui.selectable_value(&mut s.settings.transport, value, label).changed();
            }
        });
        row(ui, "Pairing code", |ui| {
            again |= ui.add(egui::TextEdit::singleline(&mut s.settings.wifi_code).desired_width(150.0).password(s.via.is_some())).lost_focus() && s.via.is_none();
        });
        row(ui, "Phone address", |ui| {
            again |= ui.add(egui::TextEdit::singleline(&mut s.settings.wifi_host).desired_width(150.0).hint_text("found automatically")).lost_focus() && s.via.is_none();
        });
    });
    section(ui, "Video decoding", true, |ui| {
        row(ui, "Decode on", |ui| {
            for (value, label, help) in [
                (Decoding::Auto, "Auto", "The graphics card, unless it fails or adds delay"),
                (Decoding::Gpu, "Graphics card", "Uses the least CPU"),
                (Decoding::Cpu, "CPU", "Works everywhere"),
            ] {
                ui.selectable_value(&mut s.settings.decoding, value, label).on_hover_text(help);
            }
        });
        if let Some((name, problem)) = &s.decoder {
            row(ui, "In use now", |ui| ui.label(*name));
            if let Some(problem) = problem {
                ui.label(RichText::new(problem).color(WARN));
            }
        }
    });
    again
}

fn picture_controls(ui: &mut egui::Ui, s: &mut State) {
    let phone_rotation = s.phone_status.rotation;
    let s = &mut s.settings;
    section(ui, "Position", true, |ui| {
        ui.checkbox(&mut s.flip_h, "Mirror");
        ui.checkbox(&mut s.flip_v, "Flip upside down");
        let mut locked = !s.auto_rotate;
        if ui.checkbox(&mut locked, "Lock rotation").on_hover_text("Keep the picture as it is now when the phone turns.").changed() {
            s.auto_rotate = !locked;
            s.locked_rotation = phone_rotation;
        }
        row(ui, "Rotate", |ui| {
            for turns in 0..4 {
                ui.selectable_value(&mut s.turns, turns, format!("{}°", turns as u32 * 90));
            }
        });
        ui.checkbox(&mut s.fill, "Crop to fill instead of black bars");
        ui.checkbox(&mut s.preview, "Show preview");
    });
}

#[cfg(windows)]
impl Ui {
    fn windows_controls(&mut self, ui: &mut egui::Ui, s: &mut Settings) {
        section(ui, "Windows", true, |ui| {
            let mut on = self.starts_with_windows;
            if ui.checkbox(&mut on, "Start with Windows, in the tray").changed() {
                match windows_app::set_start_with_windows(on) {
                    Ok(()) => (self.starts_with_windows, self.save_error) = (on, None),
                    Err(e) => self.save_error = Some(e),
                }
            }
            if self.tray.borrow().is_some() {
                ui.checkbox(&mut s.close_to_tray, "Keep running in the tray when closed");
                ui.label("In the tray, the phone's camera only runs while an app uses it.");
            }
        });
    }
}

impl eframe::App for Ui {
    #[cfg(windows)]
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let event = self.tray.borrow_mut().as_mut().and_then(Tray::update);
        match event {
            Some(Event::Quit) => {
                self.quit.set(true);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(_) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            None => {}
        }
        // The next window gets the same size. Not the same place, that monitor may be gone by then.
        ctx.input(|i| {
            let v = i.viewport();
            if let (Some(inner), Some(false), Some(false)) = (v.inner_rect, v.minimized, v.maximized) {
                self.size.set(Some(inner.size()));
            }
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.load_preview(ui.ctx());
        let engine = self.engine.clone();
        let mut s = engine.state();
        let before = (s.settings.clone(), s.enabled);
        let mut again = false;
        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(4.0);
            self.header(ui, &mut s);
            ui.add_space(4.0);
        });
        let margin = egui::Frame::side_top_panel(ui.style()).inner_margin(12.0);
        // Beside the picture when there is room, otherwise below it.
        let size = ui.available_size();
        let panel = if size.x > size.y * 1.15 {
            egui::Panel::right("controls").exact_size(424.0)
        } else {
            egui::Panel::bottom("controls below").exact_size((size.y - size.x * 9.0 / 16.0 - 16.0).max(size.y * 0.4))
        };
        panel.frame(margin).resizable(false).show(ui, |ui| {
            // Nothing to set on a camera that is not there.
            let tab = if s.phone.is_none() && self.tab == Tab::Camera { Tab::Connection } else { self.tab };
            ui.horizontal(|ui| {
                for (value, label) in [(Tab::Camera, "Camera"), (Tab::Picture, "Picture"), (Tab::Connection, "Connection")] {
                    let button = egui::Button::selectable(tab == value, label).min_size(egui::vec2(96.0, 28.0));
                    if ui.add_enabled(value != Tab::Camera || s.phone.is_some(), button).clicked() {
                        self.tab = value;
                    }
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().id_salt(tab as u8).auto_shrink(false).show(ui, |ui| match tab {
                Tab::Camera => camera_controls(ui, &mut s),
                Tab::Picture => {
                    picture_controls(ui, &mut s);
                    colour_controls(ui, &mut s);
                }
                Tab::Connection => {
                    again = connection_controls(ui, &mut s);
                    #[cfg(windows)]
                    self.windows_controls(ui, &mut s.settings);
                }
            });
        });
        again |= egui::CentralPanel::default().show(ui, |ui| self.preview(ui, &mut s)).inner;

        again |= before.1 != s.enabled;
        let changed = before.0 != s.settings;
        let now = s.settings.clone();
        drop(s);
        if again {
            engine.reconnect();
        } else if changed {
            engine.notify();
        }
        // Not mid-drag, so a slider does not write the file sixty times a second.
        if now != self.saved && !ui.input(|i| i.pointer.any_down()) {
            self.save(&now);
        }
    }

    fn on_exit(&mut self) {
        let now = self.engine.state().settings.clone();
        self.save(&now);
        self.engine.set_window(None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn typed_distances() {
        let typed = ["50", " 50 cm", "far", "0", "x"].map(super::parse_distance);
        assert_eq!(typed, [Some(2.0), Some(2.0), Some(0.0), None, None]);
    }
}
