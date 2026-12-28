//! Data shared by the UI, the connection thread and the settings file.

use phoka_frame::{Orient, Tone};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Sent to the phone whole on every change. Field names match Streamer.kt.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraSettings {
    pub camera: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub low_light_fps: bool,
    pub zoom: f32,
    pub torch: i32,
    pub auto_exposure: bool,
    pub exposure_lock: bool,
    pub ev: i32,
    pub iso: i32,
    pub exposure_ns: i64,
    pub auto_focus: bool,
    pub focus: f32,
    /// Focus and exposure target, 0..1 in the unrotated frame.
    pub meter_point: Option<[f64; 2]>,
    pub white_balance: i32,
    pub white_balance_lock: bool,
    pub stabilization: i32,
    pub noise_reduction: i32,
    pub sharpening: i32,
    pub antibanding: i32,
    pub effect: i32,
}

impl Default for CameraSettings {
    fn default() -> Self {
        Self {
            camera: String::new(),
            width: 1920,
            height: 1080,
            // Highest the phone can do: camera delay is a fixed number of frames, so it halves from 30 to 60.
            fps: 60,
            bitrate: 12_000_000,
            low_light_fps: false,
            zoom: 1.0,
            torch: 0,
            auto_exposure: true,
            exposure_lock: false,
            ev: 0,
            iso: 200,
            exposure_ns: 16_666_667,
            auto_focus: true,
            focus: 0.0,
            meter_point: None,
            white_balance: 1,
            white_balance_lock: false,
            stabilization: 0,
            noise_reduction: 1,
            sharpening: 1,
            antibanding: 3,
            effect: 0,
        }
    }
}

impl CameraSettings {
    /// Fall back to something the phone supports, e.g. after switching lens or phone.
    pub fn fix(&mut self, phone: &Phone) {
        let Some(cam) = phone.cameras.iter().find(|c| c.id == self.camera).or_else(|| {
            phone.cameras.iter().find(|c| !c.front).or(phone.cameras.first())
        }) else { return };
        if self.camera != cam.id {
            self.camera = cam.id.clone();
            self.meter_point = None;
        }
        let area = |w: u32, h: u32| i64::from(w) * i64::from(h);
        let wanted = area(self.width, self.height);
        if let Some(size) = cam.sizes.iter().min_by_key(|s| ((s.w, s.h) != (self.width, self.height), (area(s.w, s.h) - wanted).abs())) {
            (self.width, self.height) = (size.w, size.h);
            if let Some(fps) = size.fps.iter().min_by_key(|f| f.abs_diff(self.fps)) {
                self.fps = *fps;
            }
        }
        self.zoom = self.zoom.clamp(cam.zoom[0], cam.zoom[1].max(cam.zoom[0]));
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Transport {
    Auto,
    Usb,
    Wifi,
}

/// What turns the phone's video into pictures.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Decoding {
    /// The graphics card, unless it fails or adds delay.
    Auto,
    Gpu,
    Cpu,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub camera: CameraSettings,
    pub transport: Transport,
    pub decoding: Decoding,
    pub wifi_host: String,
    /// Where the phone was last time, for networks that drop broadcasts.
    pub last_address: String,
    pub wifi_code: String,
    pub auto_rotate: bool,
    /// Phone rotation in degrees, used while auto_rotate is off.
    // shortcut: front and back lenses need different angles in portrait, lock on the phone if switching lens while locked matters.
    pub locked_rotation: u32,
    /// Extra clockwise quarter turns.
    pub turns: u8,
    pub flip_h: bool,
    pub flip_v: bool,
    /// Crop to fill the frame instead of adding bars.
    pub fill: bool,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub warmth: f32,
    pub tint: f32,
    pub preview: bool,
    /// Closing the window leaves the webcam running. Windows only.
    pub close_to_tray: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            camera: CameraSettings::default(),
            transport: Transport::Auto,
            decoding: Decoding::Auto,
            wifi_host: String::new(),
            last_address: String::new(),
            wifi_code: String::new(),
            auto_rotate: true,
            locked_rotation: 0,
            turns: 0,
            flip_h: false,
            flip_v: false,
            fill: false,
            brightness: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            warmth: 0.0,
            tint: 0.0,
            preview: true,
            close_to_tray: true,
        }
    }
}

