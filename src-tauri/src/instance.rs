//! Session-local controls. No HTTP listener or polling while the app is idle.
use crate::{log_startup_error, request_user_quit, show_or_create_main_window, AppState};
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

// A status request uses the same session-local events as show/quit. A transient
// shared page carries one reply. No idle timer, network listener or stale disk snapshot.
const STATUS: PCWSTR = w!("Local\\LumasyncStudio.Status");
const DIAGNOSE: PCWSTR = w!("Local\\LumasyncStudio.Diagnose");
const READY: PCWSTR = w!("Local\\LumasyncStudio.ReplyReady");
const REPLY: PCWSTR = w!("Local\\LumasyncStudio.Reply");
const QUERY_LOCK: PCWSTR = w!("Local\\LumasyncStudio.QueryLock");
const CAPACITY: usize = 64 * 1024;

fn mapping(name: PCWSTR) -> windows::core::Result<OwnedHandle> {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
    unsafe {
        let h = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            0,
            CAPACITY as u32,
            name,
        )?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}

fn transfer(map: &OwnedHandle, data: &mut [u8; CAPACITY], writing: bool) -> Result<(), String> {
    use windows::Win32::System::Memory::{
        MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    };
    let mode = if writing {
        FILE_MAP_WRITE
    } else {
        FILE_MAP_READ
    };
    // Both views cover precisely CAPACITY bytes. Only copy into owned memory;
    // never parse from the mapped pointer. READY is signalled after the copy.
    unsafe {
        let view = MapViewOfFile(HANDLE(map.as_raw_handle()), mode, 0, 0, CAPACITY);
        if view.Value.is_null() {
            return Err("无法映射状态缓冲区".into());
        }
        if writing {
            std::ptr::copy_nonoverlapping(data.as_ptr(), view.Value.cast(), CAPACITY);
        } else {
            std::ptr::copy_nonoverlapping(view.Value.cast(), data.as_mut_ptr(), CAPACITY);
        }
        UnmapViewOfFile(view).map_err(|e| e.to_string())
    }
}

fn reply(app: &AppHandle, detailed: bool) -> Result<(), String> {
    let map = mapping(REPLY).map_err(|e| e.to_string())?;
    let mut bytes = [0; CAPACITY];
    let mut json = crate::diagnostics::report(Some(app), detailed).to_string();
    if json.len() >= CAPACITY {
        json = r#"{"error":"诊断报告超出大小限制"}"#.into();
    }
    bytes[..json.len()].copy_from_slice(json.as_bytes());
    transfer(&map, &mut bytes, true)?;
    signal(READY)
}

fn query(detailed: bool) -> Result<serde_json::Value, String> {
    use windows::Win32::Foundation::WAIT_ABANDONED;
    use windows::Win32::System::Threading::{ReleaseMutex, ResetEvent, WaitForSingleObject};
    // Serialize clients, including simultaneous shell and updater requests.
    let lock = unsafe {
        OwnedHandle::from_raw_handle(
            CreateMutexW(None, false, QUERY_LOCK)
                .map_err(|e| e.to_string())?
                .0,
        )
    };
    let h = HANDLE(lock.as_raw_handle());
    let wait = unsafe { WaitForSingleObject(h, 5000) };
    if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
        return Err("其他状态查询尚未完成".into());
    }
    let result = (|| {
        let map = mapping(REPLY).map_err(|e| e.to_string())?;
        let ready = event(READY).map_err(|e| e.to_string())?;
        let handle = HANDLE(ready.as_raw_handle());
        unsafe { ResetEvent(handle) }.map_err(|e| e.to_string())?;
        signal(if detailed { DIAGNOSE } else { STATUS })?;
        if unsafe { WaitForSingleObject(handle, 5000) } != WAIT_OBJECT_0 {
            return Err("等待运行实例返回状态超时".into());
        }
        let mut buf = [0; CAPACITY];
        transfer(&map, &mut buf, false)?;
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let value: serde_json::Value =
            serde_json::from_slice(&buf[..end]).map_err(|e| e.to_string())?;
        if value["running"] != true {
            return Err("运行实例返回的状态无效".into());
        }
        Ok(value)
    })();
    unsafe {
        let _ = ReleaseMutex(h);
    }
    result
}

// Preserve fast focus for repeated launches, but never silently switch to a
// different installation with its own settings and profiles.
pub fn other_running_copy() -> Option<String> {
    let current = std::env::current_exe().ok()?;
    let report = query(false).ok()?;
    let running = report.get("exe")?.as_str()?;
    (!current.to_string_lossy().eq_ignore_ascii_case(running)).then(|| running.to_owned())
}

