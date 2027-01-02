//! テスト用の常駐に画面を渡すか。
//!
//! 目的が `agent-test` の占有の間だけ、本物の常駐は案内の窓とフックを外し、テスト用の常駐が自分の窓とフックで確かめる。
//! 本物の常駐は、テスト用の常駐が窓を出したと確かめてから外す。確かめられなければ外さずに、テストを失敗にする。
//! テスト用の常駐が落ちたら、すぐ自分の窓とフックを出し直す（扉が開いたままにならないように）。

use crate::clock::{Awake, Millis};

/// テスト用の常駐が窓を出すのを待つ上限。
pub const CONFIRM_WITHIN: Millis = Millis::seconds(30);

/// 本物の常駐から見た、テスト用の常駐の様子（本物の常駐が Windows の上で調べる）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TestAgentView {
    /// 目的が `agent-test` の占有が受け取り中で、テスト用の常駐に画面を渡すよう頼まれた時点。
    pub requested_at: Awake,
    /// テスト用の常駐のプロセスが生きているか。
    pub alive: bool,
    /// テスト用の常駐の窓が、全部のディスプレイを覆う最前面にあると確かめたか。
    pub window_covers_all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenDecision {
    /// 本物の常駐が、自分の案内の窓とフックを出しておくか。
    pub keep_own: bool,
    /// テストを失敗にするか（理由つきで テスト用の Lease に書く）。
    pub fail: Option<FailReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailReason {
    /// 上限の間に、テスト用の常駐の窓を確かめられなかった。
    WindowNotConfirmed,
    /// テストの途中で、テスト用の常駐が落ちた。
    TestAgentGone,
}

/// `view` が None なら、テストの占有ではないので自分の窓とフックを出しておく（扉の判定どおり）。
pub fn decide(now: Awake, view: Option<TestAgentView>) -> ScreenDecision {
    let keep = |fail| ScreenDecision {
        keep_own: true,
        fail,
    };
    let Some(v) = view else {
        return keep(None);
    };
    if v.alive && v.window_covers_all {
        return ScreenDecision {
            keep_own: false,
            fail: None,
        };
    }
    if !v.alive {
        // 落ちた（まだ窓を確かめていない間に落ちても同じ）。自分の窓とフックを出し直す。
        // テスト用の常駐はログオンで動き出すタスクなので、頼まれた時点で生きているはず。
        return keep(Some(FailReason::TestAgentGone));
    }
    if now >= v.requested_at + CONFIRM_WITHIN {
        return keep(Some(FailReason::WindowNotConfirmed));
    }
    keep(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: Awake = Awake(1_000_000);

    fn view(alive: bool, covers: bool) -> Option<TestAgentView> {
        Some(TestAgentView {
            requested_at: R,
            alive,
            window_covers_all: covers,
        })
    }

    // テスト用の常駐が窓を出したと確かめてから、本物の常駐は窓とフックを外すか
    #[test]
    fn テスト用の常駐が窓を出したと確かめてから_本物の常駐は窓とフックを外すか() {
        let at = |s: i64| Awake(R.0 + (s * 1000) as u64);
        assert_eq!(
            decide(at(5), None),
            ScreenDecision {
                keep_own: true,
                fail: None
            },
            "テストの占有ではない"
        );
        assert_eq!(
            decide(at(5), view(true, false)),
            ScreenDecision {
                keep_own: true,
                fail: None
            },
            "5 秒、まだ窓が無い"
        );
        assert_eq!(
            decide(at(5), view(true, true)),
            ScreenDecision {
                keep_own: false,
                fail: None
            },
            "5 秒、窓を確かめた"
        );
        assert_eq!(
            decide(at(29), view(true, false)),
            ScreenDecision {
                keep_own: true,
                fail: None
            },
            "29 秒、まだ窓が無い"
        );
        assert_eq!(
            decide(at(30), view(true, false)),
            ScreenDecision {
                keep_own: true,
                fail: Some(FailReason::WindowNotConfirmed)
            },
            "30 秒、窓を確かめられない"
        );
    }

    // テストの途中でテスト用の常駐が落ちたら、本物の常駐が閉め直すか
    #[test]
    fn テストの途中でテスト用の常駐が落ちたら_本物の常駐が閉め直すか() {
        let at = |s: i64| Awake(R.0 + (s * 1000) as u64);
        assert_eq!(
            decide(at(60), view(true, true)),
            ScreenDecision {
                keep_own: false,
                fail: None
            },
            "生きていて窓がある"
        );
        assert_eq!(
            decide(at(60), view(false, true)),
            ScreenDecision {
                keep_own: true,
                fail: Some(FailReason::TestAgentGone)
            },
            "落ちた（窓の記録は残っていても）"
        );
        assert_eq!(
            decide(at(10), view(false, false)),
            ScreenDecision {
                keep_own: true,
                fail: Some(FailReason::TestAgentGone)
            },
            "窓を出す前に落ちた"
        );
    }
}
