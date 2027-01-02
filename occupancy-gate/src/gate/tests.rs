//! 扉の判定の単体テスト。テストの名前は確かめる問いで、1 つの行が 1 つの確かめ。

use super::*;
use crate::clock::{Awake, ClusterTime, Millis};
use crate::recovery::{BootId, RecoveryRecord, Tick};

const ME: &str = "U_ME";
const OTHER: &str = "U_OTHER";
const BOT: &str = "U_BOT";
static HUMANS: std::sync::LazyLock<Human> = std::sync::LazyLock::new(|| Human {
    kinds: vec!["slack-user".into()],
    purposes: vec!["use".into()],
    classes: vec![ME.into()],
});
/// 読んだときのクラスタの時刻。
const T0: ClusterTime = ClusterTime(1_800_000_000);
/// 読んだときの進まない時計。
const A0: Awake = Awake(5_000_000);

fn holder(kind: &str, class: &str, purpose: &str, minutes_left: i64) -> Holder {
    Holder {
        uid: format!("uid-{class}-{purpose}"),
        kind: kind.to_string(),
        class: class.to_string(),
        purpose: purpose.to_string(),
        visible_at: T0 + Millis::minutes(minutes_left),
    }
}

fn me_use(minutes_left: i64) -> Holder {
    holder("slack-user", ME, "use", minutes_left)
}

fn nightly() -> Holder {
    holder("workflow", "verify/nightly", "nightly", 180)
}

fn reading(holder: Option<Holder>) -> Reading {
    Reading {
        read_at: A0,
        cluster_now: T0,
        holder,
    }
}

fn inputs(now: Awake, last_reading: Option<Reading>) -> Inputs<'static> {
    Inputs {
        now,
        last_wake: None,
        last_reading,
        last_read_failed: false,
        human: &HUMANS,
        recovery: None,
    }
}

fn open_at(now: Awake, holder: Option<Holder>) -> bool {
    decide(&inputs(now, Some(reading(holder)))).open
}

// どの占有のときに、機械を操作できるか
#[test]
fn どの占有のときに_機械を操作できるか() {
    let now = A0 + Millis::seconds(1);
    let rows: &[(&str, Option<Holder>, bool)] = &[
        ("なし", None, false),
        (
            "人のクラスの占有者が、人が使うために使用中",
            Some(me_use(60)),
            true,
        ),
        // 待ちの要求は Lease に写らない（写るのは受け取り中だけ）
        ("人のクラスの占有者が、人が使うために待ち", None, false),
        (
            "人のクラスの占有者が、LLM のために使用中",
            Some(holder("slack-user", ME, "llm", 60)),
            false,
        ),
        (
            "人のクラスに無いチャットのユーザーが、人が使うために使用中",
            Some(holder("slack-user", OTHER, "use", 60)),
            false,
        ),
        (
            "マシンユーザーが、LLM のために使用中",
            Some(holder("slack-user", BOT, "llm", 60)),
            false,
        ),
        ("毎晩のテストが使用中", Some(nightly()), false),
    ];
    for (name, h, want) in rows {
        assert_eq!(open_at(now, h.clone()), *want, "{name}");
    }
}

// 期限のどの時点で、操作できなくなるか
#[test]
fn 期限のどの時点で_操作できなくなるか() {
    let deadline = A0 + Millis::minutes(60);
    let rows = [
        ("1 秒前", Awake(deadline.0 - 1000), true),
        ("ちょうど", deadline, false),
        ("1 秒後", Awake(deadline.0 + 1000), false),
    ];
    for (name, now, want) in rows {
        assert_eq!(open_at(now, Some(me_use(60))), want, "{name}");
    }
}

