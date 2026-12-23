use crate::source::attributes;
use phoka_frame::{I420, PIPE, fit};
use std::collections::VecDeque;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Media::KernelStreaming::PINNAME_VIDEO_CAPTURE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

/// First entry is what apps get when they do not ask for anything.
const FORMATS: [(u32, u32, u32); 7] = [
    (1920, 1080, 30),
    (1920, 1080, 60),
    (1280, 720, 30),
    (1280, 720, 60),
    (640, 480, 30),
    (640, 360, 30),
    (3840, 2160, 30),
];

#[implement(IMFMediaStream2)]
pub struct Stream {
    pub attributes: IMFAttributes,
    pub descriptor: IMFStreamDescriptor,
    shared: Arc<Shared>,
}

// SAFETY: as for Shared below.
unsafe impl Send for Stream {}
unsafe impl Sync for Stream {}

struct Shared(Mutex<State>);

// SAFETY: every COM object in here is a Media Foundation object, which are free-threaded.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

struct State {
    /// None once shut down.
    queue: Option<IMFMediaEventQueue>,
    source: Option<IMFMediaSource>,
    allocator: Option<IMFVideoSampleAllocator>,
    phase: MF_STREAM_STATE,
    format: (u32, u32, u32),
    /// One entry per frame the reader is waiting for, holding its token.
    requests: VecDeque<Option<IUnknown>>,
    /// Newest frame (and its fill flag) that no request has taken yet.
    pending: Option<(I420, bool)>,
    /// Bumped on every start and stop, which ends older worker threads.
    run: u64,
}

fn media_type((w, h, fps): (u32, u32, u32)) -> Result<IMFMediaType> {
    let pair = |a: u32, b: u32| (a as u64) << 32 | b as u64;
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        t.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w)?;
        t.SetUINT32(&MF_MT_SAMPLE_SIZE, w * h * 3 / 2)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, (w as u64 * h as u64 * 12 * fps as u64).min(u32::MAX as u64) as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

impl Stream {
    pub fn new() -> Result<Self> {
        unsafe {
            let attributes = attributes()?;
            attributes.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
            attributes.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
            attributes.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
            attributes.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;
            let types = FORMATS.into_iter().map(|f| media_type(f).map(Some)).collect::<Result<Vec<_>>>()?;
            let descriptor = MFCreateStreamDescriptor(0, &types)?;
            descriptor.GetMediaTypeHandler()?.SetCurrentMediaType(types[0].as_ref())?;
            let state = State {
                queue: Some(MFCreateEventQueue()?),
                source: None,
                allocator: None,
                phase: MF_STREAM_STATE_STOPPED,
                format: FORMATS[0],
                requests: VecDeque::new(),
                pending: None,
                run: 0,
            };
            Ok(Self { attributes, descriptor, shared: Arc::new(Shared(Mutex::new(state))) })
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.0.lock().unwrap()
    }

    fn queue(&self) -> Result<IMFMediaEventQueue> {
        self.state().queue.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }

    pub fn set_source(&self, source: Option<IMFMediaSource>) {
        self.state().source = source;
    }

    pub fn set_allocator(&self, allocator: IMFVideoSampleAllocator) {
        self.state().allocator = Some(allocator);
    }

    pub fn start(&self, kind: &IMFMediaType) -> Result<()> {
        unsafe {
            let (size, rate) = (kind.GetUINT64(&MF_MT_FRAME_SIZE)?, kind.GetUINT64(&MF_MT_FRAME_RATE)?);
            let format = ((size >> 32) as u32, size as u32, ((rate >> 32) as u32 / (rate as u32).max(1)).max(1));
            let queue = self.queue()?;
            let run = {
                let mut s = self.state();
                if let Some(a) = &s.allocator {
                    // Restarting with another format needs a clean allocator.
                    let _ = a.UninitializeSampleAllocator();
                    a.InitializeSampleAllocator(10, kind)?;
                }
                s.format = format;
                s.phase = MF_STREAM_STATE_RUNNING;
                s.requests.clear();
                s.pending = None;
                s.run += 1;
                s.run
            };
            queue.QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), HRESULT(0), &PROPVARIANT::default())?;
            let shared = self.shared.clone();
            std::thread::spawn(move || shared.work(run));
            Ok(())
        }
    }

    pub fn stop(&self) -> Result<()> {
        unsafe {
            let queue = self.queue()?;
            {
                let mut s = self.state();
                s.phase = MF_STREAM_STATE_STOPPED;
                s.requests.clear();
                s.run += 1;
                if let Some(a) = &s.allocator {
                    let _ = a.UninitializeSampleAllocator();
                }
            }
            queue.QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), HRESULT(0), &PROPVARIANT::default())
        }
    }

    pub fn shutdown(&self) {
        let queue = {
            let mut s = self.state();
            s.run += 1;
            s.requests.clear();
            s.source = None;
            s.allocator = None;
            s.phase = MF_STREAM_STATE_STOPPED;
            s.queue.take()
        };
        if let Some(q) = queue {
            unsafe {
                let _ = q.Shutdown();
            }
        }
    }
}

