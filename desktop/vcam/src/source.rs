use crate::stream::Stream;
use phoka_frame::CLSID;
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard};
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER, ERROR_SET_NOT_FOUND};
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSCAMERAPROFILE_Legacy, KSIDENTIFIER};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{BOOL, ComObject, GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement, w};

pub fn create() -> Result<IMFActivate> {
    let attributes = attributes()?;
    unsafe {
        attributes.SetUINT32(&MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES, 1)?;
        attributes.SetGUID(&MFT_TRANSFORM_CLSID_Attribute, &GUID::from_u128(CLSID))?;
    }
    Ok(Activate { attributes, source: Mutex::new(None) }.into())
}

pub fn attributes() -> Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, 8)? };
    a.ok_or_else(|| E_POINTER.into())
}

/// What COM creates from our CLSID. Its only job is to hand out the media source.
#[implement(IMFActivate)]
struct Activate {
    attributes: IMFAttributes,
    source: Mutex<Option<IMFMediaSourceEx>>,
}

// SAFETY: holds only Media Foundation objects, which are free-threaded, and mutable state is behind a Mutex.
unsafe impl Send for Activate {}
unsafe impl Sync for Activate {}

impl IMFActivate_Impl for Activate_Impl {
    fn ActivateObject(&self, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
        let mut source = self.source.lock().unwrap();
        // A source cannot be restarted after Shutdown, so a reopened camera needs a new one.
        if source.as_ref().is_none_or(|s| unsafe { s.GetCharacteristics() }.is_err()) {
            *source = Some(Source::create(&self.attributes)?);
        }
        unsafe { source.as_ref().unwrap().query(iid, object).ok() }
    }

    fn ShutdownObject(&self) -> Result<()> {
        Ok(())
    }

    fn DetachObject(&self) -> Result<()> {
        *self.source.lock().unwrap() = None;
        Ok(())
    }
}

