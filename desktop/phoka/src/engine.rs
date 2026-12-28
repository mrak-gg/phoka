//! Background work: keep a phone connected, decode its video, hand frames to the virtual camera.

use crate::adb::{self, Device};
use crate::decoder::Decoder;
use crate::link::{self, Writer};
use crate::model::{Phone, PhoneStatus, Settings, Transport};
use crate::sink::Sink;
use phoka_frame::{I420, fit};
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

const PORT: u16 = 4748;
const BUSY: &str = "The phone is connected to another PC";

/// A setup step the UI offers as a button.
const WAITING: &str = "Waiting for Phoka to start on your phone";
const PHONE_BUSY: &str = "The phone is still busy, trying again";
const IDLE: &str = "Ready. The phone's camera starts when an app needs it";
/// Long enough that an app checking or switching cameras does not restart the phone's.
const IDLE_AFTER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });

#[derive(Clone, PartialEq)]
pub enum Fix {
    InstallAdb,
    InstallApp(String),
    /// The phone is on this network; its pairing code is needed.
    Pair,
}

pub struct State {
    pub settings: Settings,
    pub enabled: bool,
    pub status: String,
    pub fix: Option<Fix>,
    /// "USB" or "Wi-Fi" while connected.
    pub via: Option<&'static str>,
    pub phone: Option<Phone>,
    pub phone_status: PhoneStatus,
    pub fps: f32,
    pub mbps: f32,
    /// Camera capture to finished picture: average and worst over the last second, in ms.
    pub delay: Option<(f32, f32)>,
    /// What decodes the video, and why if that is not the chosen one.
    pub decoder: Option<(&'static str, Option<String>)>,
    pub sink: Result<String, String>,
    pub preview: Option<Preview>,
    /// A newer version of Phoka.
    pub update: Option<crate::update::Update>,
    socket: Option<Writer>,
}

pub struct Preview {
    pub frame: Arc<I420>,
    /// Upright phone frame size before it was placed on the output canvas.
    pub source: (usize, usize),
}

pub struct Engine {
    state: Mutex<State>,
    changed: Condvar,
    output: Mutex<Output>,
    fresh: Condvar,
    /// There is only a tray icon.
    hidden: AtomicBool,
    window: Mutex<Option<eframe::egui::Context>>,
    /// Apps reading the virtual camera. Only counted on Windows.
    pub viewers: AtomicU32,
    epoch: Instant,
}

#[derive(Clone)]
struct Output {
    seq: u64,
    frame: Arc<I420>,
    fill: bool,
}

impl State {
    pub fn toggle(&mut self) {
        self.enabled = !self.enabled;
        self.status = if self.enabled { "Looking for your phone" } else { "Off" }.into();
        self.fix = None;
    }
}

impl Engine {
    pub fn start(settings: Settings, hidden: bool) -> Arc<Self> {
        let engine = Arc::new(Self {
            output: Mutex::new(Output { seq: 0, frame: Arc::new(I420::black(1920, 1080)), fill: true }),
            state: Mutex::new(State {
                settings,
                enabled: true,
                status: "Looking for your phone".into(),
                fix: None,
                via: None,
                phone: None,
                phone_status: PhoneStatus::default(),
                fps: 0.0,
                mbps: 0.0,
                delay: None,
                decoder: None,
                sink: Err("Starting".into()),
                preview: None,
                update: None,
                socket: None,
            }),
            changed: Condvar::new(),
            fresh: Condvar::new(),
            hidden: AtomicBool::new(hidden),
            window: Mutex::new(None),
            viewers: AtomicU32::new(0),
            epoch: Instant::now(),
        });
        let e = engine.clone();
        std::thread::spawn(move || e.connect_loop());
        let e = engine.clone();
        std::thread::spawn(move || e.sink_loop());
        engine
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Call after editing settings, without holding the state.
    pub fn notify(&self) {
        // Whoever checked just before the change is waiting once this lock is free, so nobody misses it.
        drop(self.state());
        self.changed.notify_all();
    }

    /// None once the window is gone and only the tray icon is left.
    pub fn set_window(&self, window: Option<eframe::egui::Context>) {
        self.hidden.store(window.is_none(), Relaxed);
        *self.window.lock().unwrap() = window;
        self.state().preview = None;
        self.notify();
    }

    /// Show changed state in the window, or the tray.
    pub fn repaint(&self) {
        match &*self.window.lock().unwrap() {
            Some(window) => window.request_repaint(),
            #[cfg(windows)]
            None => crate::windows_app::wake(),
            #[cfg(not(windows))]
            None => {}
        }
    }

    /// Wait until the number of viewers is not `last`, and return it.
    #[cfg(windows)]
    pub fn wait_for_viewers(&self, last: u32) -> u32 {
        drop(self.changed.wait_while(self.state(), |_| self.viewers.load(Relaxed) == last));
        self.viewers.load(Relaxed)
    }

    /// Drop the current connection and look again with the current settings.
    pub fn reconnect(&self) {
        let socket = self.state().socket.take();
        if let Some(s) = socket {
            s.close();
        }
        self.notify();
    }

    /// In the tray with no app using the camera, the phone gets to rest instead of filming all day.
    fn wanted(&self) -> bool {
        !self.hidden.load(Relaxed) || self.viewers.load(Relaxed) > 0
    }

    fn report(&self, status: impl Into<String>, fix: Option<Fix>) {
        let status = status.into();
        let mut s = self.state();
        if s.enabled && (s.status != status || s.fix != fix) {
            (s.status, s.fix) = (status, fix);
            drop(s);
            self.repaint();
        }
    }

    fn connect_loop(&self) {
        let mut launched = None;
        let mut wifi = Wifi::default();
        loop {
            let began = Instant::now();
            let (enabled, transport) = {
                let s = self.state();
                (s.enabled, s.settings.transport)
            };
            if enabled && !self.wanted() {
                self.report(IDLE, None);
            } else if enabled {
                let usb = transport != Transport::Wifi && self.try_usb(&mut launched);
                if !usb && transport != Transport::Usb {
                    self.try_wifi(&mut wifi);
                }
            } else {
                launched = None;
            }
            // Wakes early when something changes. Nothing to look for while resting, so then only that counts.
            let s = self.state();
            // Measured from the start of the attempt, so a lost connection is picked up at once.
            let rest = if s.enabled && self.wanted() {
                Duration::from_millis(1500).saturating_sub(began.elapsed()).max(Duration::from_millis(200))
            } else {
                Duration::from_secs(60)
            };
            drop(self.changed.wait_timeout(s, rest));
        }
    }

    /// True if a USB phone was found, even when it is not usable yet.
    fn try_usb(&self, launched: &mut Option<String>) -> bool {
        let serial = match adb::detect() {
            Device::Ready(serial) => serial,
            other => {
                *launched = None;
                let (auto, paired) = {
                    let s = self.state();
                    (s.settings.transport == Transport::Auto, !s.settings.wifi_code.is_empty())
                };
                match other {
                    // Wi-Fi is next and has its own message.
                    Device::NoAdb | Device::None if auto => {}
                    Device::Unauthorized if auto && paired => {}
                    Device::NoAdb => self.report("USB needs Android's adb tool", Some(Fix::InstallAdb)),
                    Device::Unauthorized => {
                        self.report("Unlock the phone and allow USB debugging", None);
                        return true;
                    }
                    Device::NeedsApp(serial) => {
                        self.report("The phone needs the Phoka app", Some(Fix::InstallApp(serial)));
                        return true;
                    }
                    _ => self.report("Plug in your phone with USB debugging on", None),
                }
                return false;
            }
        };
        let attempt = || -> Result<(), String> {
            let port = adb::forward(&serial)?;
            let stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
            self.session(stream, None, "USB").map_err(|e| e.to_string())
        };
        let result = attempt();
        if result.as_ref().is_err_and(|e| e == BUSY) {
            self.report(BUSY, None);
        } else if result.is_err() && launched.as_ref() != Some(&serial) {
            // Only once per plug-in, so pressing Stop on the phone sticks.
            self.report("Starting the phone app", None);
            *launched = Some(serial.clone());
            if let Err(e) = adb::launch_app(&serial) {
                self.report(format!("Could not start the phone app: {e}"), None);
            }
            std::thread::sleep(Duration::from_millis(1000));
        } else if result.is_err() {
            self.report("Open Phoka on the phone and press Start", None);
        }
        true
    }

    fn try_wifi(&self, wifi: &mut Wifi) {
        let (host, last, code) = {
            let s = self.state();
            (s.settings.wifi_host.trim().to_string(), s.settings.last_address.parse::<IpAddr>().ok(), link::normalise_code(&s.settings.wifi_code))
        };
        let targets: Vec<SocketAddr> = if host.is_empty() {
            // After a refusal look at all phones, it may be another one this code is for.
            let found = discover(last.filter(|_| wifi.refused == 0));
            if let (true, Some((_, name))) = (code.is_empty(), found.first()) {
                return self.report(format!("Found {name}"), Some(Fix::Pair));
            }
            let found: Vec<_> = found.into_iter().map(|(a, _)| a).collect();
            if found.is_empty() { last.map(|ip| (ip, PORT).into()).into_iter().collect() } else { found }
        } else {
            (host.as_str(), PORT).to_socket_addrs().map(Iterator::collect).unwrap_or_default()
        };
        if targets.is_empty() {
            return self.report(WAITING, None);
        }
        if code.is_empty() {
            return self.report("Pair your phone", Some(Fix::Pair));
        }
        let mut refused = false;
        for addr in targets {
            let Ok(stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else { continue };
            if self.session(stream, Some(&code), "Wi-Fi").is_ok() {
                *wifi = Wifi { worked: code, refused: 0 };
                return;
            }
            refused = true;
        }
        if !refused {
            return self.report(WAITING, None);
        }
        wifi.refused += 1;
        // The phone needs 5 s to notice that a connection is dead, and refuses new ones until then.
        if wifi.worked == code && wifi.refused < 5 {
            self.report(PHONE_BUSY, None);
        } else {
            self.report("That code is wrong, or another PC is using the phone", Some(Fix::Pair));
        }
    }

    /// Runs until the connection ends. Err means it never got going.
    fn session(&self, stream: TcpStream, code: Option<&str>, via: &'static str) -> std::io::Result<()> {
        let address = stream.peer_addr().ok();
        // While pairing the message stays, so the code can be corrected in peace.
        if self.state().fix != Some(Fix::Pair) {
            self.report(format!("Connecting over {via}"), None);
        }
        let (mut reader, writer) = link::connect(stream, code)?;
        writer.send(link::PING, &self.clock().to_be_bytes())?;
        #[cfg(windows)]
        let _radio = (via == "Wi-Fi").then(crate::wifi_windows::LowLatency::enable);
        // The handshake worked, so hanging up now is a refusal.
        let hello = reader.read().map_err(|_| std::io::Error::other(BUSY))?;
        let phone: Phone = serde_json::from_slice(&hello[1..])?;
        {
            let mut s = self.state();
            if !s.enabled {
                return Ok(());
            }
            if let Some(code) = &phone.code {
                s.settings.wifi_code = code.clone();
            }
            if let (Some(phone), "Wi-Fi") = (address, via) {
                s.settings.last_address = phone.ip().to_string();
            }
            s.settings.camera.fix(&phone);
            s.status = format!("Connected to {}", phone.name);
            s.fix = None;
            s.via = Some(via);
            s.phone = Some(phone);
            s.phone_status = PhoneStatus::default();
            s.socket = Some(writer.clone());
        }
        std::thread::scope(|scope| {
            scope.spawn(|| self.send_settings(&writer));
            if let (Some(phone), "Wi-Fi") = (address, via) {
                scope.spawn(move || self.keep_radio_awake(phone));
            }
            let result = self.receive(&mut reader, &writer);
            eprintln!("{via} session ended: {result}");
            writer.close();
            let mut s = self.state();
            (s.via, s.phone, s.socket, s.preview, s.fps, s.mbps, s.delay, s.decoder) = (None, None, None, None, 0.0, 0.0, None, None);
            s.status = if !s.enabled { "Off".into() } else if self.wanted() { "Connection lost, trying again".into() } else { IDLE.into() };
            drop(s);
            self.notify();
        });
        // Never leave a frozen face on screen.
        self.clear();
        self.repaint();
        Ok(())
    }

    /// A PC that mostly receives lets its Wi-Fi radio nap, and the router then holds our video for up
    /// to 200 ms. Sending anything wakes it, so send one byte every 8 ms. The phone ignores them.
    fn keep_radio_awake(&self, phone: SocketAddr) {
        let Ok(socket) = UdpSocket::bind(if phone.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }) else { return };
        while self.state().via.is_some() {
            let _ = socket.send_to(&[0], phone);
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    fn send_settings(&self, writer: &Writer) {
        let mut sent = None;
        let mut round = 0;
        let mut used = Instant::now();
        let mut s = self.state();
        while s.via.is_some() {
            if self.wanted() {
                used = Instant::now();
            } else if used.elapsed() > IDLE_AFTER {
                drop(s);
                return writer.close();
            }
            let now = s.settings.camera.clone();
            drop(s);
            let result = if sent.as_ref() == Some(&now) {
                writer.send(link::PING, &self.clock().to_be_bytes())
            } else {
                writer.send(link::JSON, &serde_json::to_vec(&now).expect("plain data"))
            };
            sent = Some(now);
            if result.is_err() {
                return writer.close();
            }
            s = self.state();
            if s.via.is_some() && sent.as_ref() == Some(&s.settings.camera) {
                // A quick burst first, to agree on the clocks.
                round += 1;
                s = self.changed.wait_timeout(s, Duration::from_millis(if round < 10 { 100 } else { 1000 })).unwrap().0;
            }
        }
    }

    fn receive(&self, reader: &mut link::Reader, writer: &Writer) -> String {
        let clocks = Mutex::new(Clocks::default());
        let (frames, incoming) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| self.decode(incoming, writer, &clocks));
            // Ends the decoder by dropping its channel on return.
            let frames = frames;
            loop {
                let message = match reader.read() {
                    Ok(m) => m,
                    Err(e) => return e.to_string(),
                };
                match message[0] {
                    link::STATUS => {
                        if let Ok(status) = serde_json::from_slice::<PhoneStatus>(&message[1..]) {
                            // The connection outlives a lost camera, and apps would keep getting the last picture.
                            if status.error.is_some() {
                                self.clear();
                            }
                            self.state().phone_status = status;
                        }
                        if !self.hidden.load(Relaxed) {
                            self.repaint();
                        }
                    }
                    link::PING if message.len() == 17 => clocks.lock().unwrap().add(number(&message[1..]), number(&message[9..]), self.clock()),
                    link::VIDEO if message.len() > 10 => {
                        if frames.send(message).is_err() {
                            return "video decoder stopped".into();
                        }
                    }
                    _ => {}
                }
            }
        })
    }