impl Shared {
    /// Follows the app's pipe. The app repeats its last frame every 200 ms, so a read never blocks for long.
    fn work(&self, run: u64) {
        let mut pipe: Option<File> = None;
        let mut due = Instant::now();
        loop {
            if pipe.is_none() {
                // Identification level: the app must not be able to act as this service.
                pipe = File::options().read(true).security_qos_flags(SECURITY_IDENTIFICATION.0).open(PIPE).ok();
            }
            let frame = pipe.as_mut().and_then(|p| I420::read_from(p).ok());
            if frame.is_none() {
                // App closed: show black instead of hanging the call.
                pipe = None;
                std::thread::sleep(Duration::from_millis(100));
            }
            {
                let mut s = self.0.lock().unwrap();
                if s.run != run {
                    return;
                }
                // Hold the agreed rate on average. Up to four periods of credit let late frames
                // that arrive in a burst through.
                let period = Duration::from_secs(1) / s.format.2;
                let now = Instant::now();
                if due > now {
                    continue;
                }
                due = due.max(now - period * 4) + period;
                s.pending = Some(frame.unwrap_or_else(|| (I420::black(640, 360), true)));
            }
            self.pump();
        }
    }

    /// Answer one request if there is both a request and a frame for it.
    fn pump(&self) {
        let (run, frame, token) = {
            let mut s = self.0.lock().unwrap();
            if s.requests.is_empty() || s.pending.is_none() {
                return;
            }
            (s.run, s.pending.take().unwrap(), s.requests.pop_front().unwrap())
        };
        if self.deliver(run, &frame.0, frame.1, token.as_ref()).is_err() {
            // Usually every sample is still held by the reader. Keep the request for the next frame.
            let mut s = self.0.lock().unwrap();
            if s.run == run {
                s.requests.push_front(token);
            }
        }
    }

    fn deliver(&self, run: u64, frame: &I420, fill: bool, token: Option<&IUnknown>) -> Result<()> {
        unsafe {
            let (w, h, fps) = self.0.lock().unwrap().format;
            let scaled = fit(frame, w as usize, h as usize, fill);
            let s = self.0.lock().unwrap();
            if s.run != run {
                return Ok(());
            }
            let sample = match &s.allocator {
                Some(a) => a.AllocateSample()?,
                None => {
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&MFCreate2DMediaBuffer(w, h, MFVideoFormat_NV12.data1, false)?)?;
                    sample
                }
            };
            let buffer = sample.GetBufferByIndex(0)?;
            let plane: IMF2DBuffer2 = buffer.cast()?;
            let (mut scan, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0, std::ptr::null_mut(), 0);
            plane.Lock2DSize(MF2DBuffer_LockFlags_Write, &mut scan, &mut pitch, &mut start, &mut len)?;
            let need = pitch.max(0) as usize * h as usize * 3 / 2;
            let room = (len as usize).saturating_sub(scan.offset_from(start).max(0) as usize);
            let fits = pitch >= w as i32 && need <= room;
            if fits {
                scaled.to_nv12(std::slice::from_raw_parts_mut(scan, need), pitch as usize);
            }
            plane.Unlock2D()?;
            if !fits {
                return Err(MF_E_BUFFERTOOSMALL.into());
            }
            if let Ok(len) = plane.GetContiguousLength() {
                let _ = buffer.SetCurrentLength(len);
            }
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(10_000_000 / fps as i64)?;
            if let Some(token) = token {
                sample.SetUnknown(&MFSampleExtension_Token, token)?;
            }
            let queue = s.queue.clone().ok_or(MF_E_SHUTDOWN)?;
            drop(s);
            queue.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), HRESULT(0), &sample)
        }
    }
}

impl IMFMediaEventGenerator_Impl for Stream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.queue()?.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.queue()?.BeginGetEvent(callback.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.queue()?.EndGetEvent(result.as_ref()) }
    }
    fn QueueEvent(&self, kind: u32, extended: *const GUID, status: HRESULT, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.queue()?.QueueEventParamVar(kind, extended, status, value) }
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.state().source.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        self.queue()?;
        Ok(self.descriptor.clone())
    }
    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        let mut s = self.state();
        if s.queue.is_none() {
            return Err(MF_E_SHUTDOWN.into());
        }
        if s.phase != MF_STREAM_STATE_RUNNING {
            return Err(MF_E_INVALIDREQUEST.into());
        }
        s.requests.push_back(token.cloned());
        drop(s);
        self.shared.pump();
        Ok(())
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        let phase = self.state().phase;
        match value {
            _ if value == phase => Ok(()),
            MF_STREAM_STATE_RUNNING if phase == MF_STREAM_STATE_PAUSED => {
                self.state().phase = value;
                Ok(())
            }
            MF_STREAM_STATE_RUNNING => self.start(&unsafe { self.descriptor.GetMediaTypeHandler()?.GetCurrentMediaType()? }),
            MF_STREAM_STATE_STOPPED => self.stop(),
            MF_STREAM_STATE_PAUSED if phase == MF_STREAM_STATE_RUNNING => {
                self.state().phase = value;
                Ok(())
            }
            _ => Err(MF_E_INVALID_STATE_TRANSITION.into()),
        }
    }
    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        Ok(self.state().phase)
    }
}
