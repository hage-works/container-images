//! 順番係の 1 回の周回で、どの要求の status を何に書き換えるかを決める（[`crd`]・[`decide`]・[`status`] をつなぐ）。
//!
//! k8s の API には触らない。順番係は、キュー 1 本の要求を全部読み、[`plan`] の結果を、読んだときの
//! resourceVersion をつけて 1 件ずつ status のサブリソースに書く。どれかが 409 で断られたら、全部を読み直して
//! もう一度 [`plan`] を流す（今の状態から決めるので、何度流しても同じところへ寄る）。
//!
//! [`crd`]: crate::crd
//! [`decide`]: crate::decide
//! [`status`]: crate::status

use crate::crd::{Observed, OccupancyStatus, QueueSpec, messages_from, parse_time};
use crate::decide::{GroupPause, Seconds, decide, order_at};
use crate::status::{accepted, apply, rejected};

/// 書き換える status 1 件。
#[derive(Clone, Debug, PartialEq)]
pub struct Write {
    pub name: String,
    pub status: OccupancyStatus,
}

/// 今の時刻・キューの設定・止めたグループ・キューの全部の要求から、書き換える status を決める。
/// 変わらない要求は返さない。並びは、入力の要求の順。
pub fn plan(
    now: Seconds,
    queue: &QueueSpec,
    pauses: &[GroupPause],
    items: &[Observed],
) -> Vec<Write> {
    let settings = queue.settings();
    let (messages, problems) = messages_from(queue, items);

    // まだ受け付けていない要求は、待ちにしてから決める部分に渡す（同じ周回で受け取られることもある）。
    let mut next: Vec<OccupancyStatus> = items
        .iter()
        .map(|o| {
            if let Some(p) = problems.iter().find(|p| p.name == o.name) {
                return if o.status.state.is_none() {
                    rejected(now, &p.reason)
                } else {
                    // 受け付けた後に読めなくなった要求は、書き換えずに残す（誰かが status を壊した。見張りが知らせる）。
                    o.status.clone()
                };
            }
            if o.status.state.is_some() {
                return o.status.clone();
            }
            let m = messages
                .iter()
                .find(|m| m.name == o.name)
                .expect("読めた要求は写しがある");
            accepted(now, m.sent_at, order_at(&settings, m))
        })
        .collect();

    for action in decide(now, &settings, pauses, &messages) {
        for (o, s) in items.iter().zip(next.iter_mut()) {
            *s = apply(now, &o.name, s, &action);
        }
    }

    items
        .iter()
        .zip(next)
        .filter(|(o, s)| &o.status != s)
        .map(|(o, s)| Write {
            name: o.name.clone(),
            status: s,
        })
        .collect()
}

/// 終わってから `queue.ended_retention_seconds` を過ぎた要求の名前（順番係が消す）。並びは、入力の要求の順。
pub fn expired_history(now: Seconds, queue: &QueueSpec, items: &[Observed]) -> Vec<String> {
    items
        .iter()
        .filter(|o| {
            let ended = matches!(
                o.status.state.as_deref(),
                Some("Deleted" | "Cancelled" | "DeadLetter" | "Expired" | "Rejected")
            );
            ended
                && seconds(&o.status.ended_at)
                    .is_some_and(|t| now.saturating_sub(t) > queue.ended_retention_seconds)
        })
        .map(|o| o.name.clone())
        .collect()
}

/// 要求が今いるキュー。期限切れなど（`DeadLetter`）で終わった要求は、キューの redrivePolicy の先へ移る
/// （SQS の dead-letter queue と同じ。要求は消さず、いるキューだけが変わる）。
pub fn current_queue<'a>(queue_name: &'a str, queue: &'a QueueSpec, o: &Observed) -> &'a str {
    match (&queue.redrive_policy, o.status.state.as_deref()) {
        (Some(r), Some("DeadLetter")) => r.dead_letter_target.as_str(),
        _ => queue_name,
    }
}

/// キューの status（SQS の ApproximateNumberOfMessages と同じ数え方）。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueStatus {
    /// 受け取れる（待ちの）要求の数。
    pub approximate_number_of_messages: u64,
    /// 受け取り中の要求の数。
    pub approximate_number_of_messages_not_visible: u64,
}

