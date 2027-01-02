//! 機械を眠らせる（スリープ。休止状態にはしない）。

use windows::Win32::System::Power::SetSuspendState;

/// 眠らせる。戻るのは起きた後。
pub fn sleep_now() -> bool {
    // 休止状態にしない・ほかのアプリに断らせる・起こす出来事（WoL）を止めない
    let r = unsafe { SetSuspendState(0, 0, 0) };
    r != 0
}
