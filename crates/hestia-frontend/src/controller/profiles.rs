//! Named stream profiles belong to one host. Device settings are shared.

use hestia_core::{HestiaClient, HostRecord};

use super::{Controller, Shared};
use crate::{platform, ui::View, view};

fn show_profiles(ui: &dyn View, host: Option<&HostRecord>) {
    let mut options = vec!["Host defaults".to_owned()];
    let mut active = 0;
    if let Some(host) = host {
        for profile in &host.profiles {
            if host
                .profile
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&profile.name))
            {
                active = options.len() as i32;
            }
            options.push(profile.name.clone());
        }
    }
    ui.set_apps_profile_options(options);
    ui.set_apps_profile_index(active);
}

/// Reload the selected quality settings without throwing away device edits.
fn reload_stream_settings(ui: &dyn View, core: &HestiaClient, id: &str) {
    let (effective, _) = core.settings_for_host(id);
    let edited = view::read_settings_from(ui, &effective);
    let settings = hestia_core::profiles::StreamProfile::from_settings("", &effective).apply(&edited);
    view::load_settings_into(ui, &settings, platform::native_display());
}

impl Controller {
    pub(super) fn push_profiles(self: &Shared) {
        let Some(core) = self.core() else { return };
        let c = self.clone();
        self.ui(move |ui| {
            let host = c.state().current_host.as_deref().and_then(|id| core.host(id).ok());
            show_profiles(ui, host.as_ref());
        });
    }

    /// Save and activate the current quality settings in one write.
    pub fn save_profile(self: &Shared, ui: &dyn View, name: &str) -> bool {
        let Some(core) = self.core() else { return false };
        let Some(id) = self.state().current_host.clone() else {
            return false;
        };
        let (base, _) = core.settings_for_host(&id);
        let settings = view::read_settings_from(ui, &base);
        match core.create_and_select_profile(&id, name, &settings) {
            Ok(saved) => {
                show_profiles(ui, core.host(&id).ok().as_ref());
                self.toast(format!("Saved and selected “{saved}”"));
                true
            }
            Err(e) => {
                self.toast(format!("Profile not saved: {e}"));
                false
            }
        }
    }

    pub fn load_profile(self: &Shared, ui: &dyn View, index: i32) {
        self.select_profile(ui, index, true);
    }

    pub fn choose_host_profile(self: &Shared, ui: &dyn View, index: i32) {
        self.select_profile(ui, index, false);
    }

    /// The picker uses 0 for host defaults, then one-based profile indices.
    fn select_profile(self: &Shared, ui: &dyn View, index: i32, update_form: bool) {
        let Some(core) = self.core() else { return };
        let Some(id) = self.state().current_host.clone() else {
            return;
        };
        let Ok(host) = core.host(&id) else { return };
        let name = if index == 0 {
            None
        } else if let Some(profile) = index.checked_sub(1).and_then(|i| host.profiles.get(i as usize)) {
            Some(profile.name.as_str())
        } else {
            show_profiles(ui, Some(&host));
            return;
        };
        if host.profile.as_deref() == name {
            return;
        }
        match core.set_host_profile(&id, name) {
            Ok(()) => {
                show_profiles(ui, core.host(&id).ok().as_ref());
                if update_form {
                    reload_stream_settings(ui, &core, &id);
                }
                self.toast(match name {
                    Some(name) => format!("Using “{name}” for this host"),
                    None => "Using host defaults".to_owned(),
                });
            }
            Err(e) => {
                show_profiles(ui, Some(&host));
                self.toast(format!("Could not save the profile selection: {e}"));
            }
        }
    }

    pub fn delete_profile(self: &Shared, ui: &dyn View, index: i32) {
        let Some(core) = self.core() else { return };
        let Some(id) = self.state().current_host.clone() else {
            return;
        };
        let Ok(host) = core.host(&id) else { return };
        let Some(profile) = index.checked_sub(1).and_then(|i| host.profiles.get(i as usize)) else {
            return;
        };
        let active = host
            .profile
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(&profile.name));
        match core.delete_profile(&id, &profile.name) {
            Ok(()) => {
                show_profiles(ui, core.host(&id).ok().as_ref());
                if active {
                    reload_stream_settings(ui, &core, &id);
                }
                self.toast(format!("Deleted “{}” from this host", profile.name));
            }
            Err(e) => self.toast(format!("Could not delete the profile: {e}")),
        }
    }
}
