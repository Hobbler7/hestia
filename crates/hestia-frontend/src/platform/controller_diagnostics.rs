//! Data shared by the offline Android, Linux and Windows controller testers.
use std::collections::VecDeque;

use hestia_core::settings::ControllerDeadzones;
use hestia_core::stream::input::{GamepadState, buttons};

pub(crate) const MAX_HISTORY: usize = 160;
pub(crate) const MAX_DEVICES: usize = 8;
pub(crate) const METRIC_WINDOW: usize = 512;
const NS_PER_MS: f64 = 1_000_000.0;

/// Small live snapshot. The raw key is kept separate from the mapped state
/// so that unsupported keys and rejected sources are still visible.
#[derive(Default)]
pub struct ControllerPreview {
    pub device: String,
    pub playstation: bool,
    pub dualshock4: bool,
    pub state: GamepadState,
    pub buttons: String,
    pub last_key: String,
    pub touch_click: bool,
}

pub(crate) fn describe_deadzones(zones: ControllerDeadzones) -> String {
    format!(
        "Deadzones: LS {}%  RS {}%  LT {}%  RT {}%\n",
        zones.left_stick, zones.right_stick, zones.left_trigger, zones.right_trigger,
    )
}

pub(crate) fn button_names(mask: u32) -> String {
    let names = [
        (buttons::A, "A"),
        (buttons::B, "B"),
        (buttons::X, "X"),
        (buttons::Y, "Y"),
        (buttons::LB, "LB"),
        (buttons::RB, "RB"),
        (buttons::BACK, "Back"),
        (buttons::PLAY, "Start"),
        (buttons::SPECIAL, "Guide"),
        (buttons::LS_CLICK, "LS"),
        (buttons::RS_CLICK, "RS"),
        (buttons::UP, "Up"),
        (buttons::DOWN, "Down"),
        (buttons::LEFT, "Left"),
        (buttons::RIGHT, "Right"),
        (buttons::MISC, "Misc"),
    ];
    let active: Vec<_> = names
        .into_iter()
        .filter_map(|(bit, name)| (mask & bit != 0).then_some(name))
        .collect();
    if active.is_empty() {
        "none".into()
    } else {
        active.join(" + ")
    }
}

#[derive(Clone, Default)]
pub(crate) struct Window {
    pub(super) values: VecDeque<u64>,
}

impl Window {
    pub(crate) fn push(&mut self, value: u64) {
        if self.values.len() == METRIC_WINDOW {
            self.values.pop_front();
        }
        self.values.push_back(value);
    }

    pub(crate) fn summary(&self) -> String {
        if self.values.is_empty() {
            return "n/a".into();
        }
        let mut values: Vec<_> = self.values.iter().copied().collect();
        values.sort_unstable();
        let mean = values.iter().map(|&v| v as f64).sum::<f64>() / values.len() as f64;
        let p95 = values[(values.len() * 95).div_ceil(100) - 1];
        let max = values[values.len() - 1];
        format!(
            "mean {:.3} ms | P95 {:.3} ms | max {:.3} ms (n={})",
            mean / NS_PER_MS,
            p95 as f64 / NS_PER_MS,
            max as f64 / NS_PER_MS,
            values.len()
        )
    }

    pub(crate) fn rate(&self) -> Option<f64> {
        if self.values.is_empty() {
            return None;
        }
        let mean = self.values.iter().map(|&v| v as f64).sum::<f64>() / self.values.len() as f64;
        (mean > 0.0).then_some(1_000_000_000.0 / mean)
    }
}
