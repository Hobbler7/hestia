//! Sony controllers as Windows HID devices: finding them, overlapped reads
//! of their input reports and writes of output reports. Windows keeps HID
//! game controllers shared (unlike keyboards and mice), so they open while
//! XInput, DirectInput and other programs use them too.

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW,
    CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid,
    HidD_GetPreparsedData, HidD_GetProductString, HidP_GetCaps,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows_sys::core::GUID;

use super::sony::Model;

/// Generic desktop page, game pad usage: the controller's input collection.
const USAGE_PAGE_GENERIC: u16 = 0x01;
const USAGE_GAMEPAD: u16 = 0x05;
/// A rumble write that takes longer than this is abandoned.
const WRITE_TIMEOUT_MS: u32 = 100;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Every present HID interface's device path.
pub(super) fn interfaces() -> Vec<String> {
    let mut guid = GUID::from_u128(0);
    // SAFETY: writes one GUID.
    unsafe { HidD_GetHidGuid(&mut guid) };
    // A device can arrive between the size query and the list.
    for _ in 0..4 {
        let mut len = 0u32;
        // SAFETY: `len` receives the list's length in characters.
        let status = unsafe {
            CM_Get_Device_Interface_List_SizeW(&mut len, &guid, null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT)
        };
        if status != CR_SUCCESS {
            return Vec::new();
        }
        let mut list = vec![0u16; len as usize];
        // SAFETY: `list` holds `len` characters.
        let status = unsafe {
            CM_Get_Device_Interface_ListW(
                &guid,
                null(),
                list.as_mut_ptr(),
                len,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        match status {
            CR_SUCCESS => {
                return list
                    .split(|&c| c == 0)
                    .filter(|path| !path.is_empty())
                    .map(String::from_utf16_lossy)
                    .collect();
            }
            CR_BUFFER_SMALL => continue,
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

struct Handle(HANDLE);

impl Handle {
    fn open(path: &[u16], access: u32, flags: u32) -> io::Result<Self> {
        // SAFETY: `path` is NUL-terminated; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                flags,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and owned.
        unsafe { CloseHandle(self.0) };
    }
}

/// What the device says it is, read without opening it for I/O.
pub(super) struct Info {
    pub model: Model,
    pub vendor: u16,
    pub product: u16,
    pub product_string: String,
    pub input_len: usize,
    pub output_len: usize,
}

impl Info {
    /// Bluetooth pads declare reports longer than the USB ones' 64 bytes.
    pub fn bluetooth(&self) -> bool {
        self.input_len > 64
    }
}

/// `None` if `path` isn't a supported Sony controller's gamepad interface.
fn identify(path: &[u16]) -> Option<Info> {
    // Zero access: enough for the HID queries, and allowed on keyboards
    // and mice, which the system keeps for itself.
    let handle = Handle::open(path, 0, 0).ok()?;
    let mut attributes = HIDD_ATTRIBUTES {
        Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    // SAFETY: writes one HIDD_ATTRIBUTES with its size set.
    if !unsafe { HidD_GetAttributes(handle.0, &mut attributes) } {
        return None;
    }
    let model = Model::from_ids(attributes.VendorID, attributes.ProductID)?;
    let mut preparsed = 0;
    // SAFETY: the preparsed data is freed below.
    if !unsafe { HidD_GetPreparsedData(handle.0, &mut preparsed) } {
        return None;
    }
    // SAFETY: HIDP_CAPS is plain old data, filled by HidP_GetCaps.
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    // SAFETY: `preparsed` came from HidD_GetPreparsedData.
    let status = unsafe { HidP_GetCaps(preparsed, &mut caps) };
    // SAFETY: as above, freed once.
    unsafe { HidD_FreePreparsedData(preparsed) };
    if status != HIDP_STATUS_SUCCESS || (caps.UsagePage, caps.Usage) != (USAGE_PAGE_GENERIC, USAGE_GAMEPAD) {
        return None;
    }
    let mut name = [0u16; 127];
    // SAFETY: the buffer's length is given in bytes.
    let product_string =
        if unsafe { HidD_GetProductString(handle.0, name.as_mut_ptr().cast(), (name.len() * 2) as u32) } {
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            String::from_utf16_lossy(&name[..end])
        } else {
            String::new()
        };
    Some(Info {
        model,
        vendor: attributes.VendorID,
        product: attributes.ProductID,
        product_string,
        input_len: usize::from(caps.InputReportByteLength),
        output_len: usize::from(caps.OutputReportByteLength),
    })
}

/// One overlapped operation's state; boxed, so the kernel's pointer to it
/// stays valid while the device moves.
struct Io {
    overlapped: OVERLAPPED,
    event: HANDLE,
}

impl Io {
    fn new(signalled: bool) -> io::Result<Box<Self>> {
        // SAFETY: an unnamed manual-reset event.
        let event = unsafe { CreateEventW(null(), 1, i32::from(signalled), null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Box::new(Self {
            // SAFETY: OVERLAPPED is plain old data; zero is its idle state.
            overlapped: unsafe { std::mem::zeroed() },
            event,
        }))
    }

    /// Ready for the next operation.
    fn reset(&mut self) -> *mut OVERLAPPED {
        // SAFETY: the event is open and owned.
        unsafe { ResetEvent(self.event) };
        // SAFETY: as above, then point it at the event.
        self.overlapped = unsafe { std::mem::zeroed() };
        self.overlapped.hEvent = self.event;
        &mut self.overlapped
    }
}

impl Drop for Io {
    fn drop(&mut self) {
        // SAFETY: the event is open and owned.
        unsafe { CloseHandle(self.event) };
    }
}

pub(super) enum Read<'a> {
    /// An input report, its id first.
    Report(&'a [u8]),
    /// None yet; the read event fires when one arrives.
    Pending,
    /// The device went away (or failed) with this Windows error.
    Gone(u32),
}

/// An open Sony controller.
pub(super) struct Device {
    read: Box<Io>,
    write: Box<Io>,
    handle: Handle,
    buf: Vec<u8>,
    pending: bool,
    pub writable: bool,
}

impl Device {
    /// Opens `path` if it is a supported Sony controller: `Ok(None)` for
    /// any other device, an error if one can't be opened (another program
    /// may hold it exclusively, as DS4Windows' hiding does).
    pub fn open(path: &str) -> io::Result<Option<(Self, Info)>> {
        let path = wide(path);
        let Some(info) = identify(&path) else {
            return Ok(None);
        };
        let (handle, writable) = match Handle::open(&path, GENERIC_READ | GENERIC_WRITE, FILE_FLAG_OVERLAPPED) {
            Ok(handle) => (handle, true),
            Err(_) => (Handle::open(&path, GENERIC_READ, FILE_FLAG_OVERLAPPED)?, false),
        };
        let device = Self {
            // Signalled, so the first wait services the device at once.
            read: Io::new(true)?,
            write: Io::new(false)?,
            handle,
            buf: vec![0; info.input_len.max(64)],
            pending: false,
            writable,
        };
        Ok(Some((device, info)))
    }

    /// Fires when a read completes (or when none is pending yet).
    pub fn event(&self) -> HANDLE {
        self.read.event
    }

    /// The next queued input report, starting a read if none is pending.
    pub fn read(&mut self) -> Read<'_> {
        if !self.pending {
            let overlapped = self.read.reset();
            // SAFETY: the buffer and the boxed OVERLAPPED outlive the read:
            // `Drop` cancels and waits for a pending one.
            let ok = unsafe {
                ReadFile(
                    self.handle.0,
                    self.buf.as_mut_ptr(),
                    self.buf.len() as u32,
                    null_mut(),
                    overlapped,
                )
            };
            if ok == 0 {
                // SAFETY: reads the calling thread's last error.
                let error = unsafe { GetLastError() };
                if error != ERROR_IO_PENDING {
                    return Read::Gone(error);
                }
            }
            self.pending = true;
        }
        let mut n = 0u32;
        // SAFETY: the OVERLAPPED belongs to the read started above.
        if unsafe { GetOverlappedResult(self.handle.0, &self.read.overlapped, &mut n, 0) } == 0 {
            // SAFETY: reads the calling thread's last error.
            let error = unsafe { GetLastError() };
            if error == ERROR_IO_INCOMPLETE {
                return Read::Pending;
            }
            self.pending = false;
            return Read::Gone(error);
        }
        self.pending = false;
        Read::Report(&self.buf[..(n as usize).min(self.buf.len())])
    }

    /// Sends an output report (report id first, the device's full output
    /// report length). False if it failed or timed out.
    pub fn write(&mut self, report: &[u8]) -> bool {
        if !self.writable {
            return false;
        }
        let overlapped = self.write.reset();
        // SAFETY: `report` and the boxed OVERLAPPED outlive the write: it
        // completes, or is cancelled and waited for, before returning.
        let ok = unsafe {
            WriteFile(
                self.handle.0,
                report.as_ptr(),
                report.len() as u32,
                null_mut(),
                overlapped,
            )
        };
        // SAFETY: reads the calling thread's last error.
        if ok == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return false;
        }
        let mut n = 0u32;
        // SAFETY: the event belongs to this write.
        if unsafe { WaitForSingleObject(self.write.event, WRITE_TIMEOUT_MS) } != WAIT_OBJECT_0 {
            // SAFETY: cancels this write, then waits until it has stopped
            // using `report`.
            unsafe {
                CancelIoEx(self.handle.0, &self.write.overlapped);
                GetOverlappedResult(self.handle.0, &self.write.overlapped, &mut n, 1);
            }
            return false;
        }
        // SAFETY: the write has completed.
        unsafe { GetOverlappedResult(self.handle.0, &self.write.overlapped, &mut n, 0) != 0 }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if self.pending {
            let mut n = 0u32;
            // SAFETY: cancels the pending read and waits until the kernel
            // is done with the buffer and the OVERLAPPED.
            unsafe {
                CancelIoEx(self.handle.0, &self.read.overlapped);
                GetOverlappedResult(self.handle.0, &self.read.overlapped, &mut n, 1);
            }
        }
    }
}