/// Forward the attribute store to the system implementation.
impl IMFAttributes_Impl for Activate_Impl {
    fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.attributes.GetItem(k, Some(v)) }
    }
    fn GetItemType(&self, k: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        unsafe { self.attributes.GetItemType(k) }
    }
    fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<BOOL> {
        unsafe { self.attributes.CompareItem(k, v) }
    }
    fn Compare(&self, theirs: Ref<IMFAttributes>, how: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        unsafe { self.attributes.Compare(theirs.as_ref(), how) }
    }
    fn GetUINT32(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attributes.GetUINT32(k) }
    }
    fn GetUINT64(&self, k: *const GUID) -> Result<u64> {
        unsafe { self.attributes.GetUINT64(k) }
    }
    fn GetDouble(&self, k: *const GUID) -> Result<f64> {
        unsafe { self.attributes.GetDouble(k) }
    }
    fn GetGUID(&self, k: *const GUID) -> Result<GUID> {
        unsafe { self.attributes.GetGUID(k) }
    }
    fn GetStringLength(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attributes.GetStringLength(k) }
    }
    fn GetString(&self, k: *const GUID, value: PWSTR, size: u32, length: *mut u32) -> Result<()> {
        unsafe { (Interface::vtable(&self.attributes).GetString)(self.attributes.as_raw(), k, value, size, length).ok() }
    }
    fn GetAllocatedString(&self, k: *const GUID, value: *mut PWSTR, length: *mut u32) -> Result<()> {
        unsafe { self.attributes.GetAllocatedString(k, value, length) }
    }
    fn GetBlobSize(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attributes.GetBlobSize(k) }
    }
    fn GetBlob(&self, k: *const GUID, buf: *mut u8, size: u32, length: *mut u32) -> Result<()> {
        unsafe { (Interface::vtable(&self.attributes).GetBlob)(self.attributes.as_raw(), k, buf, size, length).ok() }
    }
    fn GetAllocatedBlob(&self, k: *const GUID, buf: *mut *mut u8, size: *mut u32) -> Result<()> {
        unsafe { self.attributes.GetAllocatedBlob(k, buf, size) }
    }
    fn GetUnknown(&self, k: *const GUID, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
        unsafe { (Interface::vtable(&self.attributes).GetUnknown)(self.attributes.as_raw(), k, iid, object).ok() }
    }
    fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<()> {
        unsafe { self.attributes.SetItem(k, v) }
    }
    fn DeleteItem(&self, k: *const GUID) -> Result<()> {
        unsafe { self.attributes.DeleteItem(k) }
    }
    fn DeleteAllItems(&self) -> Result<()> {
        unsafe { self.attributes.DeleteAllItems() }
    }
    fn SetUINT32(&self, k: *const GUID, v: u32) -> Result<()> {
        unsafe { self.attributes.SetUINT32(k, v) }
    }
    fn SetUINT64(&self, k: *const GUID, v: u64) -> Result<()> {
        unsafe { self.attributes.SetUINT64(k, v) }
    }
    fn SetDouble(&self, k: *const GUID, v: f64) -> Result<()> {
        unsafe { self.attributes.SetDouble(k, v) }
    }
    fn SetGUID(&self, k: *const GUID, v: *const GUID) -> Result<()> {
        unsafe { self.attributes.SetGUID(k, v) }
    }
    fn SetString(&self, k: *const GUID, v: &PCWSTR) -> Result<()> {
        unsafe { self.attributes.SetString(k, *v) }
    }
    fn SetBlob(&self, k: *const GUID, buf: *const u8, size: u32) -> Result<()> {
        unsafe { (Interface::vtable(&self.attributes).SetBlob)(self.attributes.as_raw(), k, buf, size).ok() }
    }
    fn SetUnknown(&self, k: *const GUID, v: Ref<IUnknown>) -> Result<()> {
        unsafe { self.attributes.SetUnknown(k, v.as_ref()) }
    }
    fn LockStore(&self) -> Result<()> {
        unsafe { self.attributes.LockStore() }
    }
    fn UnlockStore(&self) -> Result<()> {
        unsafe { self.attributes.UnlockStore() }
    }
    fn GetCount(&self) -> Result<u32> {
        unsafe { self.attributes.GetCount() }
    }
    fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.attributes.GetItemByIndex(i, k, Some(v)) }
    }
    fn CopyAllItems(&self, to: Ref<IMFAttributes>) -> Result<()> {
        unsafe { self.attributes.CopyAllItems(to.as_ref()) }
    }
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl, IMFSampleAllocatorControl)]
struct Source {
    attributes: IMFAttributes,
    /// None once shut down.
    live: Mutex<Option<Live>>,
}

#[derive(Clone)]
struct Live {
    queue: IMFMediaEventQueue,
    descriptor: IMFPresentationDescriptor,
    stream: ComObject<Stream>,
    /// Currently streaming.
    selected: bool,
}

// SAFETY: holds only Media Foundation objects, which are free-threaded, and mutable state is behind a Mutex.
unsafe impl Send for Source {}
unsafe impl Sync for Source {}

impl Source {
    fn create(inherited: &IMFAttributes) -> Result<IMFMediaSourceEx> {
        unsafe {
            let attributes = attributes()?;
            inherited.CopyAllItems(&attributes)?;
            // The legacy profile is what apps that know nothing of profiles see, so it lists every format.
            let profile = MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, PCWSTR::null())?;
            profile.AddProfileFilter(0, w!("((RES==;FRT<=60,1;SUT==))"))?;
            let profiles = MFCreateSensorProfileCollection()?;
            profiles.AddProfile(&profile)?;
            attributes.SetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION, &profiles)?;

            let stream = ComObject::new(Stream::new()?);
            let descriptor = MFCreatePresentationDescriptor(Some(&[Some(stream.descriptor.clone())]))?;
            descriptor.SelectStream(0)?;
            let live = Live { queue: MFCreateEventQueue()?, descriptor, stream: stream.clone(), selected: false };
            let source: IMFMediaSourceEx = Source { attributes, live: Mutex::new(Some(live)) }.into();
            stream.set_source(Some(source.cast()?));
            Ok(source)
        }
    }

    fn live(&self) -> MutexGuard<'_, Option<Live>> {
        self.live.lock().unwrap()
    }

    /// Clone out of the lock, so no Media Foundation call runs while it is held.
    fn get(&self) -> Result<Live> {
        self.live().clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
}

