//! 時計：眠っている間は進まない時計（扉の判定、`Awake`）と、眠っている間も進む時計（復旧の上限、`Tick`）。
//! どちらも再起動で 0 から始まる。壁時計は使わない。

use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;

use crate::clock::Awake;
use crate::recovery::Tick;

/// 眠っている間は進まない時計（ミリ秒）。
/// QueryUnbiasedInterruptTime：「The unbiased interrupt-time count does not include time the system spends in sleep or hibernation.」
pub fn awake_now() -> Awake {
    let mut t: u64 = 0;
    // 100 ナノ秒の単位。失敗は Windows 7 より前だけ
    let _ = unsafe { QueryUnbiasedInterruptTime(&mut t) };
    Awake(t / 10_000)
}

/// 眠っている間も進む時計（ミリ秒）。
pub fn tick_now() -> Tick {
    Tick(unsafe { GetTickCount64() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 時計は戻らない() {
        let (a1, t1) = (awake_now(), tick_now());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let (a2, t2) = (awake_now(), tick_now());
        assert!(a2 > a1 && t2 > t1, "{a1:?} {a2:?} {t1:?} {t2:?}");
    }
}