    /// Decodes everything, because each frame builds on the last, but only shows the newest of a burst.
    fn decode(&self, incoming: mpsc::Receiver<Vec<u8>>, writer: &Writer, clocks: &Mutex<Clocks>) {
        let mut decoder = Decoder::new(self.state().settings.decoding);
        let mut waiting_for_key = true;
        let (mut frames, mut bytes, mut since) = (0, 0, Instant::now());
        let (mut shown, mut total, mut worst) = (0, 0.0, 0f32);
        let mut last_shown = Instant::now();
        let mut next = incoming.recv().ok();
        while let Some(message) = next {
            let choice = self.state().settings.decoding;
            if choice != decoder.choice() {
                decoder = Decoder::new(choice);
                waiting_for_key = true;
                let _ = writer.send(link::KEYFRAME, &[]);
            }
            let key = message[1] != 0;
            let captured = number(&message[2..]);
            bytes += message.len();
            let mut picture = None;
            if key || !waiting_for_key {
                waiting_for_key = false;
                match decoder.decode(&message[10..], captured) {
                    Ok(p) => picture = p,
                    Err(e) => {
                        eprintln!("video decoder: {e}");
                        waiting_for_key = true;
                        let _ = writer.send(link::KEYFRAME, &[]);
                    }
                }
            }
            // After decoding, so a slow PC holds the phone back as well.
            let _ = writer.send(link::ACK, &captured.to_be_bytes());
            let queued = incoming.try_recv().ok();
            if let Some((picture, captured)) = picture {
                frames += 1;
                // Even when behind, keep the picture moving.
                if queued.is_none() || last_shown.elapsed() > Duration::from_millis(50) {
                    last_shown = Instant::now();
                    self.show(picture);
                    if let Some(offset) = clocks.lock().unwrap().offset() {
                        let ms = (self.clock() as i64 + offset - captured as i64) as f32 / 1000.0;
                        (shown, total, worst) = (shown + 1, total + ms, worst.max(ms));
                    }
                }
            }
            let elapsed = since.elapsed().as_secs_f32();
            if elapsed >= 1.0 {
                let mut s = self.state();
                (s.fps, s.mbps) = (frames as f32 / elapsed, bytes as f32 * 8e-6 / elapsed);
                s.decoder = Some(decoder.in_use());
                s.delay = (shown > 0).then(|| (total / shown as f32, worst));
                (frames, bytes, since) = (0, 0, Instant::now());
                (shown, total, worst) = (0, 0.0, 0.0);
            }
            next = queued.or_else(|| incoming.recv().ok());
        }
    }

