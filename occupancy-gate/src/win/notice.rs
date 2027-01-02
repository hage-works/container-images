//! 扉：全部のディスプレイを覆う最前面の案内の窓と、低レベルのキーボードフック。
//!
//! 窓とフックは専用の画面のスレッドが持つ（低レベルのフックは、入れたスレッドがメッセージを回さないと届かない）。
//! 常駐の本体は [`Notice::send`] で頼み、画面のスレッドは 1 秒おきに次を繰り返す：
//! - 案内を最前面に戻す（タスクマネージャーなどで前面から外されたら戻し、外された回数を数える）。
//! - ディスプレイの数と位置が変わったら、全部に案内を出し直す（遠隔の画面の道具が足す仮想ディスプレイ）。
//! - 30 秒おきにフックを入れ直す（フックは時間内に返さないと「silently removed」される）。
//!
//! 「復旧に入る」で理由が書かれたら、[`Notice::events`] に知らせる。

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOHSCROLL, GetForegroundWindow, GetMessageW, GetWindowTextLengthW,
    GetWindowTextW, HC_ACTION, HHOOK, HMENU, HWND_TOPMOST, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, MSG,
    PostThreadMessageW, RegisterClassExW, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW, SetWindowsHookExW,
    ShowWindow, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CHILD,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use super::{display, wide};
use crate::keys::{self, KeyEvent};
use crate::screen::Rect;

/// 画面のスレッドへの頼み。
#[derive(Debug)]
pub enum Command {
    /// 案内を出して、フックでキーを落とす。文字は案内の本文。
    Close(String),
    /// 案内を消して、キーを通す。`corner` があれば、画面の隅に小さな知らせを出す（復旧中・期限が近いとき）。
    /// `leave` なら、知らせに「復旧を終える」を置く。
    Open { corner: Option<String>, leave: bool },
    /// 画面のスレッドを終える。
    Quit,
}

/// 画面のスレッドからの知らせ。
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// 「復旧に入る」が押された。理由（空ではない）。
    EnterRecovery(String),
    /// 「復旧を終える」が押された。
    LeaveRecovery,
    /// 案内が前面から外されていたので戻した。
    Escaped,
}

/// 扉を閉めているか（フックが読む）。
static CLOSED: AtomicBool = AtomicBool::new(false);
static HOOK_INSTALLS: AtomicU32 = AtomicU32::new(0);
/// フックが見たキーの数（落としたものも数える。確かめの間に人が来たかを見る）。
static KEYS_SEEN: AtomicU32 = AtomicU32::new(0);

const ID_REASON: usize = 101;
const ID_ENTER: usize = 102;
const ID_LEAVE: usize = 103;
const TIMER_TICK: usize = 1;
const HOOK_REINSTALL_EVERY: u32 = 30;

pub struct Notice {
    thread_id: u32,
    tx: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Notice {
    /// 画面のスレッドを立てる。立てた直後は扉を閉めている（常駐は閉めた状態から始める）。
    pub fn start(first_text: &str) -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let (etx, erx) = mpsc::channel::<Event>();
        let (idtx, idrx) = mpsc::channel::<u32>();
        let first = first_text.to_string();
        let join = std::thread::spawn(move || ui_thread(rx, etx, idtx, first));
        let thread_id = idrx.recv().expect("画面のスレッドが番号を返す");
        Notice {
            thread_id,
            tx,
            events: erx,
            join: Some(join),
        }
    }

    pub fn send(&self, c: Command) {
        if self.tx.send(c).is_ok() {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_APP, WPARAM(0), LPARAM(0)) };
        }
    }

    /// フックを入れた回数（入れ直しを確かめる）。
    pub fn hook_installs() -> u32 {
        HOOK_INSTALLS.load(Ordering::Relaxed)
    }

    /// フックが見たキーの数（落としたキーも数える）。
    pub fn keys_seen() -> u32 {
        KEYS_SEEN.load(Ordering::Relaxed)
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        KEYS_SEEN.fetch_add(1, Ordering::Relaxed);
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let ev = KeyEvent {
            vk: k.vkCode,
            alt: (k.flags.0 & LLKHF_ALTDOWN.0) != 0,
            ctrl: unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) } < 0,
        };
        if keys::should_drop(CLOSED.load(Ordering::Relaxed), ev) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

