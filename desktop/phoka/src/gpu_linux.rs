//! Decoding on Intel and AMD graphics through VA-API, see vaapi.c.

use phoka_frame::I420;
use std::ffi::{c_int, c_void};

#[repr(C)]
struct Picture {
    y: *const u8,
    uv: *const u8,
    pitch: c_int,
    uv_pitch: c_int,
    w: c_int,
    h: c_int,
    id: i64,
}

unsafe extern "C" {
    fn phoka_vaapi_open(error: *mut c_int) -> *mut c_void;
    fn phoka_vaapi_decode(d: *mut c_void, data: *const u8, size: c_int, id: i64, out: *mut Picture) -> c_int;
    fn phoka_vaapi_close(d: *mut c_void);
}

pub struct Decoder(*mut c_void);

impl Decoder {
    pub fn new() -> Result<Self, String> {
        let mut error = 0;
        // SAFETY: the pointer is only used through this type and freed once in drop.
        let d = unsafe { phoka_vaapi_open(&mut error) };
        if d.is_null() { Err(format!("VA-API error {error}")) } else { Ok(Self(d)) }
    }

    pub fn decode(&mut self, data: &[u8], id: u64) -> Result<Option<(I420, u64)>, String> {
        let mut p = Picture { y: std::ptr::null(), uv: std::ptr::null(), pitch: 0, uv_pitch: 0, w: 0, h: 0, id: 0 };
        // SAFETY: data outlives the call, which copies it.
        match unsafe { phoka_vaapi_decode(self.0, data.as_ptr(), data.len() as c_int, id as i64, &mut p) } {
            0 => Ok(None),
            1 => {
                let (w, h, pitch) = (p.w as usize & !1, p.h as usize & !1, p.pitch as usize);
                if p.pitch != p.uv_pitch || pitch < w || w == 0 || h == 0 {
                    return Err("unexpected picture layout".into());
                }
                // SAFETY: FFmpeg's NV12 frame holds h rows of luma and h / 2 of chroma, valid until the next call.
                let (y, uv) = unsafe { (std::slice::from_raw_parts(p.y, pitch * h), std::slice::from_raw_parts(p.uv, pitch * h / 2)) };
                Ok(Some((I420::from_nv12(w, h, y, uv, pitch), p.id as u64)))
            }
            e => Err(format!("VA-API error {e}")),
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { phoka_vaapi_close(self.0) }
    }
}
