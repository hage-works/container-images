//! CRD の値の形と、それを [`decide`](crate::decide) の引数へ写すこと。
//!
//! k8s の API には触らない。順番係は、API から読んだ JSON をここの型に読み、[`messages_from`] で
//! 決める部分の引数にする。占有者（`spec.holder`）の中身は家ごとの言葉なので、この部品は読まずに JSON のまま持つ。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::decide::{
    Batch, MAX_HOLD_CAP_SECONDS, Message, Priority, QueueSettings, Seconds, State,
    VisibilityRequest,
};

/// 目的ごとの既定（キューの `spec.purposeDefaults` の 1 行）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PurposeDefault {
    pub visibility_timeout_seconds: Seconds,
    pub max_hold_seconds: Seconds,
}

/// 優先度ごとの猶予（キューの `spec.priorityGraceSeconds`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorityGrace {
    #[serde(rename = "100")]
    pub waiting: Seconds,
    #[serde(rename = "50")]
    pub unattended: Seconds,
}

/// デッドレターの決まり（SQS の RedrivePolicy と同じ名前）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RedrivePolicy {
    pub dead_letter_target: String,
    pub max_receive_count: u32,
}

/// `OccupancyQueue` の spec。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueueSpec {
    pub visibility_timeout_seconds: Seconds,
    pub message_retention_period_seconds: Seconds,
    pub priority_grace_seconds: PriorityGrace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redrive_policy: Option<RedrivePolicy>,
    /// 目的（`spec.purpose.kind`）ごとの既定。要求が可視性・延長の上限を書かなかったときに使う。
    #[serde(default)]
    pub purpose_defaults: BTreeMap<String, PurposeDefault>,
    /// 終わった要求を、終わってから何秒残すか（履歴）。書かなければ 7 日（Kafka の log.retention.hours の既定 168 と同じ長さ）。
    #[serde(default = "default_ended_retention")]
    pub ended_retention_seconds: Seconds,
}

/// 終わった要求を残す既定の長さ（7 日）。
pub const DEFAULT_ENDED_RETENTION_SECONDS: Seconds = 7 * 24 * 3600;

fn default_ended_retention() -> Seconds {
    DEFAULT_ENDED_RETENTION_SECONDS
}

impl QueueSpec {
    /// 決める部分の引数にする。
    pub fn settings(&self) -> QueueSettings {
        QueueSettings {
            grace_waiting: self.priority_grace_seconds.waiting,
            grace_unattended: self.priority_grace_seconds.unattended,
            retention: self.message_retention_period_seconds,
            default_visibility: self.visibility_timeout_seconds,
        }
    }
}

/// 目的（`spec.purpose`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Purpose {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 延長の頼み（`spec.changeVisibility`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangeVisibility {
    pub seconds: Seconds,
    /// RFC 3339。
    pub requested_at: String,
}

/// 複数の資源の組（`spec.batch`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BatchSpec {
    pub id: String,
    pub groups: Vec<String>,
}

/// `Occupancy` の spec（占有者が書く）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OccupancySpec {
    pub queue: String,
    pub message_group_id: String,
    pub priority: u8,
    /// 占有者。家ごとの言葉なので、この部品は中を読まない。
    pub holder: Value,
    pub purpose: Purpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility_timeout_seconds: Option<Seconds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hold_seconds: Option<Seconds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_visibility: Option<ChangeVisibility>,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<BatchSpec>,
}

/// `Occupancy` の status（順番係だけが書く）。時刻はどれも RFC 3339。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OccupancyStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_received_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// 最後に延ばした頼みの `requestedAt`（同じ頼みを 2 回延ばさないため）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_change_requested_at: Option<String>,
    #[serde(default)]
    pub receive_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// k8s の標準の conditions。この部品は書く側でだけ形を決める。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Value>,
}