struct Ui {
    text: String,
    windows: Vec<HWND>,
    reason: Option<HWND>,
    shown_on: Vec<Rect>,
    events: mpsc::Sender<Event>,
    hook: Option<HHOOK>,
    ticks: u32,
    instance: HINSTANCE,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn install_hook(ui: &mut Ui) {
    if let Some(h) = ui.hook.take() {
        let _ = unsafe { UnhookWindowsHookEx(h) };
    }
    if let Ok(h) = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(ui.instance), 0) } {
        ui.hook = Some(h);
        HOOK_INSTALLS.fetch_add(1, Ordering::Relaxed);
    }
}

fn destroy_windows(ui: &mut Ui) {
    for h in ui.windows.drain(..) {
        let _ = unsafe { DestroyWindow(h) };
    }
    ui.reason = None;
    ui.shown_on.clear();
}

fn child(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    r: (i32, i32, i32, i32),
    id: usize,
    inst: HINSTANCE,
) -> Option<HWND> {
    let t = wide(text);
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(t.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
            r.0,
            r.1,
            r.2,
            r.3,
            Some(parent),
            Some(HMENU(id as _)),
            Some(inst),
            None,
        )
    }
    .ok()
}

fn show_windows(ui: &mut Ui) {
    destroy_windows(ui);
    let monitors = display::monitors();
    for (i, m) in monitors.iter().enumerate() {
        let Ok(h) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
                w!("occupancy-gate-notice"),
                w!("この機械は占有してから使ってください"),
                WS_POPUP,
                m.left,
                m.top,
                m.right - m.left,
                m.bottom - m.top,
                None,
                None,
                Some(ui.instance),
                None,
            )
        }) else {
            continue;
        };
        let width = m.right - m.left;
        let _ = child(
            h,
            w!("STATIC"),
            &ui.text,
            0,
            (40, 40, width - 80, 400),
            0,
            ui.instance,
        );
        // 「復旧に入る」は 1 つ目のディスプレイだけに置く
        if i == 0 {
            ui.reason = child(
                h,
                w!("EDIT"),
                "",
                WS_BORDER.0 | ES_AUTOHSCROLL as u32,
                (40, 480, width - 360, 32),
                ID_REASON,
                ui.instance,
            );
            let _ = child(
                h,
                w!("BUTTON"),
                "復旧に入る",
                BS_PUSHBUTTON as u32,
                (width - 300, 480, 260, 32),
                ID_ENTER,
                ui.instance,
            );
        }
        let _ = unsafe { ShowWindow(h, SW_SHOW) };
        ui.windows.push(h);
    }
    ui.shown_on = monitors;
    raise(ui);
}

/// 1 つ目のディスプレイの右上に、最前面の小さな知らせを出す（キーは落とさない）。
fn show_corner(ui: &mut Ui, text: &str, leave: bool) {
    let Some(m) = display::monitors().first().copied() else {
        return;
    };
    let (w_, h_) = (460, if leave { 150 } else { 100 });
    let Ok(h) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
            w!("occupancy-gate-notice"),
            w!("占有の知らせ"),
            WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0),
            m.right - w_ - 16,
            m.top + 16,
            w_,
            h_,
            None,
            None,
            Some(ui.instance),
            None,
        )
    }) else {
        return;
    };
    let _ = child(
        h,
        w!("STATIC"),
        text,
        0,
        (12, 12, w_ - 24, 60),
        0,
        ui.instance,
    );
    if leave {
        let _ = child(
            h,
            w!("BUTTON"),
            "復旧を終える",
            BS_PUSHBUTTON as u32,
            (w_ - 212, 90, 200, 32),
            ID_LEAVE,
            ui.instance,
        );
    }
    let _ = unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
    ui.windows.push(h);
}

fn raise(ui: &Ui) {
    for &h in &ui.windows {
        let _ = unsafe {
            SetWindowPos(
                h,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE
                    | SWP_SHOWWINDOW
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
            )
        };
    }
}

