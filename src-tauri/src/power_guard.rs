//! Screen protection policy: lock detection, idle timer, and night schedule.

use crate::settings::AppSettings;
use chrono::{DateTime, Local, Timelike};

#[cfg(windows)]
pub fn is_workstation_locked() -> bool {
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_ACCESS_FLAGS,
        DESKTOP_CONTROL_FLAGS, UOI_NAME,
    };
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    unsafe {
        let Ok(hdesk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS),
        ) else {
            return true;
        };
        if hdesk.0.is_null() {
            return true;
        }
        let mut buf = [0u16; 256];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            windows::Win32::Foundation::HANDLE(hdesk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut _),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        );
        let _ = CloseDesktop(hdesk);
        if ok.is_err() {
            return false;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..len]);
        !name.eq_ignore_ascii_case("default")
    }
}

#[cfg(not(windows))]
pub fn is_workstation_locked() -> bool {
    false
}

#[cfg(windows)]
pub fn idle_seconds() -> f64 {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    unsafe {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if !GetLastInputInfo(&mut info).as_bool() {
            return 0.0;
        }
        let now_tick = GetTickCount();
        let elapsed_ms = now_tick.wrapping_sub(info.dwTime);
        elapsed_ms as f64 / 1000.0
    }
}

#[cfg(not(windows))]
pub fn idle_seconds() -> f64 {
    0.0
}

fn parse_minutes(hhmm: &str, default_min: u32) -> u32 {
    let mut parts = hhmm.trim().split(':');
    if let (Some(h), Some(m)) = (parts.next(), parts.next()) {
        if let (Ok(h), Ok(m)) = (h.parse::<u32>(), m.parse::<u32>()) {
            if h < 24 && m < 60 {
                return h * 60 + m;
            }
        }
    }
    default_min
}

pub fn in_time_window(now: &DateTime<Local>, start_hhmm: &str, end_hhmm: &str) -> bool {
    let start = parse_minutes(start_hhmm, 23 * 60);
    let end = parse_minutes(end_hhmm, 7 * 60);
    let cur = now.hour() * 60 + now.minute();
    if start == end {
        return false;
    }
    if start < end {
        cur >= start && cur < end
    } else {
        cur >= start || cur < end
    }
}

/// Returns `(should_blank, effective_brightness)`.
pub fn compute_screen_policy(
    base_brightness: u8,
    settings: &AppSettings,
    now: &DateTime<Local>,
    locked_override: Option<bool>,
    idle_override: Option<f64>,
) -> (bool, u8) {
    let mut eff = base_brightness.min(100);
    if settings.auto_dim_on_lock {
        let locked = locked_override.unwrap_or_else(is_workstation_locked);
        if locked {
            if settings.lock_action == "blank" {
                return (true, 0);
            }
            eff = eff.min(settings.lock_brightness.min(100));
        }
    }
    if settings.idle_dim_minutes > 0 {
        let idle = idle_override.unwrap_or_else(idle_seconds);
        if idle >= (settings.idle_dim_minutes as f64) * 60.0 {
            eff = eff.min(settings.idle_brightness.min(100));
        }
    }
    if settings.night_dim_enabled
        && in_time_window(now, &settings.night_start, &settings.night_end)
    {
        eff = eff.min(settings.night_brightness.min(100));
    }
    (false, eff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn windows_and_policies() {
        let night = Local.with_ymd_and_hms(2026, 12, 30, 23, 30, 0).unwrap();
        let morning = Local.with_ymd_and_hms(2026, 12, 30, 6, 45, 0).unwrap();
        let noon = Local.with_ymd_and_hms(2026, 12, 30, 12, 0, 0).unwrap();
        assert!(in_time_window(&night, "23:00", "07:00"));
        assert!(in_time_window(&morning, "23:00", "07:00"));
        assert!(!in_time_window(&noon, "23:00", "07:00"));

        let s = AppSettings {
            auto_dim_on_lock: true,
            lock_action: "blank".into(),
            night_dim_enabled: true,
            night_start: "23:00".into(),
            night_end: "07:00".into(),
            night_brightness: 20,
            ..AppSettings::default()
        };
        assert_eq!(compute_screen_policy(90, &s, &noon, Some(true), Some(0.0)), (true, 0));
        assert_eq!(compute_screen_policy(90, &s, &night, Some(false), Some(0.0)), (false, 20));
        assert_eq!(compute_screen_policy(90, &s, &noon, Some(false), Some(0.0)), (false, 90));
    }
}
