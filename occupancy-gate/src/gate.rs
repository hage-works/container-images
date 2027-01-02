//! 画面の扉の判定。
//!
//! 常駐は 30 秒おきに Lease を読むたびにこの関数を呼び、前の結果を引き継がない。
//! 引数は時刻と記録だけで、OS にもクラスタにも触らない。機械の壁時計は引数に無い（時計がずれても判定が変わらない）。

use crate::clock::{Awake, ClusterTime, Millis};
use crate::recovery::RecoveryRecord;

/// 受け取り中の占有（Lease に資源の係が写したもの）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// 占有の要求の uid（注記 gate に書く）。
    pub uid: String,
    /// 占有者の種類（`slack-user`・`workflow`・`sandbox`・`app`）。
    pub kind: String,
    /// 占有者のクラス（チャットのユーザー ID など）。
    pub class: String,
    /// 目的（`use`・`llm`・`nightly` など）。
    pub purpose: String,
    /// 期限（status.visibleAt）。
    pub visible_at: ClusterTime,
}

/// 1 回の読み取りの結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// 読んだときの、進まない時計の値。
    pub read_at: Awake,
    /// 読んだときのクラスタの時刻（API の応答の Date ヘッダー）。
    pub cluster_now: ClusterTime,
    /// 受け取り中の占有。無ければ占有なし。
    pub holder: Option<Holder>,
}

/// 判定の引数。
#[derive(Clone, Debug)]
pub struct Inputs<'a> {
    /// 今の、進まない時計の値。
    pub now: Awake,
    /// 最後に復帰（スリープからの目覚め）を知ったときの、進まない時計の値。
    pub last_wake: Option<Awake>,
    /// 最後に読めた記録。
    pub last_reading: Option<Reading>,
    /// 最後の読み取りが失敗したか（クラスタに届かない）。
    pub last_read_failed: bool,
    /// 人として使ってよいと決めた占有者（設定ファイルの human）。
    pub human: &'a Human,
    /// 手元の復旧の記録（使った時間を今の時計まで足したもの。src/recovery.rs）。
    pub recovery: Option<RecoveryRecord>,
}

/// 扉の状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NoOccupancy,
    Human,
    Machine,
    Recovery,
    /// 常駐がクラスタに届かない。最後に読んだ記録で判定している。
    Unreadable,
}

/// 判定の結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub open: bool,
    pub state: State,
    /// 開けているとき、進まない時計のいつ閉めるか（復旧中は None）。
    pub close_at: Option<Awake>,
    /// 開けている占有の uid（注記 gate に書く）。
    pub open_for: Option<String>,
}

impl Decision {
    /// 注記 `<接頭辞>gate` の値：「<open|closed> <uid か -> <今の進まない時計（ミリ秒）>」。
    pub fn gate_annotation(&self, now: Awake) -> String {
        let word = if self.open { "open" } else { "closed" };
        let uid = self.open_for.as_deref().unwrap_or("-");
        format!("{word} {uid} {}", now.0)
    }
}

/// 人として使ってよい占有者の決まり（設定ファイルの human）。種類と目的とクラスが、どれも一覧に当たる占有だけが人の占有。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Human {
    /// 占有者の種類（例 `slack-user`）。
    pub kinds: Vec<String>,
    /// 目的の種類（例 `use`）。
    pub purposes: Vec<String>,
    /// 占有者のクラス（例 チャットのユーザー ID）。空なら、人の占有は無い（扉は開かない）。
    pub classes: Vec<String>,
}

/// 人が使うに当たる占有か（期限はここでは見ない）。
pub fn is_human_use(holder: &Holder, human: &Human) -> bool {
    human.kinds.contains(&holder.kind)
        && human.purposes.contains(&holder.purpose)
        && human.classes.contains(&holder.class)
}

/// 扉を開けるか閉めるかを決める。
pub fn decide(input: &Inputs) -> Decision {
    let closed = |state| Decision {
        open: false,
        state,
        close_at: None,
        open_for: None,
    };

    // 1. 復旧中なら開ける。
    if let Some(r) = &input.recovery
        && r.active()
    {
        return Decision {
            open: true,
            state: State::Recovery,
            close_at: None,
            open_for: None,
        };
    }

    let unreadable_or = |state| {
        if input.last_read_failed {
            State::Unreadable
        } else {
            state
        }
    };

    // 3. 一度も読めていなければ閉める。
    let Some(reading) = &input.last_reading else {
        return closed(unreadable_or(State::NoOccupancy));
    };

    // 2. 最後の復帰より前に読んだ記録しか無ければ閉める。
    if let Some(wake) = input.last_wake
        && reading.read_at <= wake
    {
        let state = match &reading.holder {
            None => State::NoOccupancy,
            Some(h) if is_human_use(h, input.human) => State::Human,
            Some(_) => State::Machine,
        };
        return closed(unreadable_or(state));
    }

    // 4. 受け取り中が無ければ閉める。
    let Some(holder) = &reading.holder else {
        return closed(unreadable_or(State::NoOccupancy));
    };

    // 6. 人が使うに当たらなければ閉める。
    if !is_human_use(holder, input.human) {
        return closed(unreadable_or(State::Machine));
    }

    // 5. 残りの時間をクラスタの時刻だけで出し、進まない時計に足した時点まで開ける。
    let remaining: Millis = holder.visible_at - reading.cluster_now;
    let close_at = reading.read_at + remaining;
    if input.now < close_at {
        Decision {
            open: true,
            state: unreadable_or(State::Human),
            close_at: Some(close_at),
            open_for: Some(holder.uid.clone()),
        }
    } else {
        closed(unreadable_or(State::NoOccupancy))
    }
}

#[cfg(test)]
mod tests;
