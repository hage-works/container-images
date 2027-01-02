//! 電源の要求：扉を開けている間と機械が使う間は、Windows に眠らないよう頼む。

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
};
use windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
use windows::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};
use windows::core::PWSTR;

use super::wide;

/// 眠らないよう頼む印（powercfg /requests に理由が出る）。落とすと頼みを外して閉じる。
pub struct StayAwake {
    handle: HANDLE,
    set: bool,
}

impl StayAwake {
    pub fn new(reason: &str) -> windows::core::Result<Self> {
        let mut text = wide(reason);
        let ctx = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(text.as_mut_ptr()),
            },
        };
        let handle = unsafe { PowerCreateRequest(&ctx) }?;
        Ok(StayAwake { handle, set: false })
    }

    /// 頼むか外すか。同じ値を続けて渡しても 1 回だけ効く。
    pub fn want(&mut self, awake: bool) -> windows::core::Result<()> {
        if awake != self.set {
            unsafe {
                if awake {
                    PowerSetRequest(self.handle, PowerRequestSystemRequired)?;
                } else {
                    PowerClearRequest(self.handle, PowerRequestSystemRequired)?;
                }
            }
            self.set = awake;
        }
        Ok(())
    }
}

impl Drop for StayAwake {
    fn drop(&mut self) {
        let _ = self.want(false);
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 眠らない頼みを出して外せる() {
        let mut s = StayAwake::new("occupancy-gate のテスト").unwrap();
        s.want(true).unwrap();
        s.want(true).unwrap();
        s.want(false).unwrap();
    }
}
