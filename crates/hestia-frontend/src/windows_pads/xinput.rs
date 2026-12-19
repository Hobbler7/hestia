//! XInput controllers: Xbox pads and everything that presents itself as
//! one (Steam Input's virtual pads, most third-party pads in X-input mode).
//! XInput's button bits are GameStream's own (Moonlight's layout follows
//! the Xbox pad's), Guide included through the undocumented
//! `XInputGetStateEx` that every Windows 8+ `xinput1_4.dll` exports.

use hestia_core::stream::input::buttons;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_CAPABILITIES, XINPUT_GAMEPAD, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState, XInputSetState,
    XUSER_MAX_COUNT,
};

/// The user slots XInput has.
pub(super) const SLOTS: u32 = XUSER_MAX_COUNT;

/// Steam Input's virtual pad.
pub(super) const STEAM_VIRTUAL: (u16, u16) = (0x28de, 0x11ff);

/// The bits XInputGetStateEx sets (Guide is 0x0400, like SPECIAL).
const KNOWN_BUTTONS: u32 = buttons::UP
    | buttons::DOWN
    | buttons::LEFT
    | buttons::RIGHT
    | buttons::PLAY
    | buttons::BACK
    | buttons::LS_CLICK
    | buttons::RS_CLICK
    | buttons::LB
    | buttons::RB
    | buttons::SPECIAL
    | buttons::A
    | buttons::B
    | buttons::X
    | buttons::Y;

/// `XINPUT_CAPABILITIES_EX`: the capabilities, then the USB ids.
#[repr(C)]
#[derive(Default)]
struct CapabilitiesEx {
    capabilities: XINPUT_CAPABILITIES,
    vendor: u16,
    product: u16,
    version: u16,
    unknown1: u16,
    unknown2: u32,
}

type GetStateEx = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;
type GetCapabilitiesEx = unsafe extern "system" fn(u32, u32, u32, *mut CapabilitiesEx) -> u32;

/// XInput's exported-by-ordinal extras, where the DLL has them.
#[derive(Default)]
pub(super) struct Api {
    state_ex: Option<GetStateEx>,
    capabilities_ex: Option<GetCapabilitiesEx>,
}

impl Api {
    pub fn load() -> Self {
        let name: Vec<u16> = "xinput1_4.dll\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name; the DLL stays loaded for the
        // process (the static imports already hold it).
        let module = unsafe { LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            return Self::default();
        }
        // SAFETY: an ordinal in place of a name, as MAKEINTRESOURCEA does.
        let ordinal = |n: usize| unsafe { GetProcAddress(module, n as *const u8) };
        Self {
            // SAFETY: ordinal 100 is XInputGetStateEx, 108
            // XInputGetCapabilitiesEx, with these signatures.
            state_ex: ordinal(100).map(|f| unsafe { std::mem::transmute::<_, GetStateEx>(f) }),
            capabilities_ex: ordinal(108).map(|f| unsafe { std::mem::transmute::<_, GetCapabilitiesEx>(f) }),
        }
    }

    /// The pad in `slot`, if one is connected.
    pub fn state(&self, slot: u32) -> Option<XINPUT_STATE> {
        let mut state = XINPUT_STATE::default();
        // SAFETY: writes one XINPUT_STATE.
        let result = unsafe {
            match self.state_ex {
                Some(get) => get(slot, &mut state),
                None => XInputGetState(slot, &mut state),
            }
        };
        (result == ERROR_SUCCESS).then_some(state)
    }

    /// The pad's USB vendor and product ids, where XInput reports them.
    pub fn ids(&self, slot: u32) -> Option<(u16, u16)> {
        let get = self.capabilities_ex?;
        let mut caps = CapabilitiesEx::default();
        // SAFETY: the first argument must be 1; writes one CapabilitiesEx.
        (unsafe { get(1, slot, 0, &mut caps) } == ERROR_SUCCESS).then_some((caps.vendor, caps.product))
    }

    pub fn rumble(&self, slot: u32, low: u16, high: u16) {
        let vibration = XINPUT_VIBRATION {
            wLeftMotorSpeed: low,
            wRightMotorSpeed: high,
        };
        // SAFETY: reads one XINPUT_VIBRATION.
        unsafe { XInputSetState(slot, &vibration) };
    }
}

/// GameStream state and the raw values the tester shows.
pub(super) fn input(pad: &XINPUT_GAMEPAD) -> (super::Snapshot, [i32; 6]) {
    (
        (
            u32::from(pad.wButtons) & KNOWN_BUTTONS,
            (pad.sThumbLX, pad.sThumbLY),
            (pad.sThumbRX, pad.sThumbRY),
            (pad.bLeftTrigger, pad.bRightTrigger),
        ),
        [
            i32::from(pad.sThumbLX),
            i32::from(pad.sThumbLY),
            i32::from(pad.sThumbRX),
            i32::from(pad.sThumbRY),
            i32::from(pad.bLeftTrigger),
            i32::from(pad.bRightTrigger),
        ],
    )
}

/// XInput's name for a GameStream button, for the tester.
pub(super) fn button_name(bit: u32) -> &'static str {
    match bit {
        buttons::UP => "DPAD_UP",
        buttons::DOWN => "DPAD_DOWN",
        buttons::LEFT => "DPAD_LEFT",
        buttons::RIGHT => "DPAD_RIGHT",
        buttons::PLAY => "START",
        buttons::BACK => "BACK",
        buttons::LS_CLICK => "LEFT_THUMB",
        buttons::RS_CLICK => "RIGHT_THUMB",
        buttons::LB => "LEFT_SHOULDER",
        buttons::RB => "RIGHT_SHOULDER",
        buttons::SPECIAL => "GUIDE",
        buttons::A => "A",
        buttons::B => "B",
        buttons::X => "X",
        buttons::Y => "Y",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_BACK, XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER,
        XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START, XINPUT_GAMEPAD_Y,
    };

    #[test]
    fn xinput_bits_are_gamestream_bits() {
        for (xinput, gamestream) in [
            (XINPUT_GAMEPAD_A, buttons::A),
            (XINPUT_GAMEPAD_Y, buttons::Y),
            (XINPUT_GAMEPAD_BACK, buttons::BACK),
            (XINPUT_GAMEPAD_START, buttons::PLAY),
            (XINPUT_GAMEPAD_DPAD_UP, buttons::UP),
            (XINPUT_GAMEPAD_LEFT_SHOULDER, buttons::LB),
            (XINPUT_GAMEPAD_RIGHT_THUMB, buttons::RS_CLICK),
            (0x0400, buttons::SPECIAL),
        ] {
            assert_eq!(u32::from(xinput), gamestream);
        }
        let pad = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A | 0x0800,
            bLeftTrigger: 9,
            bRightTrigger: 255,
            sThumbLX: -32768,
            sThumbLY: 32767,
            sThumbRX: 1,
            sThumbRY: -1,
        };
        let ((held, left, right, triggers), raw) = input(&pad);
        assert_eq!(held, buttons::A, "0x0800 is unused");
        assert_eq!((left, right, triggers), ((-32768, 32767), (1, -1), (9, 255)));
        assert_eq!(raw, [-32768, 32767, 1, -1, 9, 255]);
    }

    #[test]
    fn capabilities_ex_matches_xinput_layout() {
        assert_eq!(std::mem::size_of::<XINPUT_CAPABILITIES>(), 20);
        assert_eq!(std::mem::offset_of!(CapabilitiesEx, vendor), 20);
    }
}
