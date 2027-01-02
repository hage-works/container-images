//! 常駐が扱う時計。取り違えないように型を分ける。

use std::ops::{Add, Sub};

/// 眠っている間は進まない時計（Windows の QueryUnbiasedInterruptTime）。ミリ秒。
/// 再起動で 0 に戻る。期限までの残り時間を数えるのに使う。
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Awake(pub u64);

/// クラスタの時刻（API の応答の Date ヘッダー、占有の期限 status.visibleAt）。Unix 時刻の秒。
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ClusterTime(pub i64);

/// 長さ（ミリ秒）。
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Millis(pub i64);

impl Millis {
    pub const fn seconds(s: i64) -> Self {
        Millis(s * 1000)
    }
    pub const fn minutes(m: i64) -> Self {
        Millis(m * 60 * 1000)
    }
}

impl Add<Millis> for Awake {
    type Output = Awake;
    fn add(self, d: Millis) -> Awake {
        // 負の長さは 0 で止める（期限が過ぎていた記録は、読んだ時点で閉める）。
        Awake(self.0.saturating_add_signed(d.0))
    }
}

impl Sub for ClusterTime {
    type Output = Millis;
    fn sub(self, other: ClusterTime) -> Millis {
        Millis((self.0 - other.0) * 1000)
    }
}

impl Add<Millis> for ClusterTime {
    type Output = ClusterTime;
    fn add(self, d: Millis) -> ClusterTime {
        ClusterTime(self.0 + d.0 / 1000)
    }
}
