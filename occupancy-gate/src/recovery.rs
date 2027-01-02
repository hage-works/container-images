//! 復旧中の上限を、機械が動いていた時間で数える。
//!
//! 壁時計もクラスタの時刻も使わない。眠っている間も進む時計（Windows の GetTickCount64）の差を、
//! 常駐が判定のたびに手元のファイルの「使った時間」に足していく。再起動をまたぐと時計が 0 に戻るので、
//! 起動の番号が変わったら、その回の差は足さずに数え直す（電源が切れていた間は数えない）。

use crate::clock::Millis;

/// 眠っている間も進む時計（GetTickCount64）。ミリ秒。再起動で 0 に戻る。
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Tick(pub u64);

/// 起動ごとに変わる番号（どこから取るかは Windows の包みで決める）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BootId(pub u64);

/// 手元のファイルに置く復旧の記録。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryRecord {
    /// 入った理由（必須）。
    pub reason: String,
    /// 復旧に入ってから機械が動いていた時間。
    pub used: Millis,
    /// 上限（既定 7200 秒。画面で延ばせる）。
    pub limit: Millis,
    /// 最後に数えたときの時計と起動の番号。
    pub last_tick: Tick,
    pub last_boot: BootId,
}

/// 既定の上限。
pub const DEFAULT_LIMIT: Millis = Millis::seconds(7200);

impl RecoveryRecord {
    pub fn enter(reason: &str, tick: Tick, boot: BootId) -> Option<Self> {
        if reason.trim().is_empty() {
            return None;
        }
        Some(RecoveryRecord {
            reason: reason.to_string(),
            used: Millis(0),
            limit: DEFAULT_LIMIT,
            last_tick: tick,
            last_boot: boot,
        })
    }

    /// 今の時計で使った時間を足した記録を返す。
    pub fn advance(&self, tick: Tick, boot: BootId) -> Self {
        let add = if boot == self.last_boot && tick >= self.last_tick {
            Millis((tick.0 - self.last_tick.0) as i64)
        } else {
            // 再起動した（時計が 0 に戻った）。電源が切れていた間は数えない。
            Millis(0)
        };
        RecoveryRecord {
            used: Millis(self.used.0 + add.0),
            last_tick: tick,
            last_boot: boot,
            ..self.clone()
        }
    }

    pub fn active(&self) -> bool {
        self.used < self.limit
    }

    pub fn remaining(&self) -> Millis {
        Millis((self.limit.0 - self.used.0).max(0))
    }

    pub fn extend(&self, by: Millis) -> Self {
        RecoveryRecord {
            limit: Millis(self.limit.0 + by.0.max(0)),
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: BootId = BootId(41);
    const T: Tick = Tick(10_000_000);

    fn after_60_minutes() -> RecoveryRecord {
        RecoveryRecord::enter("電源断の後の手当て", T, BOOT)
            .unwrap()
            .advance(Tick(T.0 + 60 * 60 * 1000), BOOT)
    }

    // 復旧の上限は、時計を直しても、眠っても、電源が切れても、機械が動いていた時間で来るか
    #[test]
    fn 復旧の上限は_機械が動いていた時間で来るか() {
        let r = after_60_minutes();
        assert_eq!(r.remaining(), Millis::minutes(60), "入ってから 60 分");
        let base = r.last_tick.0;
        // 何も起きずに 10 分
        let a = r.advance(Tick(base + 10 * 60 * 1000), BOOT);
        assert_eq!(a.remaining(), Millis::minutes(50), "何も起きない 10 分");
        // 機械の時計を進める・戻す：記録も判定も壁時計を使わないので、残りは変わらない
        for name in ["時計を 120 分進める", "時計を 120 分戻す"] {
            let b = r.advance(Tick(base), BOOT);
            assert_eq!(b.remaining(), Millis::minutes(60), "{name}");
        }
        // 30 分眠って復帰：眠っている間も進む時計なので数える
        let c = r.advance(Tick(base + 30 * 60 * 1000), BOOT);
        assert_eq!(c.remaining(), Millis::minutes(30), "30 分眠って復帰");
        // 30 分電源が切れて再起動：起動の番号が変わり、時計は 0 から。切れていた間は数えない
        let d = r.advance(Tick(90 * 1000), BootId(42));
        assert_eq!(
            d.remaining(),
            Millis::minutes(60),
            "30 分電源が切れて再起動"
        );
        // 再起動の後は、新しい時計で数え続ける
        let e = d.advance(Tick(90 * 1000 + 10 * 60 * 1000), BootId(42));
        assert_eq!(e.remaining(), Millis::minutes(50), "再起動の後の 10 分");
    }

    #[test]
    fn 理由が無ければ復旧に入れない() {
        assert!(RecoveryRecord::enter("  ", T, BOOT).is_none());
    }

    #[test]
    fn 上限を過ぎると復旧が終わり_延ばせば続く() {
        let r = after_60_minutes();
        let over = r.advance(Tick(r.last_tick.0 + 60 * 60 * 1000), BOOT);
        assert!(!over.active(), "上限ちょうどで終わる");
        let before = r.advance(Tick(r.last_tick.0 + 60 * 60 * 1000 - 1000), BOOT);
        assert!(before.active(), "上限の 1 秒前は続く");
        assert!(
            over.extend(Millis::minutes(30)).active(),
            "画面で 30 分延ばす"
        );
    }
}
