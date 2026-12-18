#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use tauri::{
    CustomMenuItem, Manager, SystemTray, SystemTrayEvent, SystemTrayMenu, SystemTrayMenuItem,
    WindowBuilder, WindowUrl,
};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep_until, Instant};

#[cfg(windows)]
mod session;
#[cfg(windows)]
mod compact;

#[cfg(windows)]
use windows::Win32::System::StationsAndDesktops::{OpenInputDesktop, CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_ACCESS_FLAGS};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MONITORINFO, HDC, HMONITOR};
#[cfg(windows)]
use windows::Win32::Foundation::{RECT, LPARAM, BOOL};

#[cfg(windows)]
fn is_locked() -> bool {
    unsafe {
        // MAXIMUM_ALLOWED is 0x02000000
        let result = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x02000000));
        if let Ok(handle) = result {
            let _ = CloseDesktop(handle);
            false
        } else {
            true
        }
    }
}

#[cfg(not(windows))]
fn is_locked() -> bool {
    false
}

#[cfg(windows)]
unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _lprect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let target_rect = &*(lparam.0 as *const RECT);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmonitor, &mut mi).0 != 0 {
        if mi.rcMonitor.left == target_rect.left && mi.rcMonitor.top == target_rect.top {
            let result = &mut *((lparam.0 as *mut RECT).offset(1));
            *result = mi.rcWork;
            return BOOL(0);
        }
    }
    BOOL(1)
}

