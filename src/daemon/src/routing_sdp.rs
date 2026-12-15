//! Temporary Bluetooth PnP Information record, following EarPort's
//! apple_identity.c (EarPort Contributors, GPL-3.0-or-later).
//! WSASetService publishes on the local radio, not to a single paired peer.
use std::io;
use std::mem::{offset_of, size_of, zeroed};
use windows_sys::Win32::{
    Devices::Bluetooth::{BTH_SDP_VERSION, BTH_SET_SERVICE, NS_BTH},
    Foundation::HANDLE,
    Networking::WinSock::*,
    System::Com::BLOB,
};

// SDP Data Element sequence. Attribute IDs and uint16 values are big endian.
const RECORD: [u8; 45] = [
    0x35, 43, 0x09, 0, 1, 0x35, 3, 0x19, 0x12, 0, // PnP Information
    0x09, 2, 0, 0x09, 1, 3, // DID 1.3
    0x09, 2, 1, 0x09, 0, 0x4c, // Bluetooth SIG vendor
    0x09, 2, 2, 0x09, 0, 0, 0x09, 2, 3, 0x09, 0, 0, 0x09, 2, 4, 0x28, 1, // primary
    0x09, 2, 5, 0x09, 0, 1, // vendor ID source
];

fn publish(op: WSAESETSERVICEOP, id: &mut HANDLE) -> io::Result<()> {
    const HEADER: usize = offset_of!(BTH_SET_SERVICE, pRecord);
    let mut bytes = [0u8; HEADER + RECORD.len()];
    let mut version = BTH_SDP_VERSION;
    // BTH_SET_SERVICE is packed, with pRecord a variable-length inline array.
    // The query, blob, record and both output slots live through the synchronous call.
    unsafe {
        let service = bytes.as_mut_ptr().cast::<BTH_SET_SERVICE>();
        (*service).pSdpVersion = &mut version;
        (*service).pRecordHandle = id;
        (*service).ulRecordLength = RECORD.len() as u32;
        bytes[HEADER..].copy_from_slice(&RECORD);
        let mut blob = BLOB {
            cbSize: bytes.len() as u32,
            pBlobData: bytes.as_mut_ptr(),
        };
        let mut query: WSAQUERYSETW = zeroed();
        query.dwSize = size_of::<WSAQUERYSETW>() as u32;
        query.dwNameSpace = NS_BTH;
        query.lpBlob = &mut blob;
        if WSASetServiceW(&query, op, 0) != 0 {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
    }
    Ok(())
}

// The opaque handle is only returned to Winsock for removal, never dereferenced.
pub struct Registration(usize);

impl Registration {
    pub fn new() -> io::Result<Self> {
        let rc = unsafe { WSAStartup(0x0202, &mut zeroed()) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        let mut id = std::ptr::null_mut();
        if let Err(e) = publish(RNRSERVICE_REGISTER, &mut id) {
            unsafe { WSACleanup() };
            return Err(e);
        }
        Ok(Self(id as usize))
    }

    pub fn remove(&mut self) -> io::Result<()> {
        if self.0 != 0 {
            publish(RNRSERVICE_DELETE, &mut (self.0 as HANDLE))?;
            self.0 = 0;
        }
        Ok(())
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Err(e) = self.remove() {
            crate::log(&format!("routing: SDP removal failed: {e}"));
        }
        unsafe { WSACleanup() };
    }
}

#[test]
#[ignore = "publishes a temporary Bluetooth SDP record on a live Windows radio"]
fn sdp_round_trip() {
    for _ in 0..2 {
        let mut record = Registration::new().unwrap();
        assert_ne!(record.0, 0);
        record.remove().unwrap();
    }
}
