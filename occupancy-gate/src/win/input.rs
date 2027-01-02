//! 人の操作：最後のキーボード・マウスの入力と、コントローラー（XInput。遠隔で遊ぶ道具の仮想コントローラーを含む）の動き。
//! 扉の判定には使わず、注記 last-used にだけ使う。

use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, LASTINPUTINFO, SendInput, VK_F24,
};
use windows::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};

/// 最後のキーボード・マウスの入力からのミリ秒（このセッションの中だけ読める）。
pub fn keyboard_mouse_idle_ms() -> u32 {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return u32::MAX;
    }
    // どちらも 32 ビットで 49.7 日ごとに一巡するので、差を取る
    unsafe { GetTickCount() }.wrapping_sub(info.dwTime)
}

/// コントローラーの状態の番号（動かすたびに変わる）。つながっている 4 つまでの番号を並べる。
pub fn controller_packets() -> [Option<u32>; 4] {
    let mut out = [None; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        let mut s = XINPUT_STATE::default();
        if unsafe { XInputGetState(i as u32, &mut s) } == 0 {
            *slot = Some(s.dwPacketNumber);
        }
    }
    out
}

/// 確かめ用に、キーを 1 回押して離したことにする（F24。ふつうのキーボードに無く、アプリの操作に割り当てられていないキー）。
/// 低レベルのキーボードフックは、送った入力も人の入力と同じ道で受け取る（印 LLKHF_INJECTED が付くだけ）。
/// 送れた入力の数を返す（2 なら押して離した）。
pub fn press_test_key() -> u32 {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_F24,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 入力からの時間を読める() {
        // 実行機は人が触らないので、値があることだけを確かめる
        let _ = keyboard_mouse_idle_ms();
        let _ = controller_packets();
    }
}