#[cfg(windows)]
fn get_work_area(x: i32, y: i32, width: u32, height: u32) -> Option<(i32, i32, u32, u32)> {
    unsafe {
        let mut rects = [
            RECT { left: x, top: y, right: x + width as i32, bottom: y + height as i32 },
            RECT::default(),
        ];
        EnumDisplayMonitors(None, None, Some(monitor_enum_proc), LPARAM(rects.as_mut_ptr() as isize));
        let work = rects[1];
        if work.right > work.left && work.bottom > work.top {
            Some((work.left, work.top, (work.right - work.left) as u32, (work.bottom - work.top) as u32))
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
fn get_work_area(_x: i32, _y: i32, _width: u32, _height: u32) -> Option<(i32, i32, u32, u32)> {
    None
}

enum ReminderCommand {
    // Tray actions reuse the most recent interval.
    Start { minutes: Option<u64> },
    Stop,
    ShowCompact,
    SessionLocked(bool),
    AlertReady(String),
    GetStatus(oneshot::Sender<ReminderStatus>),
}

struct ReminderCommands {
    sender: mpsc::UnboundedSender<ReminderCommand>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Counting(Option<u64>),
    Overlay,
    Compact,
}

#[derive(serde::Serialize)]
struct ReminderStatus {
    next_timestamp: Option<u64>,
    pending: bool,
}

impl Phase {
    fn status(self) -> ReminderStatus {
        match self {
            Self::Counting(next_timestamp) => ReminderStatus { next_timestamp, pending: false },
            Self::Overlay | Self::Compact => ReminderStatus { next_timestamp: None, pending: true },
        }
    }
}

struct ReminderRun {
    id: u64,
    elapsed: u64,
    phase: Phase,
    tick_at: Instant,
}

const TICK_INTERVAL: Duration = Duration::from_secs(1);

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or(std::time::Duration::ZERO)
        .as_secs()
}

fn update_tray(app_handle: &tauri::AppHandle, running: bool, alert_shown: bool) {
    let tray = app_handle.tray_handle();
    let _ = tray.get_item("start").set_enabled(!running);
    let _ = tray.get_item("stop").set_enabled(running);
    let _ = tray.get_item("next").set_enabled(alert_shown);
}

async fn run_reminders(
    app_handle: tauri::AppHandle,
    mut commands: mpsc::UnboundedReceiver<ReminderCommand>,
    notifications: bool,
) {
    // One task owns both the countdown and every alert window operation.
    let mut run: Option<ReminderRun> = None;
    let mut run_id = 0;
    let mut minutes = 45u64;
    let mut locked = is_locked();

    loop {
        let command = if let Some(active) = run.as_mut().filter(|active| {
            !notifications || (!locked && active.phase != Phase::Compact)
        }) {
            tokio::select! {
                biased;
                command = commands.recv() => command,
                _ = sleep_until(active.tick_at) => {
                    active.tick_at = Instant::now() + TICK_INTERVAL;
                    if !notifications && is_locked() != locked {
                        Some(ReminderCommand::SessionLocked(!locked))
                    } else {
                        if locked || active.phase == Phase::Compact {
                            continue;
                        }
                        if active.phase == Phase::Overlay {
                            if overlays_safe(&app_handle, active.id) {
                                continue;
                            }
                        } else {
                            active.elapsed += 1;
                            if active.elapsed < minutes.saturating_mul(60) {
                                continue;
                            }
                            if create_alerts(&app_handle, active.id) {
                                active.phase = Phase::Overlay;
                                update_tray(&app_handle, true, true);
                                let _ = app_handle.emit_all("reminder-time-changed", ());
                                continue;
                            }
                        }
                        Some(ReminderCommand::ShowCompact)
                    }
                }
            }
        } else {
            commands.recv().await
        };

        match command {
            Some(ReminderCommand::Start { minutes: new_minutes }) => {
                close_alerts(&app_handle);
                minutes = new_minutes.unwrap_or(minutes);
                run_id += 1;
                run = Some(ReminderRun {
                    id: run_id,
                    elapsed: 0,
                    phase: Phase::Counting((!locked).then(|| now_secs().saturating_add(minutes.saturating_mul(60)))),
                    tick_at: Instant::now() + TICK_INTERVAL,
                });
                update_tray(&app_handle, true, false);
                let _ = app_handle.emit_all(
                    "reminder-started",
                    serde_json::json!({ "minutes": minutes, "fromTray": new_minutes.is_none() }),
                );
            }
            Some(ReminderCommand::SessionLocked(value)) => {
                if locked == value {
                    continue;
                }
                locked = value;
                let Some(active) = run.as_mut() else { continue };
                if locked {
                    // Invalidate any pending AlertReady from the previous round.
                    run_id += 1;
                    active.id = run_id;
                    active.elapsed = 0;
                    active.phase = Phase::Counting(None);
                    close_alerts(&app_handle);
                    update_tray(&app_handle, true, false);
                } else {
                    active.tick_at = Instant::now() + TICK_INTERVAL;
                    active.phase = Phase::Counting(Some(now_secs().saturating_add(minutes.saturating_mul(60))));
                }
                let _ = app_handle.emit_all("reminder-time-changed", ());
            }
            Some(ReminderCommand::Stop) => {
                run = None;
                close_alerts(&app_handle);
                update_tray(&app_handle, false, false);
                let _ = app_handle.emit_all("reminder-stopped", ());
            }
            Some(ReminderCommand::GetStatus(reply)) => {
                let phase = run.as_ref().map_or(Phase::Counting(None), |active| active.phase);
                let _ = reply.send(phase.status());
            }
            Some(action @ (ReminderCommand::AlertReady(_) | ReminderCommand::ShowCompact)) => {
                let Some(active) = run.as_mut() else { continue };
                if let ReminderCommand::AlertReady(label) = action {
                    // A closing WebView may still deliver a readiness message.
                    if active.phase != Phase::Overlay || !label.starts_with(&alert_prefix(active.id)) {
                        continue;
                    }
                    if let Some(window) = app_handle.get_window(&label) {
                        if !low_commit_headroom() && click_through(&window) && window.show().is_ok() {
                            continue;
                        }
                    }
                }

                // Switching presentation must not acknowledge the reminder.
                active.phase = Phase::Compact;
                close_alerts(&app_handle);
                show_compact(&app_handle);
                update_tray(&app_handle, true, true);
                let _ = app_handle.emit_all("reminder-time-changed", ());
            }
            None => break,
        }
    }
}

const REMINDER_UNAVAILABLE: &str = "Reminder task is unavailable";

#[tauri::command]
fn start_reminder(minutes: u64, state: tauri::State<ReminderCommands>) -> Result<(), &'static str> {
    state
        .sender
        .send(ReminderCommand::Start { minutes: Some(minutes) })
        .map_err(|_| REMINDER_UNAVAILABLE)
}

#[tauri::command]
fn stop_reminder(state: tauri::State<ReminderCommands>) -> Result<(), &'static str> {
    state.sender.send(ReminderCommand::Stop).map_err(|_| REMINDER_UNAVAILABLE)
}

#[tauri::command]
fn alert_ready(
    window: tauri::Window,
    state: tauri::State<ReminderCommands>,
) -> Result<(), &'static str> {
    state
        .sender
        .send(ReminderCommand::AlertReady(window.label().to_owned()))
        .map_err(|_| REMINDER_UNAVAILABLE)
}

#[tauri::command]
fn show_settings(app_handle: tauri::AppHandle) {
    if let Some(window) = app_handle.get_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    } else {
        let _ = WindowBuilder::new(
            &app_handle,
            "main",
            WindowUrl::App("index.html".into()),
        )
        .title("StandReminder")
        .inner_size(320.0, 480.0)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .center()
        .skip_taskbar(true)
        .build();
    }
}

fn alert_prefix(run_id: u64) -> String {
    format!("alert_{}_", run_id)
}

