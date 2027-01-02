//! 端末：実行ファイルは窓を持たない作り（GUI のサブシステム）なので、端末から流したときだけ親の端末につなぐ。

use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
};

/// 標準出力が端末にも管にも向いていなければ、親の端末につなぐ（親が端末でなければ何もしない）。
pub fn attach_parent() {
    let has_out =
        unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
    if !has_out {
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}
