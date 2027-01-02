//! ディスプレイと窓の四角を集める。覆っているかの判定は crate::screen に任せる。

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, WS_EX_TOPMOST,
};
use windows::core::BOOL;

use crate::screen::{self, Rect};

fn rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

unsafe extern "system" fn on_monitor(_: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> BOOL {
    let out = unsafe { &mut *(data.0 as *mut Vec<Rect>) };
    out.push(rect(unsafe { *r }));
    true.into()
}

/// つながっている全部のディスプレイ（遠隔の画面の道具が足す仮想ディスプレイを含む）。
pub fn monitors() -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(on_monitor),
            LPARAM(&mut out as *mut Vec<Rect> as isize),
        )
    };
    out
}

struct Search {
    pid: u32,
    found: Vec<Rect>,
}

unsafe extern "system" fn on_window(hwnd: HWND, data: LPARAM) -> BOOL {
    let s = unsafe { &mut *(data.0 as *mut Search) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == s.pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        let mut r = RECT::default();
        if ex & WS_EX_TOPMOST.0 != 0 && unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
            s.found.push(rect(r));
        }
    }
    true.into()
}

/// そのプロセスの、見えていて最前面の窓の四角。
pub fn topmost_windows_of(pid: u32) -> Vec<Rect> {
    let mut s = Search {
        pid,
        found: Vec::new(),
    };
    let _ = unsafe { EnumWindows(Some(on_window), LPARAM(&mut s as *mut Search as isize)) };
    s.found
}

/// そのプロセスの最前面の窓が、全部のディスプレイを覆っているか。
pub fn covers_all(pid: u32) -> bool {
    screen::covers_all(&monitors(), &topmost_windows_of(pid))
}
