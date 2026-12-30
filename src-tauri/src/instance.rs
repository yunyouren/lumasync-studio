//! Session-local controls. No HTTP listener or polling while the app is idle.
use crate::{log_startup_error, quit_studio, show_or_create_main_window, AppState};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Command;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForMultipleObjects, EVENT_MODIFY_STATE,
    INFINITE,
};

#[cfg(not(test))]
const SHOW: PCWSTR = w!("Local\\LumasyncStudio.ShowWindow");
#[cfg(test)]
const SHOW: PCWSTR = w!("Local\\LumasyncStudio.ShowWindow.Test");
#[cfg(not(test))]
const QUIT: PCWSTR = w!("Local\\LumasyncStudio.Quit");
#[cfg(test)]
const QUIT: PCWSTR = w!("Local\\LumasyncStudio.Quit.Test");

pub fn acquire() -> windows::core::Result<Option<OwnedHandle>> {
    unsafe {
        let mutex = CreateMutexW(None, false, w!("Local\\LumasyncStudio.SingleInstance"))?;
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        // Drop duplicate handles immediately so they never keep the instance alive.
        let handle = OwnedHandle::from_raw_handle(mutex.0);
        Ok((!existing).then_some(handle))
    }
}

fn event(name: PCWSTR) -> windows::core::Result<OwnedHandle> {
    unsafe {
        Ok(OwnedHandle::from_raw_handle(
            CreateEventW(None, false, false, name)?.0,
        ))
    }
}

fn open(name: PCWSTR) -> windows::core::Result<OwnedHandle> {
    unsafe {
        Ok(OwnedHandle::from_raw_handle(
            OpenEventW(EVENT_MODIFY_STATE, false, name)?.0,
        ))
    }
}

fn signal(name: PCWSTR) -> Result<(), String> {
    let start = Instant::now();
    loop {
        match open(name) {
            Ok(handle) => {
                return unsafe { SetEvent(HANDLE(handle.as_raw_handle())) }
                    .map_err(|e| e.to_string())
            }
            Err(e) if start.elapsed() >= Duration::from_secs(2) => {
                return Err(format!("后台版本不支持此命令或无权访问：{e}"))
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

pub fn show() -> Result<(), String> {
    signal(SHOW)
}

pub fn listen(app: AppHandle) -> windows::core::Result<()> {
    let events = [event(SHOW)?, event(QUIT)?];
    std::thread::spawn(move || {
        let handles = events.each_ref().map(|e| HANDLE(e.as_raw_handle()));
        loop {
            let index = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0;
            if index > WAIT_OBJECT_0.0 + 1 {
                log_startup_error("等待窗口控制命令失败");
                break;
            }
            let ui = app.clone();
            if app
                .run_on_main_thread(move || {
                    if index == WAIT_OBJECT_0.0 {
                        if !ui
                            .state::<AppState>()
                            .quit_requested
                            .load(std::sync::atomic::Ordering::SeqCst)
                        {
                            let _ = show_or_create_main_window(&ui);
                        }
                    } else {
                        quit_studio(ui);
                    }
                })
                .is_err()
            {
                break;
            }
        }
    });
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Control {
    Show,
    Quit,
    Restart,
}

pub fn parse(args: &[String]) -> Result<Option<Control>, String> {
    let mut control = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let action = match arg.as_str() {
            "--profile" => {
                it.next();
                continue;
            }
            "--show" => Control::Show,
            "--quit" => Control::Quit,
            "--restart" => Control::Restart,
            _ => continue,
        };
        if args.len() != 1 {
            return Err("请单独使用 --show、--quit 或 --restart".into());
        }
        control = Some(action);
    }
    Ok(control)
}

pub fn run(control: Control) -> Result<(), String> {
    let running = || acquire().map(|h| h.is_none()).map_err(|e| e.to_string());
    if running()? {
        if control == Control::Show {
            return show();
        }
        signal(QUIT)?;
        let start = Instant::now();
        while running()? {
            if start.elapsed() >= Duration::from_secs(15) {
                return Err("等待旧实例退出超时，未强制结束进程".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if control == Control::Quit {
        return Ok(());
    }

    let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    if control == Control::Restart {
        let settings = crate::settings::AppSettings::load_from(&crate::settings::settings_path());
        if settings.start_minimized {
            cmd.arg("--minimized");
        }
        if settings.autostart_broadcast {
            cmd.arg("--autostart-broadcast");
        }
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        if let Some(code) = child.try_wait().map_err(|e| e.to_string())? {
            return Err(format!("新实例提前退出：{code}"));
        }
        if open(QUIT).is_ok() {
            return Ok(());
        }
        if start.elapsed() >= Duration::from_secs(15) {
            return Err("等待新实例启动超时".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_arguments_are_exclusive() {
        assert_eq!(parse(&["--show".into()]), Ok(Some(Control::Show)));
        assert_eq!(parse(&["--quit".into()]), Ok(Some(Control::Quit)));
        assert_eq!(parse(&["--restart".into()]), Ok(Some(Control::Restart)));
        assert!(parse(&["--quit".into(), "--show".into()]).is_err());
        assert_eq!(parse(&["--profile".into(), "--quit".into()]), Ok(None));
        assert_eq!(
            parse(&["--minimized".into(), "--autostart-broadcast".into()]),
            Ok(None)
        );
    }

    #[test]
    fn signals_are_separate_and_auto_reset() {
        let events = [event(SHOW).unwrap(), event(QUIT).unwrap()];
        let handles = events.each_ref().map(|e| HANDLE(e.as_raw_handle()));
        for (i, name) in [SHOW, QUIT].into_iter().enumerate() {
            signal(name).unwrap();
            assert_eq!(
                unsafe { WaitForMultipleObjects(&handles, false, 100) }.0,
                WAIT_OBJECT_0.0 + i as u32
            );
            assert_eq!(
                unsafe { WaitForMultipleObjects(&handles, false, 0) },
                windows::Win32::Foundation::WAIT_TIMEOUT
            );
        }
    }
}
