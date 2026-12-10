//! BLE advertisement watcher: detect the AirPods nearby (their Apple
//! proximity-pairing advertisement) so the daemon can prompt "connect?" before
//! it opens the AAP session. Reads Apple manufacturer data from LE advertisements to detect the AirPods.
//!
//! Scanning is PASSIVE (listen only, no scan requests) and only runs while
//! `should_scan` is true — i.e. while disconnected — so the 2.4 GHz radio never
//! contends with the AirPods' A2DP audio while you're listening (which caused
//! static spikes, esp. on combo cards with poor coexistence).

use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEScanningMode,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataReader;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const APPLE_COMPANY_ID: u16 = 0x004C;
/// Apple manufacturer-data message type for proximity pairing (AirPods / Beats).
const PROXIMITY_PAIRING: u8 = 0x07;
/// The proximity-pairing payload is 27 bytes including the leading type byte.
const PROXIMITY_LEN: usize = 27;

/// Decoded Apple Continuity Proximity Pairing advertisement (model + lid/case
/// state + the cleartext 10%-step battery nibbles). The encrypted exact levels
/// (bytes 11..27, AES-128-ECB with the pair's ENC_KEY) are intentionally NOT
/// decoded here — the daemon gets the precise 1% levels from AAP 0x04 instead,
/// and this cheap read is only the fallback that makes the *case* battery visible
/// before/without an AAP session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProximityData {
    /// Apple Bluetooth product ID, little-endian (`0x200E` = AirPods Pro 1).
    pub model_id: u16,
    /// Lid is open (byte 8 bit 3 is CLEAR when open).
    pub lid_open: bool,
    /// Both buds are inside the case (byte 5 bit 2).
    pub both_in_case: bool,
    pub left: Option<u8>,
    pub right: Option<u8>,
    pub case: Option<u8>,
    pub left_charging: bool,
    pub right_charging: bool,
    pub case_charging: bool,
}