    fn clock(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    fn show(&self, frame: I420) {
        let (orient, tone, fill, preview) = {
            let s = self.state();
            (s.settings.orient(s.phone_status.rotation), s.settings.tone(), s.settings.fill, s.settings.preview && !self.hidden.load(Relaxed))
        };
        let mut frame = orient.apply(frame);
        tone.apply(&mut frame);
        let source = (frame.w, frame.h);
        // Video apps expect landscape, so a portrait phone goes on a landscape canvas.
        if frame.h > frame.w {
            frame = fit(&frame, frame.h, frame.w, fill);
        }
        let frame = self.publish(frame, fill);
        self.state().preview = preview.then_some(Preview { frame, source });
        if preview {
            self.repaint();
        }
    }

    fn publish(&self, frame: I420, fill: bool) -> Arc<I420> {
        let frame = Arc::new(frame);
        let mut o = self.output.lock().unwrap();
        *o = Output { seq: o.seq + 1, frame: frame.clone(), fill };
        self.fresh.notify_all();
        frame
    }

    /// Black instead of the last picture. Keeps the size, because changing it interrupts the camera on Linux.
    fn clear(&self) {
        let (w, h) = {
            let o = self.output.lock().unwrap();
            (o.frame.w, o.frame.h)
        };
        self.publish(I420::black(w, h), true);
    }

    /// Next frame after `seq`, or the same one again after 200 ms so camera apps never starve.
    pub fn next_frame(&self, seq: &mut u64) -> (Arc<I420>, bool) {
        let guard = self.output.lock().unwrap();
        let (o, _) = self.fresh.wait_timeout_while(guard, Duration::from_millis(200), |o| o.seq == *seq).unwrap();
        *seq = o.seq;
        (o.frame.clone(), o.fill)
    }

    fn sink_loop(self: Arc<Self>) {
        let mut sink = Sink::new(self.clone());
        loop {
            let result = sink.run_once();
            let mut s = self.state();
            if s.sink != result {
                s.sink = result;
                drop(s);
                self.repaint();
            }
        }
    }
}

/// What Wi-Fi attempts teach the next one.
#[derive(Default)]
struct Wifi {
    /// The last code that connected.
    worked: String,
    /// Refusals in a row.
    refused: u32,
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_be_bytes(bytes[..8].try_into().unwrap())
}

/// Phone clock minus ours, from the ping that spent the least time on the network recently.
#[derive(Default)]
struct Clocks(VecDeque<(u64, i64)>);

impl Clocks {
    fn add(&mut self, sent: u64, phone: u64, now: u64) {
        let trip = now.saturating_sub(sent);
        self.0.push_back((trip, phone as i64 - (sent + trip / 2) as i64));
        if self.0.len() > 60 {
            self.0.pop_front();
        }
    }

