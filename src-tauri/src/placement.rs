//! Save only on close/quit. WINDOWPLACEMENT retains the restored rectangle even
//! when minimized or maximized. Do not restore the minimized state across launches.
use crate::settings::app_root;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, SetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL,
    WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
};

#[derive(Serialize, Deserialize)]
struct Placement {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    maximized: bool,
}

impl Placement {
    fn fits(&self, x: i32, y: i32, width: u32, height: u32) -> bool {
        let dx = i64::from(self.x) - i64::from(x);
        let dy = i64::from(self.y) - i64::from(y);
        // Allow for the invisible resize borders. Keep the title bar reachable.
        (640..=32768).contains(&self.width)
            && (400..=32768).contains(&self.height)
            && dx >= -24
            && dy >= -24
            && dx + i64::from(self.width) <= i64::from(width) + 24
            && dy + i64::from(self.height) <= i64::from(height) + 24
    }
}

fn current(win: &WebviewWindow) -> Option<(HWND, WINDOWPLACEMENT)> {
    let hwnd = HWND(win.hwnd().ok()?.0);
    let mut p = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut p) }.ok()?;
    Some((hwnd, p))
}

pub fn save(app: &AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let Some((_, p)) = current(&win) else {
        return;
    };
    let r = p.rcNormalPosition;
    let saved = Placement {
        x: r.left,
        y: r.top,
        width: r.right.saturating_sub(r.left).max(0) as u32,
        height: r.bottom.saturating_sub(r.top).max(0) as u32,
        maximized: win.is_maximized().unwrap_or(false)
            || p.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || (p.showCmd == SW_SHOWMINIMIZED.0 as u32 && p.flags.contains(WPF_RESTORETOMAXIMIZED)),
    };
    if saved.width == 0 || saved.height == 0 {
        return;
    }
    let path = app_root().join("studio_window.json");
    let temp = path.with_extension("json.tmp");
    if let Ok(data) = serde_json::to_vec(&saved) {
        if std::fs::read(&path).ok().as_ref() == Some(&data) {
            return;
        }
        if let Err(e) = std::fs::write(&temp, data).and_then(|_| std::fs::rename(&temp, &path)) {
            crate::log_startup_error(&format!("保存窗口位置失败：{e}"));
        }
    }
}

pub fn restore(win: &WebviewWindow) {
    let Ok(bytes) = std::fs::read(app_root().join("studio_window.json")) else {
        return;
    };
    let Ok(saved) = serde_json::from_slice::<Placement>(&bytes) else {
        return;
    };
    let Some((hwnd, mut p)) = current(win) else {
        return;
    };
    if win
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .any(|m| {
            let a = m.work_area();
            saved.fits(a.position.x, a.position.y, a.size.width, a.size.height)
        })
    {
        p.rcNormalPosition = RECT {
            left: saved.x,
            top: saved.y,
            right: saved.x.saturating_add_unsigned(saved.width),
            bottom: saved.y.saturating_add_unsigned(saved.height),
        };
        p.showCmd = if saved.maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        }
        .0 as u32;
        unsafe {
            let _ = SetWindowPlacement(hwnd, &p);
        }
    } else if saved.maximized {
        let _ = win.maximize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multi_monitor_bounds_and_invalid_position() {
        let mut p = Placement {
            x: -1700,
            y: 120,
            width: 1380,
            height: 840,
            maximized: false,
        };
        assert!(p.fits(-1920, 0, 1920, 1040));
        assert!(!p.fits(0, 0, 1920, 1040));
        p.x = 90;
        assert!(p.fits(0, 0, 1920, 1040));
        assert!(!p.fits(0, 0, 1280, 720));
        p.width = u32::MAX;
        assert!(!p.fits(0, 0, 1920, 1040));
    }
}
