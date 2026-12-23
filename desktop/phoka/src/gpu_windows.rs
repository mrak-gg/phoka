//! Decoding on any graphics card through Windows' own H.264 decoder and Direct3D 11.

use phoka_frame::I420;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{Interface, Result};

pub struct Decoder {
    transform: IMFTransform,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Where pictures are copied so the CPU can read them.
    staging: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    size: (usize, usize),
}

impl Decoder {
    pub fn new() -> std::result::Result<Self, String> {
        // SAFETY: plain COM calls; everything stays on the calling thread.
        unsafe { Self::open() }.map_err(|e| e.to_string())
    }

    unsafe fn open() -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            // Never shut down again: the virtual camera needs it for as long as Phoka runs.
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let (mut device, mut context) = (None, None);
            let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
            let (device, context): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), context.unwrap());
            // The decoder uses the device from its own threads.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.unwrap();
            manager.ResetDevice(&device, token)?;

            let transform: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            // One picture out for each one in. Without it several are held back.
            transform.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            transform.SetInputType(0, &input, 0)?;
            let mut this = Self { transform, device, context, staging: None, size: (0, 0) };
            this.pick_output()?;
            this.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            Ok(this)
        }
    }

    /// Needed again whenever the video's size changes.
    unsafe fn pick_output(&mut self) -> Result<()> {
        unsafe {
            for i in 0.. {
                let kind = self.transform.GetOutputAvailableType(0, i)?;
                if kind.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.transform.SetOutputType(0, &kind, 0)?;
                // The decoded picture is padded (1088 lines for 1080), the aperture is the real part.
                let mut area = [0u8; size_of::<MFVideoArea>()];
                self.size = if kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok() {
                    let area: MFVideoArea = std::ptr::read_unaligned(area.as_ptr().cast());
                    (area.Area.cx as usize, area.Area.cy as usize)
                } else {
                    let size = kind.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    ((size >> 32) as usize, size as u32 as usize)
                };
                break;
            }
            Ok(())
        }
    }

    pub fn decode(&mut self, data: &[u8], id: u64) -> std::result::Result<Option<(I420, u64)>, String> {
        // SAFETY: see the called functions.
        unsafe {
            self.push(data, id).map_err(|e| e.to_string())?;
            let mut newest = None;
            while let Some(sample) = self.pull().map_err(|e| e.to_string())? {
                newest = Some(sample);
            }
            let Some(sample) = newest else { return Ok(None) };
            let id = sample.GetSampleTime().map_err(|e| e.to_string())? as u64;
            Ok(Some((self.read(&sample)?, id)))
        }
    }

    unsafe fn push(&self, data: &[u8], id: u64) -> Result<()> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut to = std::ptr::null_mut();
            buffer.Lock(&mut to, None, None)?;
            // The buffer was made with exactly this length.
            std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(id as i64)?;
            self.transform.ProcessInput(0, &sample, 0)
        }
    }

    unsafe fn pull(&mut self) -> Result<Option<IMFSample>> {
        unsafe {
            loop {
                let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
                // With Direct3D the decoder brings its own samples. Without, this call fails and the CPU decoder takes over.
                let result = self.transform.ProcessOutput(0, &mut out, &mut 0);
                let [out] = out;
                let sample = ManuallyDrop::into_inner(out.pSample);
                drop(ManuallyDrop::into_inner(out.pEvents));
                match result {
                    Ok(()) => return Ok(sample),
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.pick_output()?,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    unsafe fn read(&mut self, sample: &IMFSample) -> std::result::Result<I420, String> {
        unsafe {
            let fail = |e: windows::core::Error| e.to_string();
            let buffer = sample.GetBufferByIndex(0).map_err(fail)?;
            let buffer: IMFDXGIBuffer = buffer.cast().map_err(|_| "this video is not decoded by the graphics card")?;
            let mut texture = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut texture).map_err(fail)?;
            let texture = ID3D11Texture2D::from_raw(texture);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let (w, h) = (self.size.0 & !1, self.size.1 & !1);
            if desc.Format != DXGI_FORMAT_NV12 || w == 0 || h == 0 || w > desc.Width as usize || h > desc.Height as usize {
                return Err("unexpected picture layout".into());
            }
            if self.staging.as_ref().is_none_or(|(_, d)| (d.Width, d.Height) != (desc.Width, desc.Height)) {
                let copy = D3D11_TEXTURE2D_DESC {
                    MipLevels: 1,
                    ArraySize: 1,
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..desc
                };
                let mut made = None;
                self.device.CreateTexture2D(&copy, None, Some(&mut made)).map_err(fail)?;
                self.staging = Some((made.unwrap(), copy));
            }
            let staging = &self.staging.as_ref().unwrap().0;
            self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, buffer.GetSubresourceIndex().map_err(fail)?, None);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).map_err(fail)?;
            // NV12: Height rows of luma, then half as many of chroma, all RowPitch apart.
            let (pitch, luma) = (map.RowPitch as usize, map.RowPitch as usize * desc.Height as usize);
            let all = std::slice::from_raw_parts(map.pData as *const u8, luma + pitch * (h / 2));
            let frame = I420::from_nv12(w, h, &all[..pitch * h], &all[luma..], pitch);
            self.context.Unmap(staging, 0);
            Ok(frame)
        }
    }
}