/// 順番係が読んだ要求 1 件。
#[derive(Clone, Debug, PartialEq)]
pub struct Observed {
    pub name: String,
    /// `metadata.creationTimestamp`（status.sentAt がまだ無いときの送った時刻）。RFC 3339。
    pub created_at: String,
    pub spec: OccupancySpec,
    pub status: OccupancyStatus,
    /// 持ち主のインスタンスがまだいるか。順番係が、家ごとの見方（設定）で k8s から読んで渡す。
    pub holder_present: bool,
}

/// 写せなかった要求と、その理由。順番係は、この要求を `Rejected` にする。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub name: String,
    pub reason: String,
}

/// RFC 3339 を Unix 時刻の秒にする。
pub fn parse_time(s: &str) -> Option<Seconds> {
    s.parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

/// Unix 時刻の秒を RFC 3339（UTC、秒まで）にする。
pub fn format_time(t: Seconds) -> String {
    jiff::Timestamp::from_second(t)
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

fn state_from(s: Option<&str>) -> Option<State> {
    Some(match s? {
        "Queued" => State::Queued,
        "InFlight" => State::InFlight,
        "Deleted" => State::Deleted,
        "Cancelled" => State::Cancelled,
        "DeadLetter" => State::DeadLetter,
        "Expired" => State::Expired,
        "Rejected" => State::Rejected,
        _ => return None,
    })
}

/// 状態の名前（status.state に書く値）。
pub fn state_name(s: State) -> &'static str {
    match s {
        State::Queued => "Queued",
        State::InFlight => "InFlight",
        State::Deleted => "Deleted",
        State::Cancelled => "Cancelled",
        State::DeadLetter => "DeadLetter",
        State::Expired => "Expired",
        State::Rejected => "Rejected",
    }
}

/// キュー 1 本の要求を、決める部分の引数に写す。
///
/// - 送った時刻は status.sentAt、まだ無ければ作られた時刻。
/// - 組の並べる時刻は、同じ `batch.id` の要求の送った時刻のいちばん早いもの。
/// - 可視性と延長の上限は、要求が書いた値、無ければキューの目的ごとの既定。目的の既定も無ければ、
///   可視性はキューの既定、延長の上限は可視性と同じ（延ばせない）。
/// - status.state が無い要求は、まだ受け付けていない待ち（`Queued`）として写す。
pub fn messages_from(queue: &QueueSpec, items: &[Observed]) -> (Vec<Message>, Vec<Problem>) {
    let mut problems = Vec::new();
    let mut first_sent: BTreeMap<&str, Seconds> = BTreeMap::new();
    let mut sent: Vec<Option<Seconds>> = Vec::with_capacity(items.len());
    for o in items {
        let s = o
            .status
            .sent_at
            .as_deref()
            .or(Some(o.created_at.as_str()))
            .and_then(parse_time);
        if let (Some(s), Some(b)) = (s, o.spec.batch.as_ref()) {
            let e = first_sent.entry(b.id.as_str()).or_insert(s);
            *e = (*e).min(s);
        }
        sent.push(s);
    }

    let mut out = Vec::new();
    for (o, sent_at) in items.iter().zip(sent) {
        let mut fail = |reason: String| {
            problems.push(Problem {
                name: o.name.clone(),
                reason,
            })
        };
        let Some(sent_at) = sent_at else {
            fail("送った時刻が読めない".into());
            continue;
        };
        let Some(priority) = Priority::from_value(o.spec.priority) else {
            fail(format!("優先度 {} は 100 か 50 でない", o.spec.priority));
            continue;
        };
        let state = match o.status.state.as_deref() {
            None => State::Queued,
            Some(s) => match state_from(Some(s)) {
                Some(st) => st,
                None => {
                    fail(format!("状態 {s} が読めない"));
                    continue;
                }
            },
        };
        let time = |v: &Option<String>, what: &str| -> Result<Option<Seconds>, String> {
            match v {
                None => Ok(None),
                Some(s) => parse_time(s)
                    .map(Some)
                    .ok_or(format!("{what} {s} が読めない")),
            }
        };
        let (first_received_at, visible_at, applied) = match (
            time(&o.status.first_received_at, "firstReceivedAt"),
            time(&o.status.visible_at, "visibleAt"),
            time(
                &o.status.applied_change_requested_at,
                "appliedChangeRequestedAt",
            ),
        ) {
            (Ok(a), Ok(b), Ok(c)) => (a, b, c),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                fail(e);
                continue;
            }
        };
        let change_visibility = match &o.spec.change_visibility {
            None => None,
            Some(c) => match parse_time(&c.requested_at) {
                Some(at) => Some(VisibilityRequest {
                    requested_at: at,
                    seconds: c.seconds,
                }),
                None => {
                    fail(format!(
                        "changeVisibility.requestedAt {} が読めない",
                        c.requested_at
                    ));
                    continue;
                }
            },
        };
        let purpose = queue.purpose_defaults.get(&o.spec.purpose.kind);
        let visibility_timeout = o
            .spec
            .visibility_timeout_seconds
            .or(purpose.map(|p| p.visibility_timeout_seconds));
        let max_hold = o
            .spec
            .max_hold_seconds
            .or(purpose.map(|p| p.max_hold_seconds))
            .unwrap_or(visibility_timeout.unwrap_or(queue.visibility_timeout_seconds))
            .min(MAX_HOLD_CAP_SECONDS);
        out.push(Message {
            name: o.name.clone(),
            group: o.spec.message_group_id.clone(),
            priority,
            sent_at,
            state,
            visibility_timeout,
            max_hold,
            first_received_at,
            visible_at,
            deleted: o.spec.deleted,
            change_visibility,
            applied_change_at: applied,
            batch: o.spec.batch.as_ref().map(|b| Batch {
                id: b.id.clone(),
                first_sent_at: first_sent.get(b.id.as_str()).copied().unwrap_or(sent_at),
            }),
            holder_present: o.holder_present,
        });
    }
    (out, problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn queue() -> QueueSpec {
        serde_json::from_value(json!({
            "visibilityTimeoutSeconds": 600,
            "messageRetentionPeriodSeconds": 86400,
            "priorityGraceSeconds": {"100": 0, "50": 1800},
            "redrivePolicy": {"deadLetterTarget": "dead-letter", "maxReceiveCount": 1},
            "purposeDefaults": {
                "use": {"visibilityTimeoutSeconds": 14400, "maxHoldSeconds": 28800},
                "nightly": {"visibilityTimeoutSeconds": 600, "maxHoldSeconds": 10800}
            }
        }))
        .unwrap()
    }

    fn observed(name: &str, spec: Value, status: Value) -> Observed {
        Observed {
            name: name.into(),
            created_at: "2027-01-02T05:00:00Z".into(),
            spec: serde_json::from_value(spec).unwrap(),
            status: serde_json::from_value(status).unwrap(),
            holder_present: true,
        }
    }

    fn spec(purpose: &str) -> Value {
        json!({
            "queue": "default",
            "messageGroupId": "machine-a",
            "priority": 100,
            "holder": {"kind": "家ごとの言葉", "anything": [1, 2]},
            "purpose": {"kind": purpose}
        })
    }

    #[test]
    fn キューの設定が決める部分の引数になるか() {
        assert_eq!(queue().settings(), QueueSettings::reference_defaults());
    }

    #[test]
    fn 知らない項目を持つキューは読まない() {
        let mut v = serde_json::to_value(queue()).unwrap();
        v["extra"] = json!(1);
        assert!(serde_json::from_value::<QueueSpec>(v).is_err());
    }

    #[test]
    fn 可視性と延長の上限はどこから決まるか() {
        // 要求が書いた値 → 目的の既定 → キューの既定（延長の上限は可視性と同じ）、延長の上限は 43200 まで。
        let cases = [
            (
                json!({"visibilityTimeoutSeconds": 30, "maxHoldSeconds": 60}),
                "use",
                Some(30),
                60,
            ),
            (json!({}), "use", Some(14400), 28800),
            (json!({}), "知らない目的", None, 600),
            (
                json!({"visibilityTimeoutSeconds": 900}),
                "知らない目的",
                Some(900),
                900,
            ),
            (json!({"maxHoldSeconds": 43200}), "use", Some(14400), 43200),
            (json!({"maxHoldSeconds": 43201}), "use", Some(14400), 43200),
        ];
        for (extra, purpose, vis, hold) in cases {
            let mut s = spec(purpose);
            for (k, v) in extra.as_object().unwrap() {
                s[k] = v.clone();
            }
            let (m, p) = messages_from(&queue(), &[observed("a", s, json!({}))]);
            assert!(p.is_empty(), "{p:?}");
            assert_eq!(
                (m[0].visibility_timeout, m[0].max_hold),
                (vis, hold),
                "{extra} {purpose}"
            );
        }
    }

    #[test]
    fn 状態が無い要求は待ちとして写るか() {
        let (m, _) = messages_from(&queue(), &[observed("a", spec("use"), json!({}))]);
        assert_eq!(m[0].state, State::Queued);
        assert_eq!(m[0].sent_at, parse_time("2027-01-02T05:00:00Z").unwrap());
    }

    #[test]
    fn 受け取り中の時刻が写るか() {
        let (m, p) = messages_from(
            &queue(),
            &[observed(
                "a",
                spec("use"),
                json!({"state": "InFlight", "sentAt": "2027-01-02T04:00:00Z",
                       "firstReceivedAt": "2027-01-02T04:00:01Z", "visibleAt": "2027-01-02T08:00:01Z",
                       "appliedChangeRequestedAt": "2027-01-02T04:30:00Z"}),
            )],
        );
        assert!(p.is_empty());
        let t = |s| parse_time(s).unwrap();
        assert_eq!(m[0].state, State::InFlight);
        assert_eq!(m[0].sent_at, t("2027-01-02T04:00:00Z"));
        assert_eq!(m[0].first_received_at, Some(t("2027-01-02T04:00:01Z")));
        assert_eq!(m[0].visible_at, Some(t("2027-01-02T08:00:01Z")));
        assert_eq!(m[0].applied_change_at, Some(t("2027-01-02T04:30:00Z")));
    }

    #[test]
    fn 組の並べる時刻は組の最初の要求の送った時刻か() {
        let mut a = spec("use");
        a["batch"] = json!({"id": "b1", "groups": ["machine-a", "machine-b"]});
        let mut b = a.clone();
        b["messageGroupId"] = json!("machine-b");
        let (m, _) = messages_from(
            &queue(),
            &[
                observed("late", b, json!({"sentAt": "2027-01-02T05:00:09Z"})),
                observed("early", a, json!({"sentAt": "2027-01-02T05:00:01Z"})),
            ],
        );
        let first = parse_time("2027-01-02T05:00:01Z").unwrap();
        assert!(
            m.iter()
                .all(|m| m.batch.as_ref().unwrap().first_sent_at == first)
        );
    }

    #[test]
    fn 読めない要求は理由つきで断りに回るか() {
        let mut bad_priority = spec("use");
        bad_priority["priority"] = json!(99);
        let mut bad_request = spec("use");
        bad_request["changeVisibility"] = json!({"seconds": 60, "requestedAt": "昨日"});
        let (m, p) = messages_from(
            &queue(),
            &[
                observed("priority", bad_priority, json!({})),
                observed("state", spec("use"), json!({"state": "Sleeping"})),
                observed("time", spec("use"), json!({"visibleAt": "now"})),
                observed("request", bad_request, json!({})),
            ],
        );
        assert!(m.is_empty());
        let names: Vec<_> = p.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["priority", "state", "time", "request"]);
    }

    #[test]
    fn 時刻を書いて読み戻せるか() {
        let t = parse_time("2027-01-02T05:10:00Z").unwrap();
        assert_eq!(format_time(t), "2027-01-02T05:10:00Z");
        assert_eq!(parse_time("2027-01-02T14:10:00+09:00"), Some(t));
    }
}