    fn offset(&self) -> Option<i64> {
        self.0.iter().min().map(|(_, offset)| *offset)
    }
}

/// Some routers do not pass broadcasts on to phones, so ask each address of the home network by itself.
/// Returns where the answers arrive.
fn ask_everyone(from: &[IpAddr]) -> Vec<UdpSocket> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if last.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
        return Vec::new();
    }
    *last = Some(Instant::now());
    let mut sockets = Vec::new();
    for ip in from {
        let IpAddr::V4(own) = ip else { continue };
        if !own.is_private() {
            continue;
        }
        // shortcut: assumes a network of 254 addresses, read the real mask if a larger one turns up.
        let [a, b, c, _] = own.octets();
        let all: Vec<u8> = (1..255).collect();
        // Messages to unused addresses wait in the socket, and one socket holds only about 200.
        for part in all.chunks(64) {
            let Ok(socket) = UdpSocket::bind((*ip, 0)) else { continue };
            if socket.set_nonblocking(true).is_err() {
                continue;
            }
            for d in part {
                let _ = socket.send_to(b"PHOKA?", (IpAddr::from([a, b, c, *d]), PORT));
            }
            sockets.push(socket);
        }
    }
    sockets
}

/// Address and name of phones that answer within 600 ms, or sooner once `expected` does.
fn discover(expected: Option<IpAddr>) -> Vec<(SocketAddr, String)> {
    /// Who answered last time, for networks where only `ask_everyone` finds them.
    static KNOWN: Mutex<Vec<SocketAddr>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap();
    // A broadcast only leaves through one network, which may be a VPN or virtual machine. On Windows the
    // PC's own name resolves to its address on each network, so ask from all of them.
    let own = std::env::var("COMPUTERNAME").ok().and_then(|name| (name, 0).to_socket_addrs().ok());
    let mut from: Vec<IpAddr> = own.into_iter().flatten().filter(SocketAddr::is_ipv4).map(|a| a.ip()).collect();
    // Connecting a UDP socket sends nothing, it only picks the network that leads to the internet.
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0")
        && socket.connect("192.0.2.1:9").is_ok()
        && let Ok(own) = socket.local_addr()
        && !from.contains(&own.ip())
    {
        from.push(own.ip());
    }
    let mut sockets: Vec<UdpSocket> = std::iter::once(IpAddr::from([0, 0, 0, 0]))
        .chain(from.iter().copied())
        .filter_map(|ip| {
            let socket = UdpSocket::bind((ip, 0)).ok()?;
            socket.set_broadcast(true).ok()?;
            socket.set_nonblocking(true).ok()?;
            socket.send_to(b"PHOKA?", ("255.255.255.255", PORT)).ok()?;
            for phone in known.iter().copied().chain(expected.map(|ip| (ip, PORT).into())) {
                let _ = socket.send_to(b"PHOKA?", phone);
            }
            Some(socket)
        })
        .collect();
    let mut found: Vec<(SocketAddr, String)> = Vec::new();
    let mut buf = [0; 128];
    let start = Instant::now();
    let mut asked_all = false;
    while start.elapsed() < Duration::from_millis(600) && !found.iter().any(|(a, _)| Some(a.ip()) == expected) {
        std::thread::sleep(Duration::from_millis(20));
        if found.is_empty() && !asked_all && start.elapsed() > Duration::from_millis(200) {
            asked_all = true;
            sockets.extend(ask_everyone(&from));
        }
        for socket in &sockets {
            while let Ok((n, from)) = socket.recv_from(&mut buf) {
                if let Some(name) = buf[..n].strip_prefix(b"PHOKA!")
                    && !found.iter().any(|(a, _)| *a == from)
                {
                    found.push((from, String::from_utf8_lossy(name).into_owned()));
                }
            }
        }
    }
    if !found.is_empty() {
        *known = found.iter().map(|(a, _)| *a).collect();
    }
    found
}

