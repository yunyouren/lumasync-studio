//! Receive power changes even when the editor WebView has been destroyed.
use crate::broadcaster::{BroadcastCmd, BroadcastHandle};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{
    PowerRegisterSuspendResumeNotification, PowerSettingRegisterNotification,
    PowerSettingUnregisterNotification, PowerUnregisterSuspendResumeNotification,
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, POWERBROADCAST_SETTING,
};
use windows::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMECRITICAL, PBT_APMRESUMESUSPEND,
    PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE,
};

static BROADCAST: OnceLock<Weak<Mutex<Option<BroadcastHandle>>>> = OnceLock::new();
static DISPLAY: AtomicU8 = AtomicU8::new(255);
static SUSPENDING: AtomicBool = AtomicBool::new(false);

pub fn display_state() -> Option<u8> {
    let value = DISPLAY.load(Ordering::Acquire);
    (value <= 2).then_some(value)
}

pub fn should_blank(follow_display: bool) -> bool {
    SUSPENDING.load(Ordering::Acquire) || (follow_display && display_state() == Some(0))
}

unsafe extern "system" fn notify(_: *const c_void, event: u32, data: *const c_void) -> u32 {
    match event {
        PBT_POWERSETTINGCHANGE if !data.is_null() => {
            // Windows supplies a POWERBROADCAST_SETTING with a DWORD payload.
            let setting = data.cast::<POWERBROADCAST_SETTING>();
            if (*setting).PowerSetting != GUID_SESSION_DISPLAY_STATUS || (*setting).DataLength != 4
            {
                return 0;
            }
            let value = std::ptr::addr_of!((*setting).Data)
                .cast::<u32>()
                .read_unaligned();
            if value > 2 || DISPLAY.swap(value as u8, Ordering::AcqRel) == value as u8 {
                return 0;
            }
        }
        PBT_APMSUSPEND => SUSPENDING.store(true, Ordering::Release),
        PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL => {
            if !SUSPENDING.swap(false, Ordering::AcqRel) {
                return 0;
            }
        }
        _ => return 0,
    }
    // Never open a second serial connection or hold the broadcast lock while waiting.
    let Some(shared) = BROADCAST.get().and_then(Weak::upgrade) else {
        return 0;
    };
    let Some(tx) = shared
        .try_lock()
        .ok()
        .and_then(|g| g.as_ref().map(|h| h.tx.clone()))
    else {
        return 0;
    };
    if event == PBT_APMSUSPEND {
        let (done, ack) = mpsc::channel();
        if tx.send(BroadcastCmd::BeforeSleep(done)).is_ok() {
            let _ = ack.recv_timeout(std::time::Duration::from_millis(900));
        }
    } else if event == PBT_POWERSETTINGCHANGE {
        let _ = tx.send(BroadcastCmd::Refresh);
    } else {
        let _ = tx.send(BroadcastCmd::Resume);
    }
    0
}

pub struct Notifications {
    display: HPOWERNOTIFY,
    sleep: HPOWERNOTIFY,
}

impl Notifications {
    pub fn register(broadcast: &Arc<Mutex<Option<BroadcastHandle>>>) -> Self {
        let _ = BROADCAST.set(Arc::downgrade(broadcast));
        let mut params = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(notify),
            Context: std::ptr::null_mut(),
        };
        let recipient = HANDLE(std::ptr::from_mut(&mut params).cast());
        let mut display = std::ptr::null_mut();
        let mut sleep = std::ptr::null_mut();
        // Both APIs copy the callback and context. No window or borrowed context
        // needs to outlive registration. Keep both registration handles for teardown.
        unsafe {
            if let Err(err) = PowerSettingRegisterNotification(
                &GUID_SESSION_DISPLAY_STATUS,
                DEVICE_NOTIFY_CALLBACK,
                recipient,
                &mut display,
            )
            .ok()
            {
                crate::log_startup_error(&format!("注册显示状态通知失败：{err}"));
            }
            if let Err(err) = PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                recipient,
                &mut sleep,
            )
            .ok()
            {
                crate::log_startup_error(&format!("注册休眠通知失败：{err}"));
            }
        }
        Self {
            display: HPOWERNOTIFY(display as isize),
            sleep: HPOWERNOTIFY(sleep as isize),
        }
    }

    pub fn registered(&self) -> (bool, bool) {
        (!self.display.is_invalid(), !self.sleep.is_invalid())
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        unsafe {
            if !self.display.is_invalid() {
                let _ = PowerSettingUnregisterNotification(self.display);
            }
            if !self.sleep.is_invalid() {
                let _ = PowerUnregisterSuspendResumeNotification(self.sleep);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_sleep_signals_are_independent() {
        #[repr(C)]
        struct DisplayEvent {
            id: windows::core::GUID,
            length: u32,
            value: u32,
        }
        let display = |value| {
            let data = DisplayEvent {
                id: GUID_SESSION_DISPLAY_STATUS,
                length: 4,
                value,
            };
            unsafe {
                notify(
                    std::ptr::null(),
                    PBT_POWERSETTINGCHANGE,
                    std::ptr::from_ref(&data).cast(),
                )
            };
        };
        let power = |event| unsafe { notify(std::ptr::null(), event, std::ptr::null()) };
        display(0);
        assert!(should_blank(true));
        assert!(!should_blank(false));
        power(PBT_APMSUSPEND);
        assert!(should_blank(false));
        display(1);
        assert!(should_blank(true));
        display(0);
        power(PBT_APMRESUMEAUTOMATIC);
        assert!(should_blank(true));
        assert!(!should_blank(false));
        display(3);
        assert!(should_blank(true));
        display(2);
        assert!(!should_blank(true));
        display(1);
        assert!(!should_blank(true));
        DISPLAY.store(255, Ordering::Release);
    }

    #[test]
    #[ignore = "requires a Windows interactive session; does not change power settings"]
    fn live_power_notifications() {
        let shared = Arc::new(Mutex::new(None));
        let guard = Notifications::register(&shared);
        assert_eq!(guard.registered(), (true, true));
        for _ in 0..30 {
            if display_state().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        println!("session display state: {:?}", display_state());
        assert!(display_state().is_some());
    }
}
