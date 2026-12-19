//! Sony controllers' HID reports (DualShock 4, DualSense), as Linux's
//! hid-playstation driver reads them: input reports to GameStream state,
//! and the output reports that set the rumble motors. Pure logic;
//! `windows_pads` reads and writes the devices.

use hestia_core::stream::input::buttons;

use crate::padmap;

pub(super) const SONY: u16 = 0x054c;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Model {
    DualShock4,
    DualSense,
    DualSenseEdge,
}

impl Model {
    pub(super) fn from_ids(vendor: u16, product: u16) -> Option<Self> {
        if vendor != SONY {
            return None;
        }
        Some(match product {
            // CUH-ZCT1, CUH-ZCT2 and the USB wireless adaptor.
            0x05c4 | 0x09cc | 0x0ba0 => Self::DualShock4,
            0x0ce6 => Self::DualSense,
            0x0df2 => Self::DualSenseEdge,
            _ => return None,
        })
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::DualShock4 => "DualShock 4",
            Self::DualSense => "DualSense",
            Self::DualSenseEdge => "DualSense Edge",
        }
    }

    fn dualsense(self) -> bool {
        self != Self::DualShock4
    }
}

/// A report's mapped state and the raw values the tester shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Input {
    pub buttons: u32,
    pub left: (i16, i16),
    pub right: (i16, i16),
    pub triggers: (u8, u8),
    /// LX, LY, RX, RY, L2, R2 as the controller sent them (0…255).
    pub raw: [u8; 6],
}

/// Where the DualShock 4 style fields start in a report, or the
/// DualSense style ones (`true`). Bluetooth pads send a short report
/// (id 1, DualShock 4 layout for both) until an output report switches
/// them to the full one (0x11, 0x31).
fn layout(model: Model, bluetooth: bool, report: &[u8]) -> Option<(usize, bool)> {
    Some(match (report.first()?, bluetooth) {
        (0x01, false) => (1, model.dualsense()),
        (0x01, true) => (1, false),
        (0x11, true) if !model.dualsense() => (3, false),
        (0x31, true) if model.dualsense() => (2, true),
        _ => return None,
    })
}

/// Parses an input report (report id first); `None` for other reports.
pub(super) fn parse(model: Model, bluetooth: bool, report: &[u8]) -> Option<Input> {
    let (base, dualsense) = layout(model, bluetooth, report)?;
    let field = |offset: usize| report.get(base + offset).copied();
    let (lx, ly, rx, ry) = (field(0)?, field(1)?, field(2)?, field(3)?);
    // Hat and face buttons, shoulders and sticks, system buttons; the
    // DualSense puts its triggers before them.
    let (l2, r2, b0, b1, b2) = if dualsense {
        (field(4)?, field(5)?, field(7)?, field(8)?, field(9)?)
    } else {
        (field(7)?, field(8)?, field(4)?, field(5)?, field(6)?)
    };
    let mut held = match b0 & 0x0f {
        0 => buttons::UP,
        1 => buttons::UP | buttons::RIGHT,
        2 => buttons::RIGHT,
        3 => buttons::DOWN | buttons::RIGHT,
        4 => buttons::DOWN,
        5 => buttons::DOWN | buttons::LEFT,
        6 => buttons::LEFT,
        7 => buttons::UP | buttons::LEFT,
        _ => 0,
    };
    // Positions, as on an Xbox pad: cross is A, circle B, square X.
    for (byte, bit, button) in [
        (b0, 0x10, buttons::X),
        (b0, 0x20, buttons::A),
        (b0, 0x40, buttons::B),
        (b0, 0x80, buttons::Y),
        (b1, 0x01, buttons::LB),
        (b1, 0x02, buttons::RB),
        (b1, 0x10, buttons::BACK),
        (b1, 0x20, buttons::PLAY),
        (b1, 0x40, buttons::LS_CLICK),
        (b1, 0x80, buttons::RS_CLICK),
        (b2, 0x01, buttons::SPECIAL),
        (b2, 0x02, buttons::TOUCHPAD),
    ] {
        if byte & bit != 0 {
            held |= button;
        }
    }
    // The DualShock 4 counts reports in the bits above; the DualSense
    // has a microphone mute button there.
    if dualsense && b2 & 0x04 != 0 {
        held |= buttons::MISC;
    }
    let stick = |v: u8| padmap::stick(i32::from(v), (0, 255));
    Some(Input {
        buttons: held,
        // The Y axes point down; GameStream's point up.
        left: (stick(lx), stick(ly).saturating_neg()),
        right: (stick(rx), stick(ry).saturating_neg()),
        triggers: (l2, r2),
        raw: [lx, ly, rx, ry, l2, r2],
    })
}

