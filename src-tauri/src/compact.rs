//! A small, non-activating reminder without a WebView. All calls run on the UI thread.
use std::cell::RefCell;
use windows::{
    core::w,
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, WPARAM},
        Graphics::Gdi::{CreateFontW, DeleteObject, HFONT, HGDIOBJ},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetWindowLongW, SendMessageW,
            SetLayeredWindowAttributes, ShowWindow, GWL_EXSTYLE, LWA_ALPHA, SW_SHOWNOACTIVATE,
            WINDOW_STYLE, WM_SETFONT, WS_BORDER, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
        },
    },
};

struct Banner {
    hwnd: HWND,
    font: HFONT,
}

impl Drop for Banner {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if self.font.0 != 0 {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
        }
    }
}

thread_local! {
    static BANNER: RefCell<Option<Banner>> = const { RefCell::new(None) };
}

pub fn hide() {
    BANNER.with(|slot| drop(slot.take()));
}

pub fn show((x, y, width, height): (i32, i32, u32, u32), scale: f64) -> bool {
    hide();
    let px = |value: f64| (value * scale).round() as i32;
    let w = px(400.0).min(width as i32);
    let h = px(56.0);
    // SS_CENTER | SS_CENTERIMAGE for a single centered line of text.
    let centered = WINDOW_STYLE(0x0001 | 0x0200);
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            w!("STATIC"),
            w!("该起身活动了    ·    右键托盘图标，选择“下一次”"),
            WS_POPUP | WS_BORDER | centered,
            x + (width as i32 - w) / 2,
            y + (height as i32 - h - px(24.0)).max(0),
            w, h, None, None, None, None,
        );
        if hwnd.0 == 0 {
            return false;
        }
        let mut banner = Banner { hwnd, font: HFONT::default() };
        if !super::has_click_through_styles(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32)
            || SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).is_err()
        {
            return false;
        }
        banner.font = CreateFontW(
            -px(16.0), 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 0, 0, w!("Microsoft YaHei UI"),
        );
        if banner.font.0 != 0 {
            SendMessageW(hwnd, WM_SETFONT, WPARAM(banner.font.0 as usize), LPARAM(0));
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        BANNER.with(|slot| slot.replace(Some(banner)));
        true
    }
}