impl IMFMediaEventGenerator_Impl for Source_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.get()?.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.get()?.queue.BeginGetEvent(callback.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.get()?.queue.EndGetEvent(result.as_ref()) }
    }
    fn QueueEvent(&self, kind: u32, extended: *const GUID, status: HRESULT, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.get()?.queue.QueueEventParamVar(kind, extended, status, value) }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        self.get()?;
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        unsafe { self.get()?.descriptor.Clone() }
    }

    fn Start(&self, wanted: Ref<IMFPresentationDescriptor>, format: *const GUID, _position: *const PROPVARIANT) -> Result<()> {
        unsafe {
            if !format.is_null() && *format != GUID::zeroed() {
                return Err(E_INVALIDARG.into());
            }
            let wanted = wanted.ok()?;
            let live = self.get()?;
            if wanted.GetStreamDescriptorCount()? != 1 {
                return Err(E_INVALIDARG.into());
            }
            let (mut select, mut stream) = (BOOL(0), None);
            wanted.GetStreamDescriptorByIndex(0, &mut select, &mut stream)?;
            if select.as_bool() {
                let kind = stream.ok_or(E_INVALIDARG)?.GetMediaTypeHandler()?.GetCurrentMediaType()?;
                let event = if live.selected { MEUpdatedStream } else { MENewStream };
                // Running before it is announced: the reader may request a sample straight from the event.
                live.stream.start(&kind)?;
                live.queue.QueueEventParamUnk(event.0 as u32, &GUID::zeroed(), HRESULT(0), &live.stream.to_interface::<IUnknown>())?;
            } else if live.selected {
                live.stream.stop()?;
            }
            if let Some(l) = &mut *self.live() {
                l.selected = select.as_bool();
            }
            live.queue.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), HRESULT(0), &PROPVARIANT::from(MFGetSystemTime()))
        }
    }

    fn Stop(&self) -> Result<()> {
        unsafe {
            let live = self.get()?;
            if live.selected {
                live.stream.stop()?;
                if let Some(l) = &mut *self.live() {
                    l.selected = false;
                }
            }
            live.queue.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), HRESULT(0), &PROPVARIANT::from(MFGetSystemTime()))
        }
    }

    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }

    fn Shutdown(&self) -> Result<()> {
        let live = self.live().take().ok_or(MF_E_SHUTDOWN)?;
        live.stream.shutdown();
        unsafe { live.queue.Shutdown() }
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        self.get()?;
        Ok(self.attributes.clone())
    }
    fn GetStreamAttributes(&self, stream: u32) -> Result<IMFAttributes> {
        if stream == 0 { Ok(self.get()?.stream.attributes.clone()) } else { Err(MF_E_INVALIDSTREAMNUMBER.into()) }
    }
    /// Accepted but unused: frames come from the CPU, so samples stay in system memory.
    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
}

impl IMFSampleAllocatorControl_Impl for Source_Impl {
    fn SetDefaultAllocator(&self, stream: u32, allocator: Ref<IUnknown>) -> Result<()> {
        if stream != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        self.get()?.stream.set_allocator(allocator.ok()?.cast()?);
        Ok(())
    }
    fn GetAllocatorUsage(&self, stream: u32, input: *mut u32, usage: *mut MFSampleAllocatorUsage) -> Result<()> {
        if input.is_null() || usage.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *input = stream;
            *usage = MFSampleAllocatorUsage_UsesProvidedAllocator;
        }
        Ok(())
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _service: *const GUID, _iid: *const GUID, _object: *mut *mut c_void) -> Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

/// No hardware-style properties here: everything is controlled from the Phoka app.
impl IKsControl_Impl for Source_Impl {
    fn KsProperty(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.to_hresult().into())
    }
    fn KsMethod(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.to_hresult().into())
    }
    fn KsEvent(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.to_hresult().into())
    }
}