/// The raw name of a GameStream button on this controller, for the tester.
pub(super) fn button_name(model: Model, bit: u32) -> &'static str {
    match bit {
        buttons::A => "Cross",
        buttons::B => "Circle",
        buttons::X => "Square",
        buttons::Y => "Triangle",
        buttons::LB => "L1",
        buttons::RB => "R1",
        buttons::BACK if model.dualsense() => "Create",
        buttons::BACK => "Share",
        buttons::PLAY => "Options",
        buttons::SPECIAL => "PS",
        buttons::LS_CLICK => "L3",
        buttons::RS_CLICK => "R3",
        buttons::TOUCHPAD => "Touchpad click",
        buttons::MISC => "Mute",
        buttons::UP => "D-pad up",
        buttons::DOWN => "D-pad down",
        buttons::LEFT => "D-pad left",
        buttons::RIGHT => "D-pad right",
        _ => "unknown",
    }
}

/// An output report that sets the motors (`low`: the strong, low frequency
/// one), `len` bytes long (the device's output report length). Bluetooth
/// reports carry a sequence number (DualSense) and a CRC.
pub(super) fn rumble_report(model: Model, bluetooth: bool, len: usize, seq: u8, low: u16, high: u16) -> Vec<u8> {
    let (strong, weak) = ((low >> 8) as u8, (high >> 8) as u8);
    let mut r = vec![0u8; len];
    let mut set = |values: &[(usize, u8)]| {
        for &(i, v) in values {
            if let Some(b) = r.get_mut(i) {
                *b = v;
            }
        }
    };
    match (model.dualsense(), bluetooth) {
        // Report 5: motors valid; weak (right) then strong (left) motor.
        (false, false) => set(&[(0, 0x05), (1, 0x01), (4, weak), (5, strong)]),
        // Report 0x11: HID and CRC flags, then the same block from byte 3.
        (false, true) => set(&[(0, 0x11), (1, 0xc0), (3, 0x01), (6, weak), (7, strong)]),
        // Report 2: compatible vibration and haptics select.
        (true, false) => set(&[(0, 0x02), (1, 0x03), (3, weak), (4, strong)]),
        // Report 0x31: sequence and tag, then the USB block from byte 3.
        (true, true) => set(&[(0, 0x31), (1, seq << 4), (2, 0x10), (3, 0x03), (5, weak), (6, strong)]),
    }
    if bluetooth && r.len() >= 78 {
        let crc = bt_crc(&r[..74]);
        r[74..78].copy_from_slice(&crc.to_le_bytes());
    }
    r
}

/// The CRC of a Bluetooth output report, over the HID transaction header
/// (DATA | OUTPUT, 0xa2) the controller prepends before checking it.
fn bt_crc(report: &[u8]) -> u32 {
    crc32(std::iter::once(&0xa2).chain(report))
}