/// キュー `queue_name` と、そのデッドレターの先の、それぞれの status を数える。
/// デッドレターの先には、移ってきた要求（`DeadLetter`）を受け取れる要求として数える（SQS で標準の見張り方：デッドレターキューの長さ）。
pub fn queue_statuses(
    queue_name: &str,
    queue: &QueueSpec,
    items: &[Observed],
) -> Vec<(String, QueueStatus)> {
    let mut main = QueueStatus::default();
    let mut dead = QueueStatus::default();
    for o in items {
        match o.status.state.as_deref() {
            None | Some("Queued") => main.approximate_number_of_messages += 1,
            Some("InFlight") => main.approximate_number_of_messages_not_visible += 1,
            Some("DeadLetter") if queue.redrive_policy.is_some() => {
                dead.approximate_number_of_messages += 1
            }
            _ => {}
        }
    }
    let mut out = vec![(queue_name.to_string(), main)];
    if let Some(r) = &queue.redrive_policy {
        out.push((r.dead_letter_target.clone(), dead));
    }
    out
}

/// status の時刻を秒で読む（見張りなどが使う）。
pub fn seconds(s: &Option<String>) -> Option<Seconds> {
    s.as_deref().and_then(parse_time)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{CONDITION_ENDED, CONDITION_RECEIVED};
    use serde_json::{Value, json};

    const T0: Seconds = 1_798_866_000; // 2027-01-02T05:00:00Z

    fn queue() -> QueueSpec {
        serde_json::from_value(json!({
            "visibilityTimeoutSeconds": 600,
            "messageRetentionPeriodSeconds": 86400,
            "priorityGraceSeconds": {"100": 0, "50": 1800}
        }))
        .unwrap()
    }

    fn item(name: &str, group: &str, status: Value) -> Observed {
        Observed {
            name: name.into(),
            created_at: "2027-01-02T05:00:00Z".into(),
            spec: serde_json::from_value(json!({
                "queue": "default", "messageGroupId": group, "priority": 100,
                "holder": {}, "purpose": {"kind": "use"}
            }))
            .unwrap(),
            status: serde_json::from_value(status).unwrap(),
            holder_present: true,
        }
    }

    fn cond(s: &OccupancyStatus, kind: &str) -> String {
        s.conditions.iter().find(|c| c["type"] == kind).unwrap()["status"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn 期限切れで終わった要求はデッドレターのキューへ移り_長さに数えられるか() {
        let q: QueueSpec = serde_json::from_value(json!({
            "visibilityTimeoutSeconds": 600,
            "messageRetentionPeriodSeconds": 86400,
            "priorityGraceSeconds": {"100": 0, "50": 1800},
            "redrivePolicy": {"deadLetterTarget": "dead-letter", "maxReceiveCount": 1}
        }))
        .unwrap();
        let items = [
            item("dead", "machine-a", json!({"state": "DeadLetter"})),
            item("done", "machine-a", json!({"state": "Deleted"})),
            item("in", "machine-a", json!({"state": "InFlight"})),
            item("wait", "machine-b", json!({"state": "Queued"})),
            item("new", "machine-b", json!({})),
        ];
        assert_eq!(current_queue("default", &q, &items[0]), "dead-letter");
        assert_eq!(current_queue("default", &q, &items[1]), "default");
        let st = queue_statuses("default", &q, &items);
        assert_eq!(st[0].0, "default");
        assert_eq!(
            (
                st[0].1.approximate_number_of_messages,
                st[0].1.approximate_number_of_messages_not_visible
            ),
            (2, 1)
        );
        assert_eq!(st[1].0, "dead-letter");
        assert_eq!(st[1].1.approximate_number_of_messages, 1);
        // デッドレターの先が無いキューでは、移らない
        assert_eq!(current_queue("default", &queue(), &items[0]), "default");
        assert_eq!(queue_statuses("default", &queue(), &items).len(), 1);
    }

    #[test]
    fn 終わった要求は_残す長さの前後で消すか() {
        let q = queue();
        assert_eq!(q.ended_retention_seconds, 7 * 24 * 3600);
        let ended = |name: &str, state: &str, at: Seconds| {
            item(
                name,
                "machine-a",
                json!({"state": state, "sentAt": "2027-01-02T05:00:00Z", "endedAt": crate::crd::format_time(at)}),
            )
        };
        let keep = q.ended_retention_seconds;
        let items = [
            ended("just", "Deleted", T0 - keep),
            ended("over", "DeadLetter", T0 - keep - 1),
            ended("rejected", "Rejected", T0 - keep - 1),
            item(
                "queued",
                "machine-a",
                json!({"state": "Queued", "sentAt": "2020-01-01T00:00:00Z"}),
            ),
        ];
        assert_eq!(expired_history(T0, &q, &items), ["over", "rejected"]);
    }

    #[test]
    fn 空いているグループに送った要求は_同じ周回で受け取られるか() {
        let w = plan(T0 + 1, &queue(), &[], &[item("a", "machine-a", json!({}))]);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].status.state.as_deref(), Some("InFlight"));
        assert_eq!(cond(&w[0].status, CONDITION_RECEIVED), "True");
        assert_eq!(seconds(&w[0].status.visible_at), Some(T0 + 1 + 600));
    }

    #[test]
    fn 使われているグループに送った要求は_待ちとして受け付けられるか() {
        // 延長の上限は可視性と同じ 600 秒（目的の既定が無い）なので、受け取ってから 600 秒のうちにする。
        let busy = json!({"state": "InFlight", "sentAt": "2027-01-02T04:55:00Z",
                          "firstReceivedAt": "2027-01-02T04:55:00Z", "visibleAt": "2027-01-02T05:05:00Z"});
        let w = plan(
            T0 + 1,
            &queue(),
            &[],
            &[
                item("busy", "machine-a", busy),
                item("b", "machine-a", json!({})),
            ],
        );
        assert_eq!(w.len(), 1, "受け取り中の要求は変わらない");
        assert_eq!(w[0].name, "b");
        assert_eq!(w[0].status.state.as_deref(), Some("Queued"));
        assert_eq!(cond(&w[0].status, CONDITION_RECEIVED), "False");
    }

    #[test]
    fn 止めたグループに送った要求は_待ちのまま残るか() {
        let pause = GroupPause {
            group: "machine-a".into(),
            interrupt_in_flight: true,
        };
        let w = plan(
            T0 + 1,
            &queue(),
            &[pause],
            &[item("a", "machine-a", json!({}))],
        );
        assert_eq!(w[0].status.state.as_deref(), Some("Queued"));
    }

    #[test]
    fn 読めない要求は_断られて終わるか() {
        let mut bad = item("bad", "machine-a", json!({}));
        bad.spec.priority = 99;
        let w = plan(T0 + 1, &queue(), &[], &[bad]);
        assert_eq!(w[0].status.state.as_deref(), Some("Rejected"));
        assert_eq!(cond(&w[0].status, CONDITION_ENDED), "True");
    }

    #[test]
    fn 同じ状態から二度流しても_二度目は何も書かないか() {
        let first = plan(T0 + 1, &queue(), &[], &[item("a", "machine-a", json!({}))]);
        let mut again = item("a", "machine-a", json!({}));
        again.status = first[0].status.clone();
        assert!(plan(T0 + 2, &queue(), &[], &[again]).is_empty());
    }

    #[test]
    fn 期限を過ぎた受け取り中は_デッドレターで終わり_次の要求が受け取られるか() {
        let expired = json!({"state": "InFlight", "sentAt": "2027-01-02T04:00:00Z",
                             "firstReceivedAt": "2027-01-02T04:00:00Z", "visibleAt": "2027-01-02T04:10:00Z"});
        let queued = json!({"state": "Queued", "sentAt": "2027-01-02T04:30:00Z", "orderAt": "2027-01-02T04:30:00Z"});
        let w = plan(
            T0,
            &queue(),
            &[],
            &[
                item("old", "machine-a", expired),
                item("next", "machine-a", queued),
            ],
        );
        let state = |n: &str| w.iter().find(|w| w.name == n).unwrap().status.state.clone();
        assert_eq!(state("old").as_deref(), Some("DeadLetter"));
        assert_eq!(state("next").as_deref(), Some("InFlight"));
    }
}