/// Needs a real phone on USB with the app installed, and Wi-Fi on the same network:
/// cargo test --release -- --ignored --nocapture
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Decoding;
    use crate::model::CameraSettings;

    /// Frees the phone for the next test, also after a failure.
    struct Session(Arc<Engine>);
    impl std::ops::Deref for Session {
        type Target = Engine;
        fn deref(&self) -> &Engine {
            &self.0
        }
    }
    impl Drop for Session {
        fn drop(&mut self) {
            self.0.state().enabled = false;
            self.0.reconnect();
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn wait(engine: &Engine, what: &str, secs: u64, mut ok: impl FnMut(&mut State) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !ok(&mut engine.state()) {
            let s = engine.state();
            let state = format!("status: {}, phone: {:?}, {} Mbit/s", s.status, s.phone_status.error, s.mbps);
            drop(s);
            assert!(Instant::now() < end, "timed out: {what}. {state}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn set(engine: &Engine, edit: impl FnOnce(&mut CameraSettings)) {
        edit(&mut engine.state().settings.camera);
        engine.notify();
    }

    /// Switch format, wait for frames of that size, then report the steady frame rate.
    fn stream(engine: &Engine, cam: &str, w: u32, h: u32, fps: u32) -> f32 {
        set(engine, |c| (c.camera, c.width, c.height, c.fps) = (cam.into(), w, h, fps));
        let long = w.max(h) as usize;
        engine.state().preview = None;
        wait(engine, &format!("camera {cam} {w}x{h}@{fps}"), 10, |s| s.preview.take().is_some_and(|p| p.source.0.max(p.source.1) == long));
        std::thread::sleep(Duration::from_millis(2600));
        engine.state().fps
    }

    #[test]
    fn clock_offset_trusts_the_fastest_ping() {
        let mut c = Clocks::default();
        assert_eq!(c.offset(), None);
        c.add(1000, 501_090, 81_000); // slow answer: 80 ms, lopsided
        c.add(100_000, 601_000, 102_000); // 2 ms
        assert_eq!(c.offset(), Some(500_000));
    }

    /// A simulated phone with a clock 5 s ahead, whose network freezes once for 400 ms.
    #[test]
    fn simulated_phone_streams_and_catches_up_after_a_stall() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", PORT)).unwrap();
        let start = Instant::now();
        let clock = move || (start.elapsed() + Duration::from_secs(5)).as_micros() as u64;
        let acks = Arc::new(Mutex::new(Vec::new()));
        let heard = acks.clone();
        std::thread::spawn(move || {
            let (mut r, w) = link::tests::accept(&listener, "ABCD");
            r.read().unwrap();
            let camera = r#"{"id":"0","front":false,"focal_mm":24,"sizes":[{"w":640,"h":360,"fps":[30]}],"zoom":[1,1],"ev":[0,0],"ev_step":0,"min_focus":0,
                "torch_levels":0,"white_balance":[],"stabilization":[],"noise_reduction":[],"sharpening":[],"antibanding":[],"effect":[]}"#;
            w.send(link::JSON, format!(r#"{{"name":"sim","cameras":[{camera}]}}"#).as_bytes()).unwrap();
            let answers = w.clone();
            std::thread::spawn(move || {
                while let Ok(m) = r.read() {
                    match m[0] {
                        link::PING => drop(answers.send(link::PING, &[&m[1..], &clock().to_be_bytes()[..]].concat())),
                        link::ACK => heard.lock().unwrap().push(number(&m[1..])),
                        _ => {}
                    }
                }
            });
            let mut encoder = openh264::encoder::Encoder::new().unwrap();
            let mut late = Vec::new();
            for i in 0..150u32 {
                let mut frame = I420::black(640, 360);
                frame.data[..640 * 360].fill(40 + i as u8);
                let yuv = openh264::formats::YUVBuffer::from_vec(frame.data, 640, 360);
                let h264 = encoder.encode(&yuv).unwrap().to_vec();
                late.push([&[(i == 0) as u8][..], &clock().to_be_bytes(), &h264].concat());
                if !(60..72).contains(&i) {
                    late.drain(..).for_each(|m| w.send(link::VIDEO, &m).unwrap());
                }
                std::thread::sleep(Duration::from_millis(33));
            }
            // Another app takes the camera. Repeated like the real phone does, until the PC hangs up.
            while w.send(link::STATUS, br#"{"error":"Another app is using the camera"}"#).is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let settings = Settings { transport: Transport::Wifi, wifi_host: "127.0.0.1".into(), wifi_code: "abcd".into(), ..Default::default() };
        let engine = Session(Engine::start(settings, false));
        let mut worst = Vec::new();
        wait(&engine, "150 frames", 15, |s| {
            if let Some((mean, w)) = s.delay && worst.last() != Some(&(mean, w)) {
                worst.push((mean, w));
            }
            acks.lock().unwrap().len() == 150
        });
        println!("per second (mean, worst) ms: {worst:.0?}");
        assert!(acks.lock().unwrap().is_sorted());
        let last = worst.last().unwrap();
        assert!(worst.len() >= 3 && last.0 > -5.0 && last.0 < 50.0, "delay did not recover: {worst:?}");

        wait(&engine, "the lost camera", 5, |s| s.phone_status.error.is_some());
        std::thread::sleep(Duration::from_millis(500));
        assert!(*engine.next_frame(&mut 0).0 == I420::black(640, 360), "the last picture stayed on screen");
        let s = engine.state();
        assert_eq!((s.via, s.settings.last_address.as_str()), (Some("Wi-Fi"), "127.0.0.1"));
    }

    /// The phone may hold on to a dead connection for a while. That must not look like a wrong code.
    #[test]
    fn reconnects_quickly_and_does_not_blame_a_code_that_worked() {
        let listener = std::net::TcpListener::bind(("127.0.0.2", PORT)).unwrap();
        let (tell, dropped) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut r, w) = link::tests::accept(&listener, "ABCD");
            r.read().unwrap();
            w.send(link::JSON, br#"{"name":"sim","cameras":[]}"#).unwrap();
            std::thread::sleep(Duration::from_secs(2));
            w.close();
            let lost = Instant::now();
            for stream in listener.incoming() {
                drop(stream);
                let _ = tell.send(lost.elapsed());
            }
        });
        let settings = Settings { transport: Transport::Wifi, wifi_host: "127.0.0.2".into(), wifi_code: "abcd".into(), ..Default::default() };
        let engine = Session(Engine::start(settings, false));
        let again = dropped.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(again < Duration::from_secs(1), "took {again:?} to reconnect");
        wait(&engine, "busy", 2, |s| {
            assert!(s.fix.is_none());
            s.status == PHONE_BUSY
        });
        wait(&engine, "asking for the code in the end", 15, |s| s.fix == Some(Fix::Pair));
    }

    /// In the tray the phone is let go, and called back as soon as an app opens the camera.
    #[test]
    fn rests_in_the_tray_until_an_app_watches() {
        let engine = Engine::start(Settings { transport: Transport::Usb, ..Default::default() }, false);
        assert!(engine.wanted());
        engine.hidden.store(true, Relaxed);
        assert!(!engine.wanted());
        engine.notify();
        wait(&engine, "idle status", 5, |s| s.status == IDLE);
        engine.viewers.store(1, Relaxed);
        assert!(engine.wanted());
        engine.notify();
        wait(&engine, "looking again", 5, |s| s.status != IDLE);
        engine.state().enabled = false;
        engine.reconnect();
    }

    /// One minute of delay figures: PHOKA_VIA=wifi (default) or usb, PHOKA_DECODE=auto (default), gpu or cpu. Prints a line per second.
    #[test]
    #[ignore = "needs a phone"]
    fn phone_delay() {
        let usb = std::env::var("PHOKA_VIA").is_ok_and(|v| v == "usb");
        let mut saved = Settings::load();
        if let Ok(code) = std::env::var("PHOKA_CODE") {
            saved.wifi_code = code;
        }
        let mut settings = Settings { transport: if usb { Transport::Usb } else { Transport::Wifi }, wifi_code: saved.wifi_code, wifi_host: saved.wifi_host, ..Default::default() };
        if let Some(fps) = std::env::var("PHOKA_FPS").ok().and_then(|v| v.parse().ok()) {
            settings.camera.fps = fps;
        }
        if std::env::var("PHOKA_SIZE").is_ok_and(|v| v == "720") {
            (settings.camera.width, settings.camera.height) = (1280, 720);
        }
        settings.camera.camera = std::env::var("PHOKA_CAMERA").unwrap_or_default();
        settings.decoding = match std::env::var("PHOKA_DECODE").as_deref() {
            Ok("cpu") => Decoding::Cpu,
            Ok("gpu") => Decoding::Gpu,
            _ => Decoding::Auto,
        };
        let engine = Session(Engine::start(settings, false));
        wait(&engine, "connection", 20, |s| s.via.is_some() && s.delay.is_some());
        std::thread::sleep(Duration::from_secs(3));
        let mut all = Vec::new();
        for _ in 0..std::env::var("PHOKA_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(40) {
            std::thread::sleep(Duration::from_millis(1000));
            let s = engine.state();
            let (mean, worst) = s.delay.unwrap_or((f32::NAN, f32::NAN));
            println!("  delay {mean:.0} ms, worst {worst:.0} ms, phone part {:.0} ms, {:.1} fps, {:.1} Mbit/s", s.phone_status.phone_ms, s.fps, s.mbps);
            all.push(mean);
        }
        all.sort_by(f32::total_cmp);
        println!("  decoder {:?}", engine.state().decoder);
        println!("  median {:.0} ms, slowest second {:.0} ms", all[all.len() / 2], all[all.len() - 1]);
    }

    #[test]
    #[ignore = "needs a phone"]
    fn phone_formats() {
        let engine = Session(Engine::start(Settings { transport: Transport::Usb, ..Default::default() }, false));
        wait(&engine, "USB connection", 20, |s| s.via == Some("USB"));
        let phone = engine.state().phone.clone().unwrap();
        for cam in &phone.cameras {
            let big = cam.sizes.first().unwrap();
            println!("camera {} front={} {} mm, {} sizes up to {}x{} {:?}", cam.id, cam.front, cam.focal_mm, cam.sizes.len(), big.w, big.h, big.fps);
            for (w, h) in [(1920, 1080), (big.w, big.h)] {
                let Some(size) = cam.sizes.iter().find(|s| (s.w, s.h) == (w, h)) else { continue };
                let fps = *size.fps.last().unwrap();
                let got = stream(&engine, &cam.id, w, h, fps);
                println!("  {w}x{h}@{fps}: {got:.1} fps");
                assert!(got > fps as f32 * 0.8, "too slow");
            }
        }
    }

    #[test]
    #[ignore = "needs a phone"]
    fn phone_controls_and_links() {
        let engine = Session(Engine::start(Settings { transport: Transport::Usb, ..Default::default() }, false));
        wait(&engine, "USB connection", 20, |s| s.via == Some("USB") && s.preview.is_some());

        let mut slow = false;
        set(&engine, |c| (c.auto_exposure, c.iso, c.exposure_ns, c.auto_focus, c.focus) = (false, 400, 5_000_000, false, 4.0));
        wait(&engine, "manual exposure and focus", 5, |s| {
            let l = &s.phone_status.live;
            (l.iso - 400).abs() < 20 && (l.exposure_ns - 5_000_000).abs() < 200_000 && (l.focus - 4.0).abs() < 0.3
        });
        let controls: [(&str, fn(&mut CameraSettings)); 9] = [
            ("defaults", |_| {}),
            ("zoom", |c| c.zoom = 3.0),
            ("light", |c| c.torch = 1),
            ("white balance", |c| c.white_balance = 5),
            ("stabilization", |c| c.stabilization = 1),
            ("compensation", |c| c.ev = 3),
            ("effect", |c| c.effect = 1),
            ("focus point", |c| c.meter_point = Some([0.2, 0.8])),
            ("bitrate", |c| c.bitrate = 4_000_000),
        ];
        for (name, edit) in controls {
            set(&engine, |c| {
                *c = CameraSettings { camera: c.camera.clone(), ..Default::default() };
                edit(c);
            });
            // Entering and leaving stabilization reopens the camera.
            std::thread::sleep(Duration::from_millis(if ["stabilization", "compensation"].contains(&name) { 5000 } else { 2600 }));
            let (fps, mbps, error) = { let s = engine.state(); (s.fps, s.mbps, s.phone_status.error.clone()) };
            println!("  {name}: {fps:.1} fps, {mbps:.1} Mbit/s, error {error:?}");
            slow |= error.is_some() || fps < 24.0;
        }
        set(&engine, |c| *c = CameraSettings { camera: c.camera.clone(), ..Default::default() });
        assert!(!slow, "a control broke the stream");

        engine.reconnect();
        wait(&engine, "drop", 5, |s| s.via.is_none());
        wait(&engine, "USB reconnect", 10, |s| s.via.is_some() && s.preview.take().is_some());

        let code = engine.state().settings.wifi_code.clone();
        assert_eq!(code.len(), 12);
        (engine.state().settings.transport, engine.state().settings.wifi_code) = (Transport::Wifi, "WRONGWRONG12".into());
        engine.reconnect();
        wait(&engine, "refusal of a wrong code", 10, |s| s.fix == Some(Fix::Pair));
        engine.state().settings.wifi_code = code;
        engine.notify();
        wait(&engine, "Wi-Fi connection", 10, |s| s.via == Some("Wi-Fi") && s.preview.take().is_some());
        std::thread::sleep(Duration::from_millis(3000));
        let (fps, mbps) = { let s = engine.state(); (s.fps, s.mbps) };
        println!("Wi-Fi: {fps:.1} fps, {mbps:.1} Mbit/s");
        assert!(fps > 24.0);
    }
}
