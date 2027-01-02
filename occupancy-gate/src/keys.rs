//! 扉を閉めている間に、低レベルのキーボードフックで落とすキーの決まり。
//!
//! 落とすのは、案内の窓の外に出るキーだけ（Win キー・Alt+Tab・Alt+Esc・Ctrl+Esc・Alt+F4・Alt+Space）。
//! ほかのキーは通す（案内の窓の「復旧に入る」の理由を打てるように）。Ctrl+Alt+Del はフックに届かない。

/// 仮想キーのコード（Win32 の VK_*）。
pub mod vk {
    pub const TAB: u32 = 0x09;
    pub const ESCAPE: u32 = 0x1B;
    pub const SPACE: u32 = 0x20;
    pub const LWIN: u32 = 0x5B;
    pub const RWIN: u32 = 0x5C;
    pub const F4: u32 = 0x73;
}

/// フックに届いた 1 回のキーの出来事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub vk: u32,
    /// Alt が押されている（KBDLLHOOKSTRUCT の flags の LLKHF_ALTDOWN）。
    pub alt: bool,
    /// Ctrl が押されている（GetAsyncKeyState で調べる）。
    pub ctrl: bool,
}

/// 扉を閉めている間に、このキーを落とすか。
pub fn should_drop(closed: bool, k: KeyEvent) -> bool {
    if !closed {
        return false;
    }
    match k.vk {
        vk::LWIN | vk::RWIN => true,
        vk::TAB | vk::F4 | vk::SPACE => k.alt,
        vk::ESCAPE => k.alt || k.ctrl,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u32, alt: bool, ctrl: bool) -> KeyEvent {
        KeyEvent { vk, alt, ctrl }
    }

    #[test]
    fn 案内の外に出ようとすると_キーは落ちるか() {
        // 案内の外に出るキーは落とす
        for k in [
            key(vk::LWIN, false, false),
            key(vk::RWIN, false, false),
            key(vk::TAB, true, false),
            key(vk::ESCAPE, true, false),
            key(vk::ESCAPE, false, true),
            key(vk::F4, true, false),
            key(vk::SPACE, true, false),
        ] {
            assert!(should_drop(true, k), "{k:?}");
            assert!(!should_drop(false, k), "扉が開いていれば通す {k:?}");
        }
        // 理由を打つキーは通す
        for k in [
            key(vk::TAB, false, false),
            key(vk::ESCAPE, false, false),
            key(vk::SPACE, false, false),
            key(0x41, false, false),
            key(0x41, false, true),
        ] {
            assert!(!should_drop(true, k), "{k:?}");
        }
    }
}