// 延長すると、閉める時点はどう変わるか
#[test]
fn 延長すると_閉める時点はどう変わるか() {
    let deadline = A0 + Millis::minutes(60);
    let after = Awake(deadline.0 + 1000);
    // 打たない：最初の記録のまま
    assert!(
        !decide(&inputs(after, Some(reading(Some(me_use(60)))))).open,
        "打たない"
    );
    // 1 秒前：延長が効き、常駐が次に読んだ記録の期限が 1 時間延びている
    let extended = Reading {
        read_at: Awake(deadline.0 - 1000),
        cluster_now: T0 + Millis::seconds(60 * 60 - 1),
        holder: Some(me_use(120)),
    };
    assert!(decide(&inputs(after, Some(extended))).open, "1 秒前");
    // 1 秒後：延長は効かず（順番係の決まり）、次に読んだ記録に受け取り中が無い
    let expired = Reading {
        read_at: after,
        cluster_now: T0 + Millis::seconds(60 * 60 + 1),
        holder: None,
    };
    assert!(!decide(&inputs(after, Some(expired))).open, "1 秒後");
}

// 人が使っている間に、占有の合図で何が変わるか
#[test]
fn 人が使っている間に_slack_の合図で何が変わるか() {
    let next_read = A0 + Millis::seconds(30);
    let after_signal = |h: Option<Holder>| {
        decide(&inputs(
            next_read,
            Some(Reading {
                read_at: next_read,
                cluster_now: T0 + Millis::seconds(30),
                holder: h,
            }),
        ))
        .open
    };
    assert!(after_signal(Some(me_use(60))), "様子を見る");
    assert!(!after_signal(None), "眠らせる頼み");
    assert!(!after_signal(None), "強く眠らせる頼み");
    assert!(!after_signal(None), "眠らせる頼みの後に強く眠らせる頼み");
}

// 眠っている間に占有が変わると、起きた後に操作できるか
#[test]
fn 眠っている間に占有が変わると_起きた後に操作できるか() {
    // 眠る前に読んだ記録：期限まで 60 分。眠っている間、進まない時計は進まない。
    let before_sleep = reading(Some(me_use(60)));
    let woke = A0 + Millis::seconds(10);
    let mut just_woke = inputs(woke, Some(before_sleep.clone()));
    just_woke.last_wake = Some(woke);
    // 読み直すまで、操作できない（古い記録では開けない）
    assert!(!decide(&just_woke).open, "読み直すまで");

    let reread = A0 + Millis::seconds(20);
    // 眠っていた 3 時間を、クラスタの時刻が進めている
    let cluster_after = T0 + Millis::minutes(180);
    let case = |h: Option<Holder>, failed: bool| {
        let mut i = inputs(reread, Some(before_sleep.clone()));
        i.last_wake = Some(woke);
        if failed {
            i.last_read_failed = true;
        } else {
            i.last_reading = Some(Reading {
                read_at: reread,
                cluster_now: cluster_after,
                holder: h,
            });
        }
        decide(&i).open
    };
    let me_left = |m: i64| Holder {
        visible_at: cluster_after + Millis::minutes(m),
        ..me_use(0)
    };
    assert!(case(Some(me_left(30)), false), "変わらず");
    assert!(case(Some(me_left(90)), false), "延長され");
    assert!(!case(None, false), "期限切れになり");
    assert!(!case(Some(nightly()), false), "毎晩のテストに移り");
    assert!(!case(None, false), "占有なしになり");
    assert!(!case(None, true), "読めないまま（クラスタに届かない）");
}

fn unreachable_after(h: Option<Holder>, elapsed: Millis) -> Decision {
    let mut i = inputs(A0 + elapsed, Some(reading(h)));
    i.last_read_failed = true;
    decide(&i)
}

// クラスタにつながらない間、いつまで操作できるか
#[test]
fn クラスタにつながらない間_いつまで操作できるか() {
    let d59 = unreachable_after(Some(me_use(60)), Millis::minutes(59));
    assert!(d59.open, "59 分");
    assert_eq!(d59.state, State::Unreadable);
    assert!(
        !unreachable_after(Some(me_use(60)), Millis::minutes(61)).open,
        "61 分"
    );
}

