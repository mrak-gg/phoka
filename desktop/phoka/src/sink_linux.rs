//! Virtual camera output through v4l2loopback.

use crate::engine::Engine;
use phoka_frame::{I420, fit};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;

// A full upgrade, because the headers must match the installed kernel.
pub const SETUP: &str = "sudo pacman -Syu --needed linux-headers v4l2loopback-dkms
echo 'options v4l2loopback card_label=Phoka exclusive_caps=1' | sudo tee /etc/modprobe.d/phoka.conf
echo v4l2loopback | sudo tee /etc/modules-load.d/phoka.conf
reboot";

const VIDIOC_G_FMT: libc::c_ulong = 0xC0D0_5604;
const VIDIOC_S_FMT: libc::c_ulong = 0xC0D0_5605;
const YU12: u32 = u32::from_le_bytes(*b"YU12");

pub struct Sink {
    engine: Arc<Engine>,
    seq: u64,
    device: Option<Device>,
}

struct Device {
    file: File,
    size: (usize, usize),
    /// Frame size it was opened for.
    asked: (usize, usize),
}

impl Sink {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine, seq: 0, device: None }
    }

    /// Send one frame. Returns the text shown in the UI.
    pub fn run_once(&mut self) -> Result<String, String> {
        let (frame, fill) = self.engine.next_frame(&mut self.seq);
        // The driver refuses another size once something was written, so a new size needs a new start.
        // shortcut: while an app watches the old size stays until the next change, retry when it stops if that looks blurry.
        self.device.take_if(|d| d.asked != (frame.w, frame.h));
        let device = match &mut self.device {
            Some(d) => d,
            None => {
                let path = find().ok_or("No virtual camera yet")?;
                self.device.insert(Device::open(&path, &frame).map_err(|e| format!("{}: {e}", path.display()))?)
            }
        };
        if let Err(e) = device.write(&frame, fill) {
            self.device = None;
            return Err(format!("Virtual camera: {e}"));
        }
        Ok("Phoka".into())
    }
}

fn find() -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/video4linux").ok()?.flatten().find_map(|entry| {
        let name = std::fs::read_to_string(entry.path().join("name")).ok()?;
        (name.trim() == "Phoka").then(|| PathBuf::from("/dev").join(entry.file_name()))
    })
}

impl Device {
    fn open(path: &std::path::Path, frame: &I420) -> io::Result<Self> {
        let file = File::options().read(true).write(true).open(path)?;
        let mut d = Self { file, size: (0, 0), asked: (0, 0) };
        d.negotiate(frame)?;
        Ok(d)
    }

    /// Ask for the frame's own size. While an app is watching, the driver keeps the old one and we scale.
    fn negotiate(&mut self, frame: &I420) -> io::Result<()> {
        // struct v4l2_format as words: [0] type, [2..] v4l2_pix_format
        let mut f = [0u32; 52];
        f[0] = 2; // V4L2_BUF_TYPE_VIDEO_OUTPUT
        f[2] = frame.w as u32;
        f[3] = frame.h as u32;
        f[4] = YU12;
        f[5] = 1; // progressive
        f[6] = frame.w as u32;
        f[7] = frame.data.len() as u32;
        f[8] = 3; // V4L2_COLORSPACE_REC709
        let fd = self.file.as_raw_fd();
        // SAFETY: f is exactly sizeof(struct v4l2_format) = 208 bytes and outlives both calls.
        let ok = unsafe { libc::ioctl(fd, VIDIOC_S_FMT, f.as_mut_ptr()) == 0 || {
            f = [0; 52];
            f[0] = 2;
            libc::ioctl(fd, VIDIOC_G_FMT, f.as_mut_ptr()) == 0
        } };
        if !ok {
            return Err(io::Error::last_os_error());
        }
        if f[4] != YU12 || f[2] == 0 || f[3] == 0 {
            return Err(io::Error::other("another program is using it with a different format"));
        }
        self.size = (f[2] as usize, f[3] as usize);
        self.asked = (frame.w, frame.h);
        Ok(())
    }

    fn write(&mut self, frame: &I420, fill: bool) -> io::Result<()> {
        if self.size == (frame.w, frame.h) {
            self.file.write_all(&frame.data)
        } else {
            self.file.write_all(&fit(frame, self.size.0, self.size.1, fill).data)
        }
    }
}