#[cfg(windows)]
fn low_commit_headroom() -> bool {
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let mut info = PERFORMANCE_INFORMATION::default();
    let size = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
    if unsafe { GetPerformanceInfo(&mut info, size) }.is_err() {
        return true;
    }
    below_commit_reserve(info.CommitLimit, info.CommitTotal, info.PageSize)
}

#[cfg(any(windows, test))]
fn below_commit_reserve(limit: usize, used: usize, page_size: usize) -> bool {
    if limit == 0 || page_size == 0 {
        return true;
    }
    // Keep up to 2 GiB free for other processes, capped at 10% on small systems.
    let reserve = (limit / 10).min(2 * 1024 * 1024 * 1024 / page_size);
    limit.saturating_sub(used) < reserve
}

#[cfg(not(windows))]
fn low_commit_headroom() -> bool {
    false
}

#[cfg(windows)]
fn click_through(window: &tauri::Window) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_EXSTYLE};
    // Tauri queues the style change. Check the actual HWND before showing it.
    let Ok(handle) = window.hwnd() else { return false };
    let style = unsafe { GetWindowLongW(HWND(handle.0), GWL_EXSTYLE) } as u32;
    has_click_through_styles(style)
}

#[cfg(windows)]
fn has_click_through_styles(style: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{WS_EX_LAYERED, WS_EX_TRANSPARENT};
    let required = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
    style & required == required
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_to_compact_keeps_reminder_pending_without_a_deadline() {
        for phase in [Phase::Overlay, Phase::Compact] {
            let status = phase.status();
            assert!(status.pending);
            assert_eq!(status.next_timestamp, None);
        }
        assert!(!Phase::Counting(None).status().pending);
        let restarted = Phase::Counting(Some(1234)).status();
        assert!(!restarted.pending);
        assert_eq!(restarted.next_timestamp, Some(1234));
    }

    #[test]
    fn reserve_is_capped_and_handles_exhaustion() {
        let gib = 1024 * 1024 * 1024 / 4096;
        assert!(!below_commit_reserve(45 * gib, 43 * gib, 4096));
        assert!(below_commit_reserve(45 * gib, 43 * gib + 1, 4096));
        assert!(!below_commit_reserve(8 * gib, 7 * gib, 4096));
        assert!(below_commit_reserve(8 * gib, 9 * gib, 4096));
        assert!(below_commit_reserve(0, 0, 0));
    }

    #[cfg(windows)]
    #[test]
    fn require_both_click_through_flags() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_EX_LAYERED, WS_EX_TRANSPARENT};
        assert!(!has_click_through_styles(0));
        assert!(!has_click_through_styles(WS_EX_LAYERED.0));
        assert!(!has_click_through_styles(WS_EX_TRANSPARENT.0));
        assert!(has_click_through_styles(WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0));
    }
}

#[cfg(not(windows))]
fn click_through(_: &tauri::Window) -> bool {
    true
}

fn overlays_safe(app: &tauri::AppHandle, run_id: u64) -> bool {
    if low_commit_headroom() {
        return false;
    }
    let prefix = alert_prefix(run_id);
    let mut found = false;
    for (label, window) in app.windows() {
        if label.starts_with(&prefix) {
            if !click_through(&window) {
                return false;
            }
            found = true;
        }
    }
    found
}

fn create_alerts(app_handle: &tauri::AppHandle, run_id: u64) -> bool {
    let prefix = alert_prefix(run_id);
    let mut created = false;
    if let Some(main_window) = app_handle.get_window("main") {
        if let Ok(monitors) = main_window.available_monitors() {
            for (idx, monitor) in monitors.iter().enumerate() {
                if low_commit_headroom() {
                    return false;
                }
                let label = format!("{}{}", prefix, idx);
                let pos = monitor.position();
                let size = monitor.size();

                let (x, y, w, h) = if let Some(wa) = get_work_area(pos.x as i32, pos.y as i32, size.width, size.height) {
                    wa
                } else {
                    (pos.x as i32, pos.y as i32, size.width, size.height)
                };

                // Monitor bounds are physical pixels. Avoid allocating a scaled-up
                // WebView surface on high-DPI displays.
                let scale = monitor.scale_factor();
                let Ok(window) = WindowBuilder::new(
                    app_handle,
                    label,
                    WindowUrl::App("alert.html".into()),
                )
                .title("Alert")
                .position(x as f64 / scale, y as f64 / scale)
                .inner_size(w as f64 / scale, h as f64 / scale)
                .focused(false)
                .decorations(false)
                .transparent(true)
                .always_on_top(true)
                .skip_taskbar(true)
                .visible(false)
                .build()
                else { return false };
                if window.set_ignore_cursor_events(true).is_err()
                    || window.set_position(tauri::PhysicalPosition::new(x, y)).is_err()
                    || window.set_size(tauri::PhysicalSize::new(w, h)).is_err()
                {
                    return false;
                }
                created = true;
            }
        }
    }
    created
}

