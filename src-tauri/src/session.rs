use super::{mpsc, ReminderCommand};
use std::sync::OnceLock;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    },
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{WM_NCDESTROY, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK},
    },
};

static COMMANDS: OnceLock<mpsc::UnboundedSender<ReminderCommand>> = OnceLock::new();

// Install on the main window's UI thread. The window stays alive in the tray.
pub fn register(window: &tauri::Window, sender: mpsc::UnboundedSender<ReminderCommand>) -> bool {
    let Ok(handle) = window.hwnd() else { return false };
    COMMANDS.get_or_init(|| sender);
    let hwnd = HWND(handle.0);
    unsafe {
        if !SetWindowSubclass(hwnd, Some(session_proc), 1, 0).as_bool() {
            return false;
        }
        if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_err() {
            let _ = RemoveWindowSubclass(hwnd, Some(session_proc), 1);
            return false;
        }
    }
    true
}

unsafe extern "system" fn session_proc(
    hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, id: usize, _: usize,
) -> LRESULT {
    if message == WM_WTSSESSION_CHANGE {
        let event = wparam.0 as u32;
        if matches!(event, WTS_SESSION_LOCK | WTS_SESSION_UNLOCK) {
            if let Some(sender) = COMMANDS.get() {
                let _ = sender.send(ReminderCommand::SessionLocked(event == WTS_SESSION_LOCK));
            }
        }
    } else if message == WM_NCDESTROY {
        let _ = WTSUnRegisterSessionNotification(hwnd);
        let _ = RemoveWindowSubclass(hwnd, Some(session_proc), id);
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}
