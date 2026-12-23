//! Windows scans for other networks in the background, which stalls Wi-Fi for 50 to 200 ms each time.
//! Turning that off is per program and ends when the handle closes.

use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::core::BOOL;

pub struct LowLatency(HANDLE);

impl LowLatency {
    pub fn enable() -> Self {
        let mut handle = HANDLE::default();
        unsafe {
            if WlanOpenHandle(2, None, &mut 0, &mut handle) != 0 {
                return Self(HANDLE::default()); // no Wi-Fi in this PC
            }
            let mut list = std::ptr::null_mut();
            if WlanEnumInterfaces(handle, None, &mut list) == 0 {
                let count = (*list).dwNumberOfItems as usize;
                for i in std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), count) {
                    let (on, off) = (BOOL(1), BOOL(0));
                    let size = size_of::<BOOL>() as u32;
                    WlanSetInterface(handle, &i.InterfaceGuid, wlan_intf_opcode_media_streaming_mode, size, (&raw const on).cast(), None);
                    WlanSetInterface(handle, &i.InterfaceGuid, wlan_intf_opcode_background_scan_enabled, size, (&raw const off).cast(), None);
                }
                WlanFreeMemory(list.cast());
            }
        }
        Self(handle)
    }
}

impl Drop for LowLatency {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { WlanCloseHandle(self.0, None) };
        }
    }
}
