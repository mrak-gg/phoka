//! Client side of the phone protocol. The format is documented in android/.../Link.kt.

use ring::{aead, hmac, rand::SecureRandom};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const JSON: u8 = 1;
pub const VIDEO: u8 = 2;
pub const STATUS: u8 = 3;
pub const PING: u8 = 4;
pub const KEYFRAME: u8 = 5;
pub const ACK: u8 = 6;

const MAX_MESSAGE: usize = 16 << 20;

struct Sealer {
    key: aead::LessSafeKey,
    counter: u64,
}

impl Sealer {
    fn new(psk: &[u8], label: &str, salt: &[u8]) -> Self {
        let mut ctx = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, psk));
        ctx.update(label.as_bytes());
        ctx.update(salt);
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, ctx.sign().as_ref()).expect("32-byte key");
        Self { key: aead::LessSafeKey::new(key), counter: 0 }
    }

    /// Counter nonce; the key is unique per connection and direction.
    fn nonce(&mut self) -> aead::Nonce {
        let mut n = [0; 12];
        n[4..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        aead::Nonce::assume_unique_for_key(n)
    }

    fn seal(&mut self, data: &mut Vec<u8>) {
        let nonce = self.nonce();
        self.key.seal_in_place_append_tag(nonce, aead::Aad::empty(), data).expect("message fits");
    }

    fn open(&mut self, data: &mut Vec<u8>) -> io::Result<()> {
        let nonce = self.nonce();
        let len = self.key.open_in_place(nonce, aead::Aad::empty(), data).map_err(|_| bad("decryption failed"))?.len();
        data.truncate(len);
        Ok(())
    }
}

fn bad(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m)
}

pub struct Reader {
    stream: io::BufReader<TcpStream>,
    rx: Option<Sealer>,
}

#[derive(Clone)]
pub struct Writer {
    tx: Arc<Mutex<(TcpStream, Option<Sealer>)>>,
    /// Outside the lock, so closing never waits for a stalled send.
    socket: Arc<TcpStream>,
}

/// `code` is the pairing code for Wi-Fi, or None over USB.
pub fn connect(mut stream: TcpStream, code: Option<&str>) -> io::Result<(Reader, Writer)> {
    stream.set_nodelay(true)?;
    // The phone sends status twice a second, so silence means the link is dead.
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut hello = *b"PHOKA002................";
    ring::rand::SystemRandom::new().fill(&mut hello[8..]).map_err(|_| bad("no randomness"))?;
    stream.write_all(&hello)?;
    let mut salt = [0; 32];
    salt[..16].copy_from_slice(&hello[8..]);
    stream.read_exact(&mut salt[16..])?;
    let sealer = |label| code.map(|c| Sealer::new(c.as_bytes(), label, &salt));
    let reader = Reader { stream: io::BufReader::with_capacity(1 << 18, stream.try_clone()?), rx: sealer("s2c") };
    let socket = Arc::new(stream.try_clone()?);
    Ok((reader, Writer { tx: Arc::new(Mutex::new((stream, sealer("c2s")))), socket }))
}

impl Reader {
    /// First byte is the message type.
    pub fn read(&mut self) -> io::Result<Vec<u8>> {
        let mut len = [0; 4];
        self.stream.read_exact(&mut len)?;
        let len = u32::from_be_bytes(len) as usize;
        if len == 0 || len > MAX_MESSAGE {
            return Err(bad("bad message length"));
        }
        let mut body = vec![0; len];
        self.stream.read_exact(&mut body)?;
        if let Some(rx) = &mut self.rx {
            rx.open(&mut body)?;
        }
        if body.is_empty() { Err(bad("empty message")) } else { Ok(body) }
    }
}

impl Writer {
    pub fn send(&self, kind: u8, payload: &[u8]) -> io::Result<()> {
        let mut guard = self.tx.lock().unwrap();
        let (stream, tx) = &mut *guard;
        let mut body = vec![kind];
        body.extend_from_slice(payload);
        if let Some(tx) = tx {
            tx.seal(&mut body);
        }
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.append(&mut body);
        stream.write_all(&out)
    }

    pub fn close(&self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Undo what people do to codes when typing them.
pub fn normalise_code(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Phone side of the handshake.
    pub fn accept(l: &TcpListener, code: &str) -> (Reader, Writer) {
        let (mut s, _) = l.accept().unwrap();
        let mut hello = [0; 24];
        s.read_exact(&mut hello).unwrap();
        s.write_all(&[7; 16]).unwrap();
        let salt = [&hello[8..], &[7; 16]].concat();
        let sealer = |label| Some(Sealer::new(code.as_bytes(), label, &salt));
        let reader = Reader { stream: io::BufReader::new(s.try_clone().unwrap()), rx: sealer("c2s") };
        let socket = Arc::new(s.try_clone().unwrap());
        (reader, Writer { tx: Arc::new(Mutex::new((s, sealer("s2c")))), socket })
    }

    /// Replies with "ok" if the client's first message decrypts.
    fn phone(code: &'static str) -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut r, w) = accept(&l, code);
            if r.read().is_ok() {
                w.send(JSON, b"ok").unwrap();
            }
        });
        addr
    }

    #[test]
    fn right_code_works_and_wrong_code_is_refused() {
        for (code, ok) in [("RIGHT", true), ("WRONG", false)] {
            let (mut r, w) = connect(TcpStream::connect(phone("RIGHT")).unwrap(), Some(code)).unwrap();
            w.send(JSON, b"{}").unwrap();
            assert_eq!(r.read().ok(), ok.then(|| b"\x01ok".to_vec()));
        }
    }

    /// The same bytes as in the phone's LinkTest.kt, so the two sides cannot drift apart.
    #[test]
    fn encrypts_like_the_phone() {
        let salt: Vec<u8> = (0..32).collect();
        let mut sealer = Sealer::new(b"0123456789AB", "c2s", &salt);
        let sealed = [b"first", b"again"].map(|text| {
            let mut data = text.to_vec();
            sealer.seal(&mut data);
            data.iter().map(|b| format!("{b:02x}")).collect::<String>()
        });
        assert_eq!(sealed, ["d8690ed46556179e12fd6f4122effa5d5e6874aedf", "370e53a95a5e687543b79910d619daf15feb7e137f"]);
    }

    #[test]
    fn codes_are_forgiving() {
        assert_eq!(normalise_code(" ab0o-1lI2 "), "AB001112");
    }
}
