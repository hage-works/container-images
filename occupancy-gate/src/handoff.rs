//! 次の占有者が、前の占有の扉が閉まったと見て始めてよいか。
//!
//! 使う側の道具がクラスタの中でこの関数を呼ぶ。
//! 注記 gate は常駐が判定のたびに書く「<open|closed> <uid か -> <常駐の進まない時計>」。

use crate::clock::{ClusterTime, Millis};

/// 前の占有の期限から、確かめられないまま始めるまでの猶予。
pub const UNCONFIRMED_AFTER: Millis = Millis::seconds(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// まだ始めない。
    Wait,
    /// 扉が閉まったのを確かめたので始める。
    Go,
    /// 確かめられないまま、前の占有の期限＋60 秒で始める（使う側が知らせる）。
    GoUnconfirmed,
}

/// 注記 gate の値の読み取り。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gate<'a> {
    pub open: bool,
    pub uid: Option<&'a str>,
    /// 常駐が書いたときの進まない時計。書き換わったかを見るだけに使い、時刻として比べない。
    pub stamp: &'a str,
}

impl<'a> Gate<'a> {
    pub fn parse(value: &'a str) -> Option<Gate<'a>> {
        let mut it = value.split(' ');
        let open = match it.next()? {
            "open" => true,
            "closed" => false,
            _ => return None,
        };
        let uid = match it.next()? {
            "-" => None,
            u => Some(u),
        };
        let stamp = it.next()?;
        if it.next().is_some() || stamp.parse::<u64>().is_err() {
            return None;
        }
        Some(Gate { open, uid, stamp })
    }
}

/// 始めてよいか。
///
/// - `first_seen`：待ち始めたときに読んだ注記 gate の値。
/// - `current`：今読んだ注記 gate の値。
/// - `previous_visible_at`：前の占有の最後の期限（status.visibleAt）。
///
/// 待ち始めた後に書き換わった「閉」だけを確かめとして数える（待ち始める前の古い「閉」では始めない）。
pub fn may_start(
    first_seen: Option<&str>,
    current: Option<&str>,
    previous_visible_at: ClusterTime,
    cluster_now: ClusterTime,
) -> Start {
    let current_gate = current.and_then(Gate::parse);
    let first_gate = first_seen.and_then(Gate::parse);
    let rewritten = match (&first_gate, &current_gate) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(f), Some(c)) => f.stamp != c.stamp,
    };
    if let Some(c) = current_gate
        && !c.open
        && rewritten
    {
        return Start::Go;
    }
    if cluster_now > previous_visible_at + UNCONFIRMED_AFTER {
        Start::GoUnconfirmed
    } else {
        Start::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEADLINE: ClusterTime = ClusterTime(1_800_000_000);

    // 前の人を閉め出すまで、次のテストは始まらないか
    #[test]
    fn 前の人を閉め出すまで_次のテストは始まらないか() {
        let first = Some("open uid-me 100");
        let now = DEADLINE + Millis::seconds(10);
        assert_eq!(
            may_start(first, Some("open uid-me 130"), DEADLINE, now),
            Start::Wait,
            "人の占有に対して開"
        );
        assert_eq!(
            may_start(first, Some("closed - 160"), DEADLINE, now),
            Start::Go,
            "閉"
        );
        // 待ち始める前から「閉」のまま書き換わらない（常駐が止まっている）
        assert_eq!(
            may_start(Some("closed - 90"), Some("closed - 90"), DEADLINE, now),
            Start::Wait,
            "待ち始める前の閉のまま"
        );
    }

    // 常駐から閉めた確認が来ないとき、次のテストはいつ始まるか
    #[test]
    fn 常駐から閉めた確認が来ないとき_次のテストはいつ始まるか() {
        let stuck = Some("open uid-me 100");
        assert_eq!(
            may_start(stuck, stuck, DEADLINE, DEADLINE + Millis::seconds(59)),
            Start::Wait,
            "59 秒"
        );
        assert_eq!(
            may_start(stuck, stuck, DEADLINE, DEADLINE + Millis::seconds(61)),
            Start::GoUnconfirmed,
            "61 秒"
        );
    }

    #[test]
    fn 注記_gate_が無い_読めない値は確かめに数えない() {
        let now = DEADLINE + Millis::seconds(10);
        assert_eq!(may_start(None, None, DEADLINE, now), Start::Wait);
        assert_eq!(may_start(None, Some("closed"), DEADLINE, now), Start::Wait);
        assert_eq!(
            may_start(None, Some("shut - 1"), DEADLINE, now),
            Start::Wait
        );
        assert_eq!(
            may_start(None, Some("closed - 5"), DEADLINE, now),
            Start::Go
        );
    }
}