fn on_tick(ui: &mut Ui) {
    ui.ticks += 1;
    if ui.ticks.is_multiple_of(HOOK_REINSTALL_EVERY) {
        install_hook(ui);
    }
    if !CLOSED.load(Ordering::Relaxed) {
        return;
    }
    if display::monitors() != ui.shown_on {
        show_windows(ui);
        return;
    }
    let fg = unsafe { GetForegroundWindow() };
    if !ui.windows.contains(&fg) && !ui.windows.is_empty() {
        raise(ui);
        let _ = unsafe { SetForegroundWindow(ui.windows[0]) };
        let _ = ui.events.send(Event::Escaped);
    }
}

fn on_command(ui: &mut Ui, command: Command) -> bool {
    match command {
        Command::Close(text) => {
            ui.text = text;
            CLOSED.store(true, Ordering::Relaxed);
            show_windows(ui);
        }
        Command::Open { corner, leave } => {
            CLOSED.store(false, Ordering::Relaxed);
            destroy_windows(ui);
            if let Some(text) = corner {
                show_corner(ui, &text, leave);
            }
        }
        Command::Quit => return false,
    }
    true
}

fn read_reason(h: HWND) -> String {
    let n = unsafe { GetWindowTextLengthW(h) }.max(0) as usize;
    let mut buf = vec![0u16; n + 1];
    let got = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..got]).trim().to_string()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Alt+F4 などで閉じさせない（閉じるのは常駐の頼みだけ）
        WM_CLOSE => LRESULT(0),
        WM_COMMAND if (wp.0 & 0xffff) == ID_ENTER => {
            UI.with(|cell| {
                if let Some(ui) = cell.borrow_mut().as_mut()
                    && let Some(r) = ui.reason
                {
                    let reason = read_reason(r);
                    if reason.is_empty() {
                        let _ = unsafe {
                            SetWindowTextW(r, w!("理由を書いてから押してください"))
                        };
                    } else {
                        let _ = ui.events.send(Event::EnterRecovery(reason));
                    }
                }
            });
            LRESULT(0)
        }
        WM_COMMAND if (wp.0 & 0xffff) == ID_LEAVE => {
            UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    let _ = ui.events.send(Event::LeaveRecovery);
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn ui_thread(
    rx: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
    id: mpsc::Sender<u32>,
    first: String,
) {
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map(Into::into)
        .unwrap_or_default();
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: w!("occupancy-gate-notice"),
        hbrBackground: HBRUSH(unsafe { GetStockObject(WHITE_BRUSH) }.0),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&class) };
    let mut ui = Ui {
        text: first,
        windows: Vec::new(),
        reason: None,
        shown_on: Vec::new(),
        events,
        hook: None,
        ticks: 0,
        instance,
    };
    install_hook(&mut ui);
    CLOSED.store(true, Ordering::Relaxed);
    show_windows(&mut ui);
    UI.with(|c| *c.borrow_mut() = Some(ui));
    unsafe { SetTimer(None, TIMER_TICK, 1000, None) };
    let _ = id.send(unsafe { GetCurrentThreadId() });

    let mut msg = MSG::default();
    'outer: while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if msg.hwnd.is_invalid() && msg.message == WM_APP {
            while let Ok(c) = rx.try_recv() {
                let go = UI.with(|cell| {
                    cell.borrow_mut()
                        .as_mut()
                        .map(|ui| on_command(ui, c))
                        .unwrap_or(false)
                });
                if !go {
                    break 'outer;
                }
            }
            continue;
        }
        if msg.hwnd.is_invalid() && msg.message == WM_TIMER {
            UI.with(|cell| {
                if let Some(ui) = cell.borrow_mut().as_mut() {
                    on_tick(ui);
                }
            });
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    UI.with(|cell| {
        if let Some(mut ui) = cell.borrow_mut().take() {
            destroy_windows(&mut ui);
            if let Some(h) = ui.hook.take() {
                let _ = unsafe { UnhookWindowsHookEx(h) };
            }
        }
    });
    CLOSED.store(false, Ordering::Relaxed);
}