/// CRC-32 (IEEE 802.3, reflected).
fn crc32<'a>(bytes: impl IntoIterator<Item = &'a u8>) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A DualShock 4 v2's idle USB report, as read on Windows.
    const DS4_IDLE: [u8; 16] = [
        0x01, 0x7f, 0x7a, 0x82, 0x75, 0x08, 0x00, 0xf8, 0x00, 0x00, 0xcf, 0x24, 0x09, 0xfa, 0xff, 0x02,
    ];

    #[test]
    fn identifies_sony_models_by_id() {
        assert_eq!(Model::from_ids(0x054c, 0x09cc), Some(Model::DualShock4));
        assert_eq!(Model::from_ids(0x054c, 0x0ce6), Some(Model::DualSense));
        assert_eq!(Model::from_ids(0x054c, 0x0df2), Some(Model::DualSenseEdge));
        assert_eq!(Model::from_ids(0x054c, 0x0268), None, "DualShock 3");
        assert_eq!(Model::from_ids(0x045e, 0x09cc), None);
    }

    #[test]
    fn dualshock4_usb_report_maps_positions_and_inverts_y() {
        let idle = parse(Model::DualShock4, false, &DS4_IDLE).unwrap();
        assert_eq!(idle.buttons, 0, "hat 8 is centred, the counter is not a button");
        // 0x7f and 0x82: a couple of steps either side of the 127.5 centre.
        assert!(idle.left.0.abs() < 300 && idle.right.0.abs() < 700);
        assert_eq!(idle.raw, [0x7f, 0x7a, 0x82, 0x75, 0, 0]);

        let mut r = DS4_IDLE;
        r[2] = 0; // left stick fully up
        r[5] = 0x20 | 0x02; // cross, hat east
        r[6] = 0x01 | 0x20; // L1, options
        r[7] = 0xf8 | 0x01 | 0x02; // PS, touchpad click
        r[8] = 255; // L2
        let held = parse(Model::DualShock4, false, &r).unwrap();
        assert_eq!(
            held.buttons,
            buttons::A | buttons::RIGHT | buttons::LB | buttons::PLAY | buttons::SPECIAL | buttons::TOUCHPAD
        );
        assert_eq!(held.left.1, 32767, "pushed up is positive");
        assert_eq!(held.triggers, (255, 0));
    }

    #[test]
    fn dualsense_usb_report_has_triggers_before_buttons() {
        let mut r = [0u8; 64];
        r[0] = 0x01;
        r[1..5].copy_from_slice(&[128, 128, 255, 128]);
        r[5] = 40; // L2
        r[6] = 200; // R2
        r[8] = 0x40 | 0x07; // circle, hat north-west
        r[9] = 0x10 | 0x80; // create, R3
        r[10] = 0x04; // mute
        let s = parse(Model::DualSense, false, &r).unwrap();
        assert_eq!(
            s.buttons,
            buttons::B | buttons::UP | buttons::LEFT | buttons::BACK | buttons::RS_CLICK | buttons::MISC
        );
        assert_eq!(s.right.0, 32767);
        assert_eq!(s.triggers, (40, 200));
    }

    #[test]
    fn bluetooth_reports_short_and_full() {
        // Short report 1: the DualShock 4 layout for both models.
        let mut short = [0u8; 78];
        short[..10].copy_from_slice(&[0x01, 128, 128, 128, 128, 0x80 | 0x04, 0x02, 0x00, 7, 9]);
        for model in [Model::DualShock4, Model::DualSense] {
            let s = parse(model, true, &short).unwrap();
            assert_eq!(s.buttons, buttons::Y | buttons::DOWN | buttons::RB);
            assert_eq!(s.triggers, (7, 9));
        }
        let mut ds4 = [0u8; 78];
        ds4[0] = 0x11;
        ds4[3..12].copy_from_slice(&[128, 128, 128, 128, 0x18, 0x00, 0x01, 0, 50]);
        let s = parse(Model::DualShock4, true, &ds4).unwrap();
        assert_eq!(s.buttons, buttons::X | buttons::SPECIAL);
        assert_eq!(s.triggers, (0, 50));
        let mut ds = [0u8; 78];
        ds[0] = 0x31;
        ds[2..12].copy_from_slice(&[128, 0, 128, 128, 1, 2, 0, 0x24, 0x02, 0x01]);
        let s = parse(Model::DualSense, true, &ds).unwrap();
        assert_eq!(s.buttons, buttons::A | buttons::DOWN | buttons::RB | buttons::SPECIAL);
        assert_eq!(s.left.1, 32767);
        assert_eq!(s.triggers, (1, 2));
        assert_eq!(
            parse(Model::DualSense, true, &ds4),
            None,
            "0x11 is not a DualSense report"
        );
        assert_eq!(parse(Model::DualShock4, false, &[0x05, 0, 0]), None);
        assert_eq!(parse(Model::DualShock4, false, &[0x01, 0, 0]), None, "truncated");
    }

    #[test]
    fn rumble_reports_put_the_motors_where_each_model_reads_them() {
        let usb = rumble_report(Model::DualShock4, false, 32, 0, 0xff00, 0x8000);
        assert_eq!(usb.len(), 32);
        assert_eq!(&usb[..6], &[0x05, 0x01, 0, 0, 0x80, 0xff]);
        let ds = rumble_report(Model::DualSense, false, 48, 0, 0x1000, 0x2000);
        assert_eq!(&ds[..5], &[0x02, 0x03, 0, 0x20, 0x10]);
        let bt = rumble_report(Model::DualSense, true, 78, 3, 0xffff, 0);
        assert_eq!(&bt[..7], &[0x31, 0x30, 0x10, 0x03, 0, 0, 0xff]);
        assert_eq!(u32::from_le_bytes(bt[74..78].try_into().unwrap()), bt_crc(&bt[..74]));
        let ds4bt = rumble_report(Model::DualShock4, true, 547, 0, 0, 0xffff);
        assert_eq!(ds4bt.len(), 547);
        assert_eq!(&ds4bt[..8], &[0x11, 0xc0, 0, 0x01, 0, 0, 0xff, 0]);
    }

    #[test]
    fn crc_matches_the_ieee_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(bt_crc(b"123456789"), crc32(b"\xa2123456789"));
    }
}
