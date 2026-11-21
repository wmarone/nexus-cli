//! Windows HID transport: talks to the NEXUS through the HID class driver
//! (no driver replacement needed).

use std::ptr::{null, null_mut};

use nexus_rs::device::{FEATURE_REPORT_BYTES, Nexus, ReadFeature, Transport};
use nexus_rs::protocol::{CORSAIR_VID, IMAGE_PACKET_BYTES, NEXUS_PID};
use nexus_rs::touch::TOUCH_PACKET_BYTES;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::*;
use windows_sys::Win32::System::Threading::*;

use crate::error::PlatformError;

pub struct HidTransport {
    handle: HANDLE,
    event: HANDLE,
}

impl Drop for HidTransport {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.event);
            CloseHandle(self.handle);
        }
    }
}

fn last_error(op: &'static str) -> PlatformError {
    let code = unsafe { GetLastError() };
    if code == ERROR_ACCESS_DENIED {
        PlatformError::AccessDenied
    } else {
        PlatformError::Io { op, code }
    }
}

pub fn open() -> Result<nexus_rs::device::Nexus<HidTransport>, PlatformError> {
    Ok(Nexus::new(HidTransport::open()?))
}

impl HidTransport {
    pub fn open() -> Result<Self, PlatformError> {
        let mut saw_denied = false;
        unsafe {
            let mut guid = std::mem::zeroed();
            HidD_GetHidGuid(&mut guid);
            let set = SetupDiGetClassDevsW(&guid, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
            if set as isize == -1 {
                return Err(last_error("SetupDiGetClassDevs"));
            }
            let mut found = None;
            let mut index = 0;
            loop {
                let mut ifd: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                ifd.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if SetupDiEnumDeviceInterfaces(set, null(), &guid, index, &mut ifd) == 0 {
                    break;
                }
                index += 1;

                let mut need = 0u32;
                SetupDiGetDeviceInterfaceDetailW(set, &ifd, null_mut(), 0, &mut need, null_mut());
                if need == 0 {
                    continue;
                }
                // u64 backing store keeps the detail struct aligned.
                let mut buf = vec![0u64; (need as usize).div_ceil(8)];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &ifd, detail, need, null_mut(), null_mut()) == 0 {
                    continue;
                }
                let path = (*detail).DevicePath.as_ptr();

                // Cheap pre-filter on the path ("...#vid_1b1c&pid_1b8e&mi_00#...").
                let mut len = 0;
                while *path.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(path, len)).to_lowercase();
                if !s.contains(&format!("vid_{CORSAIR_VID:04x}&pid_{NEXUS_PID:04x}")) {
                    continue;
                }

                let h = CreateFileW(
                    path,
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    null_mut(),
                );
                if h == INVALID_HANDLE_VALUE {
                    saw_denied |= GetLastError() == ERROR_ACCESS_DENIED;
                    continue;
                }
                if Self::is_display_interface(h) {
                    found = Some(h);
                    break;
                }
                CloseHandle(h);
            }
            SetupDiDestroyDeviceInfoList(set);

            let handle = match found {
                Some(h) => h,
                None if saw_denied => return Err(PlatformError::AccessDenied),
                None => return Err(PlatformError::DeviceNotFound),
            };
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                let e = last_error("CreateEvent");
                CloseHandle(handle);
                return Err(e);
            }
            Ok(Self { handle, event })
        }
    }

    /// Interface 0 has 512-byte input and 1024-byte output reports.
    unsafe fn is_display_interface(h: HANDLE) -> bool {
        unsafe {
            let mut pp = 0isize;
            if !HidD_GetPreparsedData(h, &mut pp) {
                return false;
            }
            let mut caps: HIDP_CAPS = std::mem::zeroed();
            let ok = HidP_GetCaps(pp, &mut caps) == HIDP_STATUS_SUCCESS;
            HidD_FreePreparsedData(pp);
            ok && caps.InputReportByteLength as usize == TOUCH_PACKET_BYTES
                && caps.OutputReportByteLength as usize == IMAGE_PACKET_BYTES
        }
    }

    /// Wait for a pending overlapped op. `Ok(None)` on timeout (op cancelled).
    unsafe fn finish(
        &self,
        ov: &mut OVERLAPPED,
        started: bool,
        timeout_ms: u32,
        op: &'static str,
    ) -> Result<Option<u32>, PlatformError> {
        unsafe {
            if !started {
                if GetLastError() != ERROR_IO_PENDING {
                    return Err(last_error(op));
                }
                if WaitForSingleObject(self.event, timeout_ms) == WAIT_TIMEOUT {
                    CancelIoEx(self.handle, ov);
                    let mut n = 0;
                    GetOverlappedResult(self.handle, ov, &mut n, 1);
                    return Ok(None);
                }
            }
            let mut n = 0;
            if GetOverlappedResult(self.handle, ov, &mut n, 0) == 0 {
                return Err(last_error(op));
            }
            Ok(Some(n))
        }
    }

    fn new_overlapped(&self) -> OVERLAPPED {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.event;
        unsafe { ResetEvent(self.event) };
        ov
    }
}

impl Transport for HidTransport {
    type Error = PlatformError;

    fn write_image(&mut self, pkt: &[u8; IMAGE_PACKET_BYTES], timeout_ms: u32) -> Result<(), PlatformError> {
        let mut ov = self.new_overlapped();
        unsafe {
            let started = WriteFile(self.handle, pkt.as_ptr(), pkt.len() as u32, null_mut(), &mut ov) != 0;
            match self.finish(&mut ov, started, timeout_ms, "WriteFile")? {
                Some(_) => Ok(()),
                None => Err(PlatformError::Timeout("WriteFile")),
            }
        }
    }

    fn read_touch(&mut self, buf: &mut [u8; TOUCH_PACKET_BYTES], timeout_ms: u32) -> Result<Option<usize>, PlatformError> {
        let mut ov = self.new_overlapped();
        unsafe {
            let started = ReadFile(self.handle, buf.as_mut_ptr(), buf.len() as u32, null_mut(), &mut ov) != 0;
            Ok(self.finish(&mut ov, started, timeout_ms, "ReadFile")?.map(|n| n as usize))
        }
    }

    fn set_feature(&mut self, report: &[u8; FEATURE_REPORT_BYTES], _timeout_ms: u32) -> Result<(), PlatformError> {
        let ok = unsafe { HidD_SetFeature(self.handle, report.as_ptr() as *const _, report.len() as u32) };
        if !ok { Err(last_error("HidD_SetFeature")) } else { Ok(()) }
    }
}

impl ReadFeature for HidTransport {
    fn get_feature(&mut self, id: u8, buf: &mut [u8; FEATURE_REPORT_BYTES], _timeout_ms: u32) -> Result<usize, PlatformError> {
        buf.fill(0);
        buf[0] = id;
        let ok = unsafe { HidD_GetFeature(self.handle, buf.as_mut_ptr() as *mut _, buf.len() as u32) };
        if !ok { Err(last_error("HidD_GetFeature")) } else { Ok(buf.len()) }
    }
}