fn show_compact(app: &tauri::AppHandle) {
    #[cfg(windows)]
    if let Some(monitor) = app.get_window("main").and_then(|w| w.primary_monitor().ok().flatten()) {
        let pos = monitor.position();
        let size = monitor.size();
        let area = get_work_area(pos.x, pos.y, size.width, size.height)
            .unwrap_or((pos.x, pos.y, size.width, size.height));
        let scale = monitor.scale_factor();
        let handle = app.clone();
        if app.run_on_main_thread(move || {
            if !compact::show(area, scale) {
                send_notification(&handle);
            }
        }).is_ok() {
            return;
        }
    }
    send_notification(app);
}

// Even if the native banner fails, the tray still waits for "下一次".
fn send_notification(app: &tauri::AppHandle) {
    let identifier = app.config().tauri.bundle.identifier.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(err) = tauri::api::notification::Notification::new(&identifier)
            .title("站立提醒")
            .body("该站起来活动一下啦。右键托盘图标，选择“下一次”重新计时。")
            .show()
        {
            eprintln!("无法发送站立提醒：{err}");
        }
    });
}

fn close_alerts(app_handle: &tauri::AppHandle) {
    #[cfg(windows)]
    let _ = app_handle.run_on_main_thread(compact::hide);
    for (label, window) in app_handle.windows() {
        if label.starts_with("alert_") {
            let _ = window.hide();
            let _ = window.close();
        }
    }
}

#[tauri::command]
async fn get_reminder_status(app_handle: tauri::AppHandle) -> Result<ReminderStatus, &'static str> {
    let (reply, time) = oneshot::channel();
    app_handle
        .state::<ReminderCommands>()
        .sender
        .send(ReminderCommand::GetStatus(reply))
        .map_err(|_| REMINDER_UNAVAILABLE)?;
    time.await.map_err(|_| REMINDER_UNAVAILABLE)
}

fn main() {
    let show = CustomMenuItem::new("show".to_string(), "打开设置");
    let start = CustomMenuItem::new("start".to_string(), "启动提醒");
    let stop = CustomMenuItem::new("stop".to_string(), "停止提醒").disabled();
    let next = CustomMenuItem::new("next".to_string(), "下一次").disabled();
    let quit = CustomMenuItem::new("quit".to_string(), "退出程序");
    
    let tray_menu = SystemTrayMenu::new()
        .add_item(show)
        .add_native_item(SystemTrayMenuItem::Separator)
        .add_item(start)
        .add_item(stop)
        .add_item(next)
        .add_native_item(SystemTrayMenuItem::Separator)
        .add_item(quit);
        
    let tray = SystemTray::new().with_menu(tray_menu);
    let (sender, receiver) = mpsc::unbounded_channel();

    tauri::Builder::default()
        .manage(ReminderCommands { sender })
        .system_tray(tray)
        .on_system_tray_event(|app, event| match event {
            SystemTrayEvent::MenuItemClick { id, .. } => {
                match id.as_str() {
                    "quit" => {
                        std::process::exit(0);
                    }
                    "show" => {
                        show_settings(app.clone());
                    }
                    "start" | "next" => {
                        let _ = app
                            .state::<ReminderCommands>()
                            .sender
                            .send(ReminderCommand::Start { minutes: None });
                    }
                    "stop" => {
                        let _ = app.state::<ReminderCommands>().sender.send(ReminderCommand::Stop);
                    }
                    _ => {}
                }
            }
            SystemTrayEvent::LeftClick { .. } => {
                show_settings(app.clone());
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            start_reminder,
            stop_reminder,
            alert_ready,
            show_settings,
            get_reminder_status
        ])
        .setup(move |app| {
            #[cfg(windows)]
            let notifications = app.get_window("main").map_or(false, |window| {
                session::register(&window, app.state::<ReminderCommands>().sender.clone())
            });
            #[cfg(not(windows))]
            let notifications = false;
            tauri::async_runtime::spawn(run_reminders(app.handle(), receiver, notifications));
            // Initially show settings window
            show_settings(app.handle());
            Ok(())
        })
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| {
            #[cfg(windows)]
            {
                use windows::Win32::UI::WindowsAndMessaging::{
                    MessageBoxW, MB_OK, MB_ICONERROR,
                };
                use windows::core::HSTRING;
                let msg = HSTRING::from(format!("程序启动失败：{}\n\n请确认已安装 WebView2 Runtime。", e));
                let title = HSTRING::from("StandReminder 错误");
                unsafe {
                    MessageBoxW(None, &msg, &title, MB_OK | MB_ICONERROR);
                }
            }
            #[cfg(not(windows))]
            {
                eprintln!("error while running tauri application: {}", e);
            }
        });
}