impl Settings {
    pub fn orient(&self, phone_rotation: u32) -> Orient {
        let rotation = if self.auto_rotate { phone_rotation } else { self.locked_rotation };
        Orient { turns: ((rotation / 90 % 4) as u8 + self.turns) % 4, flip_h: self.flip_h, flip_v: self.flip_v }
    }

    pub fn tone(&self) -> Tone {
        Tone { brightness: self.brightness, contrast: self.contrast, saturation: self.saturation, warmth: self.warmth, tint: self.tint }
    }

    pub fn path() -> Option<PathBuf> {
        let base = if cfg!(windows) {
            PathBuf::from(std::env::var_os("APPDATA")?)
        } else {
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?
        };
        Some(base.join("phoka/settings.json"))
    }

    pub fn load() -> Self {
        Self::path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path().ok_or(std::io::ErrorKind::NotFound)?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        // Write then rename, so a crash cannot leave half a file.
        let tmp = path.with_extension("tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600); // holds the pairing code
        let mut file = options.open(&tmp)?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?; // or a power cut could keep the rename but lose the content
        drop(file);
        std::fs::rename(tmp, path)
    }
}

#[derive(Clone, Deserialize)]
pub struct Phone {
    pub name: String,
    /// Wi-Fi pairing code, only sent over USB.
    pub code: Option<String>,
    pub cameras: Vec<Camera>,
}

#[derive(Clone, Deserialize)]
pub struct Camera {
    pub id: String,
    pub front: bool,
    /// 35 mm equivalent.
    pub focal_mm: u32,
    pub sizes: Vec<Size>,
    pub zoom: [f32; 2],
    pub ev: [i32; 2],
    pub ev_step: f32,
    pub iso: Option<[i32; 2]>,
    pub exposure_ns: Option<[i64; 2]>,
    pub min_focus: f32,
    pub torch_levels: i32,
    pub white_balance: Vec<i32>,
    pub stabilization: Vec<i32>,
    pub noise_reduction: Vec<i32>,
    pub sharpening: Vec<i32>,
    pub antibanding: Vec<i32>,
    pub effect: Vec<i32>,
}

#[derive(Clone, Deserialize)]
pub struct Size {
    pub w: u32,
    pub h: u32,
    pub fps: Vec<u32>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct PhoneStatus {
    pub live: Live,
    pub rotation: u32,
    pub battery: i32,
    pub charging: bool,
    pub temperature: f32,
    /// Part of the delay spent in the phone's camera and encoder.
    pub phone_ms: f32,
    pub error: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Live {
    pub iso: i32,
    pub exposure_ns: i64,
    pub focus: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_choices_fall_back() {
        let phone: Phone = serde_json::from_str(
            r#"{"name":"x","cameras":[{"id":"1","front":true,"focal_mm":20,"sizes":[],"zoom":[1,2],"ev":[0,0],"ev_step":0,"min_focus":0,
            "torch_levels":0,"white_balance":[],"stabilization":[],"noise_reduction":[],"sharpening":[],"antibanding":[],"effect":[]},
            {"id":"0","front":false,"focal_mm":24,"sizes":[{"w":3840,"h":2160,"fps":[30]},{"w":1280,"h":720,"fps":[24,60]}],"zoom":[1,8],"ev":[0,0],"ev_step":0,"min_focus":0,
            "torch_levels":0,"white_balance":[],"stabilization":[],"noise_reduction":[],"sharpening":[],"antibanding":[],"effect":[]}]}"#,
        ).unwrap();
        let mut s = CameraSettings { camera: "7".into(), zoom: 20.0, fps: 50, ..Default::default() };
        s.fix(&phone);
        assert_eq!((s.camera.as_str(), s.width, s.fps, s.zoom), ("0", 1280, 60, 8.0));
    }

    #[test]
    fn locked_rotation_ignores_the_phone() {
        let mut s = Settings::default();
        assert_eq!(s.orient(90).turns, 1);
        (s.auto_rotate, s.locked_rotation) = (false, 90);
        assert_eq!(s.orient(180).turns, 1);
        s.turns = 3;
        assert_eq!(s.orient(0).turns, 0);
    }
}