pub fn print_report(report: &serde_json::Value) -> Result<(), String> {
    use std::io::Write;
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_err() {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    writeln!(std::io::stdout().lock(), "{report}").map_err(|e| e.to_string())
}

const AI: PCWSTR = w!("Local\\LumasyncStudio.AI");
const AI_DATA: PCWSTR = w!("Local\\LumasyncStudio.AIData");
const AI_ACK: PCWSTR = w!("Local\\LumasyncStudio.AIAck");
const AI_LOCK: PCWSTR = w!("Local\\LumasyncStudio.AILock");

// The hook only transfers sanitized metadata. Never start a GUI or wait on the UI thread.
pub fn send_ai(msg: crate::work::Message) -> Result<(), String> {
    use windows::Win32::Foundation::WAIT_ABANDONED;
    use windows::Win32::System::Threading::{ReleaseMutex, ResetEvent, WaitForSingleObject};
    let dest = open(AI).map_err(|e| e.to_string())?;
    let lock = unsafe {
        OwnedHandle::from_raw_handle(CreateMutexW(None, false, AI_LOCK).map_err(|e| e.to_string())?.0)
    };
    let h = HANDLE(lock.as_raw_handle());
    let wait = unsafe { WaitForSingleObject(h, 350) };
    if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED { return Err("busy".into()); }
    let result = (|| {
        let ack = event(AI_ACK).map_err(|e| e.to_string())?;
        let handle = HANDLE(ack.as_raw_handle());
        unsafe { ResetEvent(handle) }.map_err(|e| e.to_string())?;
        let map = mapping(AI_DATA).map_err(|e| e.to_string())?;
        let mut buf = [0; CAPACITY];
        serde_json::to_writer(&mut buf[..], &msg).map_err(|e| e.to_string())?;
        transfer(&map, &mut buf, true)?;
        unsafe {
            SetEvent(HANDLE(dest.as_raw_handle())).map_err(|e| e.to_string())?;
            WaitForSingleObject(handle, 350);
        }
        Ok(())
    })();
    unsafe { let _ = ReleaseMutex(h); }
    result
}

fn read_ai(app: &AppHandle) {
    let mut buf = [0; CAPACITY];
    if let Ok(map) = mapping(AI_DATA) {
        if transfer(&map, &mut buf, false).is_err() { return; }
    }
    if let Ok(ack) = open(AI_ACK) {
        unsafe { let _ = SetEvent(HANDLE(ack.as_raw_handle())); }
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    if let Ok(msg) = serde_json::from_slice(&buf[..end]) {
        crate::receive_ai(app, msg);
    }
}

pub fn listen(app: AppHandle) -> windows::core::Result<()> {
    let events = [event(SHOW)?, event(QUIT)?, event(STATUS)?, event(DIAGNOSE)?, event(AI)?];
    std::thread::spawn(move || {
        let handles = events.each_ref().map(|e| HANDLE(e.as_raw_handle()));
        loop {
            let index = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0;
            if index >= WAIT_OBJECT_0.0 + handles.len() as u32 {
                log_startup_error("等待窗口控制命令失败");
                break;
            }
            if index == WAIT_OBJECT_0.0 + 4 {
                read_ai(&app);
                continue;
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
                    } else if index == WAIT_OBJECT_0.0 + 1 {
                        request_user_quit(&ui);
                    } else if let Err(e) = reply(&ui, index == WAIT_OBJECT_0.0 + 3) {
                        log_startup_error(&format!("状态查询失败：{e}"));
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
    Status,
    Diagnose,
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
            "--status" => Control::Status,
            "--diagnose" => Control::Diagnose,
            _ => continue,
        };
        if args.len() != 1 {
            return Err("请单独使用 --show、--quit、--restart、--status 或 --diagnose".into());
        }
        control = Some(action);
    }
    Ok(control)
}

pub fn run(control: Control) -> Result<(), String> {
    let running = || acquire().map(|h| h.is_none()).map_err(|e| {
        format!("无法访问当前会话的程序实例 · {e}\n{}", crate::portable::LOCATION_HINT)
    });
    if matches!(control, Control::Status | Control::Diagnose) {
        let detailed = control == Control::Diagnose;
        let report = if running()? {
            query(detailed)?
        } else {
            crate::diagnostics::report(None, detailed)
        };
        return print_report(&report);
    }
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
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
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
        assert_eq!(parse(&["--status".into()]), Ok(Some(Control::Status)));
        assert_eq!(parse(&["--diagnose".into()]), Ok(Some(Control::Diagnose)));
        assert!(parse(&["--diagnose".into(), "--quit".into()]).is_err());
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
    fn reply_mapping_has_no_residual_data_between_requests() {
        let name = w!("Local\\LumasyncStudio.Reply.Test");
        let one = mapping(name).unwrap();
        let two = mapping(name).unwrap();
        let mut input = [0; CAPACITY];
        input[..5].copy_from_slice(b"hello");
        let mut output = [0xff; CAPACITY];
        transfer(&one, &mut input, true).unwrap();
        transfer(&two, &mut output, false).unwrap();
        assert!(input == output);
        input.fill(0);
        transfer(&one, &mut input, true).unwrap();
        transfer(&two, &mut output, false).unwrap();
        assert!(input == output);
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