// つながらない間、人が使う占有のほかは閉じたままか
#[test]
fn つながらない間_人が使う占有のほかは閉じたままか() {
    let one = Millis::minutes(1);
    assert!(!unreachable_after(None, one).open, "なし");
    assert!(
        !unreachable_after(Some(nightly()), one).open,
        "毎晩のテストが使用中"
    );
    assert!(
        unreachable_after(Some(me_use(60)), one).open,
        "人のクラスの占有者が、人が使うために使用中"
    );
}

// つながらない間にクラスタの側で占有が変わっても、常駐は古い期限で閉めるか
#[test]
fn つながらない間にクラスタの側で占有が変わっても_常駐は古い期限で閉めるか() {
    // 変化（変わらない・1 時間延長・取り消し）は常駐に届かないので、判定の引数は 3 行とも同じになる。
    for name in ["変わらない", "1 時間延長される", "取り消される"] {
        assert!(
            unreachable_after(Some(me_use(60)), Millis::seconds(60 * 60 - 1)).open,
            "{name}：60 分の手前"
        );
        assert!(
            !unreachable_after(Some(me_use(60)), Millis::minutes(60)).open,
            "{name}：60 分後"
        );
    }
}

// 通信が戻ると、読んだ占有どおりに扉が開け閉めされるか
#[test]
fn 通信が戻ると_読んだ占有どおりに扉が開け閉めされるか() {
    let now = A0 + Millis::seconds(1);
    assert!(!open_at(now, None), "なし");
    assert!(
        open_at(now, Some(me_use(60))),
        "人のクラスの占有者が、人が使うために使用中"
    );
    assert!(!open_at(now, Some(nightly())), "毎晩のテストが使用中");
}

// 機械の時計がずれていても、本当の期限で閉じるか
// 判定の引数に機械の壁時計は無い（型で持たない）。閉める時点は、読んだときの進まない時計に、
// クラスタの時刻だけで出した残り時間を足した時点になる。
#[test]
fn 機械の時計がずれていても_本当の期限で閉じるか() {
    let d = decide(&inputs(A0, Some(reading(Some(me_use(60))))));
    assert_eq!(d.close_at, Some(A0 + Millis::minutes(60)));
}

fn recovering(used_minutes: i64, failed: bool, woke: bool) -> Decision {
    let now = A0 + Millis::seconds(1);
    let mut i = inputs(now, Some(reading(Some(nightly()))));
    i.last_read_failed = failed;
    if woke {
        i.last_wake = Some(now);
    }
    let r = RecoveryRecord::enter("電源断の後の手当て", Tick(0), BootId(1)).unwrap();
    i.recovery = Some(r.advance(Tick(used_minutes as u64 * 60 * 1000), BootId(1)));
    decide(&i)
}

// 復旧中に再起動や通信断があっても、復旧は続くか（判定の部分）
#[test]
fn 復旧中に再起動や通信断があっても_復旧は続くか() {
    assert_eq!(
        recovering(60, false, false).state,
        State::Recovery,
        "何も起きない"
    );
    assert!(recovering(60, false, true).open, "スリープから復帰する");
    assert!(recovering(60, true, false).open, "クラスタに届かない間");
    let d = recovering(121, true, false);
    assert!(
        !d.open,
        "クラスタに届かないまま上限を過ぎる：復旧を終え、案内の窓が出る"
    );
    assert_ne!(d.state, State::Recovery);
}

#[test]
fn 注記_gate_の値() {
    let now = A0 + Millis::seconds(1);
    let open = decide(&inputs(now, Some(reading(Some(me_use(60))))));
    assert_eq!(open.gate_annotation(now), "open uid-U_ME-use 5001000");
    let closed = decide(&inputs(now, Some(reading(None))));
    assert_eq!(closed.gate_annotation(now), "closed - 5001000");
}
