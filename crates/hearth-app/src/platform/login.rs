//! Launch at login: a LaunchAgent on macOS, the current user's Run key on Windows, and an XDG
//! autostart entry on Linux (through `auto-launch`).

use auto_launch::{AutoLaunch, AutoLaunchBuilder, MacOSLaunchMode, WindowsEnableMode};
use std::sync::Mutex;

/// The value last asked for. Jobs run one at a time and each applies this rather than its own,
/// so a quick on-then-off ends off whichever job finishes last.
static WANTED: Mutex<Option<bool>> = Mutex::new(None);
static APPLYING: Mutex<()> = Mutex::new(());

/// Record the value to apply; call on the main thread, in order, before spawning [`apply`].
pub(crate) fn want(on: bool) {
    *WANTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(on);
}

/// Bring the system in line with the latest [`want`]. Blocking, so call it off the main thread.
pub(crate) fn apply() -> Result<(), String> {
    let _one = APPLYING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(on) = *WANTED.lock().unwrap_or_else(|e| e.into_inner()) else { return Ok(()) };
    set(on)
}

/// What to do when the setting is `wanted` and `applied` is what was last done this run
/// (`None`: nothing yet). On at launch is applied again, so the entry follows the app if it
/// moved or was updated; off at launch leaves the system alone.
pub(crate) fn change(applied: Option<bool>, wanted: bool) -> Option<bool> {
    match applied {
        None => wanted.then_some(true),
        Some(was) => (was != wanted).then_some(wanted),
    }
}

/// Adds or removes the entry. Blocking (files, the registry).
fn set(on: bool) -> Result<(), String> {
    let entry = entry().map_err(|e| format!("Could not set up launching at login: {e}"))?;
    let result = if on {
        entry.enable()
    } else if entry.is_enabled().unwrap_or(true) {
        entry.disable()
    } else {
        Ok(())
    };
    result.map_err(|e| format!("Could not change launching at login: {e}"))
}

fn entry() -> Result<AutoLaunch, String> {
    let path = app_path().ok_or("cannot find Hearth's own executable")?;
    // The entry's name: a LaunchAgent label, an autostart .desktop file, a Run value.
    let name = if cfg!(target_os = "macos") {
        super::APP_ID
    } else if cfg!(windows) {
        super::APP_NAME
    } else {
        super::DESKTOP_ID
    };
    AutoLaunchBuilder::new()
        .set_app_name(name)
        .set_app_path(&path)
        .set_macos_launch_mode(MacOSLaunchMode::LaunchAgent)
        // So System Settings lists the agent under Hearth's name and icon.
        .set_bundle_identifiers(&[super::APP_ID])
        .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
        .build()
        .map_err(|e| e.to_string())
}

fn app_path() -> Option<String> {
    // An AppImage runs from a temporary mount; the image itself is what starts it again.
    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return appimage.into_string().ok();
    }
    std::env::current_exe().ok()?.into_os_string().into_string().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_or_on_at_launch_touches_the_system() {
        assert_eq!(change(None, false), None, "off at launch leaves things be");
        assert_eq!(change(None, true), Some(true), "on at launch refreshes the entry");
        assert_eq!(change(Some(true), true), None);
        assert_eq!(change(Some(true), false), Some(false));
        assert_eq!(change(Some(false), true), Some(true));
        assert_eq!(change(Some(false), false), None);
    }
}