/// Watch for AirPods proximity advertisements, calling `on_nearby` (with the
/// decoded data) on each — but only scan while `should_scan()` is true. Blocks
/// (keeps COM + the watcher alive), so run it on its own thread.
pub fn watch_nearby(
    on_nearby: impl Fn(ProximityData) + Send + Sync + 'static,
    should_scan: impl Fn() -> bool + Send + 'static,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let watcher = match setup(on_nearby) {
        Ok(w) => w,
        Err(_) => return,
    };
    let mut scanning = false;
    loop {
        let want = should_scan();
        if want && !scanning {
            scanning = watcher.Start().is_ok();
        } else if !want && scanning {
            let _ = watcher.Stop();
            scanning = false;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

fn setup(
    on_nearby: impl Fn(ProximityData) + Send + Sync + 'static,
) -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
    let watcher = BluetoothLEAdvertisementWatcher::new()?;
    watcher.SetScanningMode(BluetoothLEScanningMode::Passive)?;
    let handler = TypedEventHandler::new(
        move |_s: &Option<BluetoothLEAdvertisementWatcher>,
              args: &Option<BluetoothLEAdvertisementReceivedEventArgs>| {
            if let Some(args) = args.as_ref() {
                if let Some(p) = proximity_data(args) {
                    on_nearby(p);
                }
            }
            Ok(())
        },
    );
    watcher.Received(&handler)?;
    Ok(watcher)
}

/// Extract the first Apple proximity-pairing payload from an advertisement, if any.
fn proximity_data(args: &BluetoothLEAdvertisementReceivedEventArgs) -> Option<ProximityData> {
    let adv = args.Advertisement().ok()?;
    let mfg = adv.ManufacturerData().ok()?;
    let size = mfg.Size().unwrap_or(0);
    for i in 0..size {
        let Ok(md) = mfg.GetAt(i) else { continue };
        if md.CompanyId().unwrap_or(0) != APPLE_COMPANY_ID {
            continue;
        }
        if let Ok(buf) = md.Data() {
            let len = buf.Length().unwrap_or(0) as usize;
            if let Ok(reader) = DataReader::FromBuffer(&buf) {
                let mut bytes = vec![0u8; len];
                if reader.ReadBytes(&mut bytes).is_ok() {
                    if let Some(p) = parse_proximity(&bytes) {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

/// Parse a 27-byte Apple proximity-pairing payload.
///
/// Layout (`refs/wpods/src/WPods/Nearby/Proximity.cs`):
/// `[0]=0x07 type, [1]=0x19 len-2, [2]=0x01 paired, [3..5]=model LE,
///  [5]=status (bit5 left-first, bit2 both-in-case), [6]=pod nibbles,
///  [7]=charging flags(hi nibble) | case nibble(lo nibble), [8]=lid (bit3 closed),
///  [11..27]=encrypted levels`.
///
/// Nibbles are 10% steps (`0..=10` valid, `0xF`/`0xFF` = absent). Returns `None`
/// unless it is exactly a 27-byte, type-0x07, paired-advert payload.
pub fn parse_proximity(data: &[u8]) -> Option<ProximityData> {
    if data.len() != PROXIMITY_LEN {
        return None;
    }
    if data[0] != PROXIMITY_PAIRING
        || data[1] != (PROXIMITY_LEN as u8 - 2)
        || data[2] != 0x01
    {
        return None;
    }
    let model_id = u16::from_le_bytes([data[3], data[4]]);
    let lid_open = (data[8] & 0x08) == 0;
    let both_in_case = (data[5] & 0x04) != 0;

    let left_first = (data[5] & 0x20) != 0;
    let low = data[6] & 0x0F;
    let high = data[6] >> 4;
    let flags = data[7] >> 4;
    let case_nibble = data[7] & 0x0F;

    let (left_nibble, right_nibble) = if left_first { (low, high) } else { (high, low) };
    let (left_charging, right_charging) = if left_first {
        (flags & 1 != 0, flags & 2 != 0)
    } else {
        (flags & 2 != 0, flags & 1 != 0)
    };

    Some(ProximityData {
        model_id,
        lid_open,
        both_in_case,
        left: nibble_level(left_nibble),
        right: nibble_level(right_nibble),
        case: nibble_level(case_nibble),
        left_charging,
        right_charging,
        case_charging: (flags & 4) != 0,
    })
}

/// Nibble → percent (10% step). `0..=10` are valid; anything else (including the
/// `0xF` absent sentinel) is unknown.
fn nibble_level(n: u8) -> Option<u8> {
    if n <= 10 {
        Some(n * 10)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a valid proximity payload with the given fields, everything else
    /// zeroed (a 0x200E AirPods Pro 1 advert).
    fn payload(status5: u8, pods6: u8, flags_case7: u8, lid8: u8) -> Vec<u8> {
        let mut d = vec![0u8; PROXIMITY_LEN];
        d[0] = 0x07;
        d[1] = 0x19;
        d[2] = 0x01;
        d[3] = 0x0E;
        d[4] = 0x20; // model 0x200E
        d[5] = status5;
        d[6] = pods6;
        d[7] = flags_case7;
        d[8] = lid8;
        d
    }

    #[test]
    fn parses_lid_open_both_out_with_case_battery() {
        // left-first (bit5), both NOT in case (bit2 clear); left 80% / right 50%;
        // case 70% charging (flags hi nibble = 4 -> bit2 set), lid OPEN (bit3 clear).
        let d = payload(0x20, 0x58, 0x47, 0x00);
        let p = parse_proximity(&d).expect("valid payload");
        assert_eq!(p.model_id, 0x200E);
        assert!(p.lid_open);
        assert!(!p.both_in_case);
        assert_eq!(p.left, Some(80));
        assert_eq!(p.right, Some(50));
        assert_eq!(p.case, Some(70));
        assert!(p.case_charging);
        assert!(!p.left_charging);
        assert!(!p.right_charging);
    }

    #[test]
    fn parses_lid_closed_both_in_case_and_absent_nibbles() {
        // both-in-case (bit2), lid CLOSED (bit3 set), all nibbles absent (0xF).
        let d = payload(0x04, 0xFF, 0xFF, 0x08);
        let p = parse_proximity(&d).expect("valid payload");
        assert!(!p.lid_open);
        assert!(p.both_in_case);
        assert_eq!(p.left, None);
        assert_eq!(p.right, None);
        assert_eq!(p.case, None);
    }

    #[test]
    fn right_first_swaps_left_and_right() {
        // left-first bit clear -> left comes from the HIGH nibble, right from LOW.
        // high=7 -> left 70%, low=3 -> right 30%. flags bit0 set -> RIGHT charging
        // (right uses bit0 when not left-first), left charging from bit1 (clear).
        let d = payload(0x00, 0x73, 0x10, 0x00);
        let p = parse_proximity(&d).expect("valid payload");
        assert_eq!(p.left, Some(70));
        assert_eq!(p.right, Some(30));
        assert!(p.right_charging);
        assert!(!p.left_charging);
    }

    #[test]
    fn rejects_wrong_length_type_or_paired_byte() {
        assert!(parse_proximity(&[0u8; 26]).is_none());
        assert!(parse_proximity(&[0u8; 28]).is_none());

        let mut d = payload(0x20, 0x58, 0x47, 0x00);
        d[0] = 0x10; // not proximity pairing
        assert!(parse_proximity(&d).is_none());

        let mut d = payload(0x20, 0x58, 0x47, 0x00);
        d[1] = 0x18; // wrong length byte
        assert!(parse_proximity(&d).is_none());

        let mut d = payload(0x20, 0x58, 0x47, 0x00);
        d[2] = 0x00; // not paired
        assert!(parse_proximity(&d).is_none());
    }
}
