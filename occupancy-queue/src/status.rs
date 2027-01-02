//! 決めた手（[`Action`]）を、要求の statusに書く値へ変える。
//!
//! k8s の API には触らない。順番係は、ここで作った status を、読んだときの resourceVersion をつけて
//! status のサブリソースに書く（ほかの順番係が先に書いていれば 409 で断られ、読み直す）。
//!
//! conditions は k8s の標準の形（type・status・reason・message・lastTransitionTime）。
//! 送り手は `kubectl wait --for=condition=Received` で受け取られるのを待てる。

use serde_json::{Value, json};

use crate::crd::{OccupancyStatus, format_time, state_name};
use crate::decide::{Action, Reason, Seconds, State};

/// 受け取り中か（受け取り中なら True）。
pub const CONDITION_RECEIVED: &str = "Received";
/// 終わったか（終わったら True、理由つき）。
pub const CONDITION_ENDED: &str = "Ended";

/// 理由の名前（status.reason と、condition Ended の reason に書く値）。
pub fn reason_name(r: Reason) -> &'static str {
    match r {
        Reason::Deleted => "Deleted",
        Reason::CancelledBeforeReceive => "CancelledBeforeReceive",
        Reason::VisibilityExpired => "VisibilityExpired",
        Reason::HolderGone => "HolderGone",
        Reason::MaxHoldReached => "MaxHoldReached",
        Reason::RetentionExpired => "RetentionExpired",
        Reason::GroupPaused => "GroupPaused",
    }
}

fn reason_message(r: Reason) -> &'static str {
    match r {
        Reason::Deleted => "the holder deleted the message",
        Reason::CancelledBeforeReceive => "the message was deleted before it was received",
        Reason::VisibilityExpired => "the visibility timeout passed",
        Reason::HolderGone => "the holder instance no longer exists",
        Reason::MaxHoldReached => "the maximum hold time was reached",
        Reason::RetentionExpired => "the message was not received within the retention period",
        Reason::GroupPaused => "the message group was paused with interruptInFlight",
    }
}

/// condition を 1 つ置く。同じ type があれば、status が変わったときだけ lastTransitionTime を変える
/// （k8s の決まり：「lastTransitionTime ... the last time the condition transitioned from one status to another」）。
fn set_condition(
    conditions: &mut Vec<Value>,
    now: Seconds,
    kind: &str,
    status: bool,
    reason: &str,
    message: &str,
) {
    let status = if status { "True" } else { "False" };
    let at = format_time(now);
    if let Some(c) = conditions.iter_mut().find(|c| c["type"] == kind) {
        if c["status"] != status {
            c["lastTransitionTime"] = json!(at);
        }
        c["status"] = json!(status);
        c["reason"] = json!(reason);
        c["message"] = json!(message);
        return;
    }
    conditions.push(json!({
        "type": kind,
        "status": status,
        "reason": reason,
        "message": message,
        "lastTransitionTime": at,
    }));
}

/// まだ status の無い要求を受け付ける（待ちにし、送った時刻と並べる時刻を書く）。
pub fn accepted(now: Seconds, sent_at: Seconds, order_at: Seconds) -> OccupancyStatus {
    let mut s = OccupancyStatus {
        state: Some(state_name(State::Queued).into()),
        sent_at: Some(format_time(sent_at)),
        order_at: Some(format_time(order_at)),
        ..Default::default()
    };
    set_condition(
        &mut s.conditions,
        now,
        CONDITION_RECEIVED,
        false,
        "Queued",
        "waiting in the message group",
    );
    set_condition(
        &mut s.conditions,
        now,
        CONDITION_ENDED,
        false,
        "Queued",
        "waiting in the message group",
    );
    s
}

/// 送ったときの検査で断った要求の status。
pub fn rejected(now: Seconds, reason: &str) -> OccupancyStatus {
    let mut s = OccupancyStatus {
        state: Some(state_name(State::Rejected).into()),
        ended_at: Some(format_time(now)),
        reason: Some("Rejected".into()),
        ..Default::default()
    };
    set_condition(
        &mut s.conditions,
        now,
        CONDITION_RECEIVED,
        false,
        "Rejected",
        reason,
    );
    set_condition(
        &mut s.conditions,
        now,
        CONDITION_ENDED,
        true,
        "Rejected",
        reason,
    );
    s
}

/// 手を 1 つ、今の status に当てた後の status を返す。手の名前がこの要求でなければ、そのまま返す。
pub fn apply(
    now: Seconds,
    name: &str,
    current: &OccupancyStatus,
    action: &Action,
) -> OccupancyStatus {
    let mut s = current.clone();
    match action {
        Action::Receive {
            name: n,
            first_received_at,
            visible_at,
        } if n == name => {
            s.state = Some(state_name(State::InFlight).into());
            s.first_received_at = Some(format_time(*first_received_at));
            s.visible_at = Some(format_time(*visible_at));
            s.receive_count += 1;
            set_condition(
                &mut s.conditions,
                now,
                CONDITION_RECEIVED,
                true,
                "Received",
                "the message is in flight",
            );
        }
        Action::ExtendVisibility {
            name: n,
            visible_at,
            applied_change_at,
            clipped,
        } if n == name => {
            s.visible_at = Some(format_time(*visible_at));
            s.applied_change_requested_at = Some(format_time(*applied_change_at));
            let message = if *clipped {
                "the visibility was extended up to the maximum hold time"
            } else {
                "the visibility was extended"
            };
            set_condition(
                &mut s.conditions,
                now,
                CONDITION_RECEIVED,
                true,
                "VisibilityExtended",
                message,
            );
        }
        Action::End {
            name: n,
            state,
            reason,
        } if n == name => {
            s.state = Some(state_name(*state).into());
            s.ended_at = Some(format_time(now));
            s.reason = Some(reason_name(*reason).into());
            set_condition(
                &mut s.conditions,
                now,
                CONDITION_RECEIVED,
                false,
                reason_name(*reason),
                reason_message(*reason),
            );
            set_condition(
                &mut s.conditions,
                now,
                CONDITION_ENDED,
                true,
                reason_name(*reason),
                reason_message(*reason),
            );
        }
        _ => {}
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::parse_time;

    const T0: Seconds = 1_798_866_000; // 2027-01-02T05:00:00Z

    fn cond<'a>(s: &'a OccupancyStatus, kind: &str) -> &'a Value {
        s.conditions.iter().find(|c| c["type"] == kind).unwrap()
    }

    #[test]
    fn 受け付けた要求は待ちで_受け取られていないと読めるか() {
        let s = accepted(T0, T0, T0 + 1800);
        assert_eq!(s.state.as_deref(), Some("Queued"));
        assert_eq!(s.order_at.as_deref(), Some("2027-01-02T05:30:00Z"));
        assert_eq!(cond(&s, CONDITION_RECEIVED)["status"], "False");
        assert_eq!(cond(&s, CONDITION_ENDED)["status"], "False");
    }

    #[test]
    fn 受け取ると_受け取り中の条件が真になり時刻が書かれるか() {
        let s = apply(
            T0 + 5,
            "a",
            &accepted(T0, T0, T0),
            &Action::Receive {
                name: "a".into(),
                first_received_at: T0 + 5,
                visible_at: T0 + 605,
            },
        );
        assert_eq!(s.state.as_deref(), Some("InFlight"));
        assert_eq!(s.receive_count, 1);
        assert_eq!(s.visible_at.as_deref().and_then(parse_time), Some(T0 + 605));
        let c = cond(&s, CONDITION_RECEIVED);
        assert_eq!(
            (c["status"].as_str(), c["lastTransitionTime"].as_str()),
            (Some("True"), Some("2027-01-02T05:00:05Z"))
        );
    }

    #[test]
    fn 延ばしても_受け取り中の条件の移った時刻は変わらないか() {
        let received = apply(
            T0 + 5,
            "a",
            &accepted(T0, T0, T0),
            &Action::Receive {
                name: "a".into(),
                first_received_at: T0 + 5,
                visible_at: T0 + 605,
            },
        );
        let s = apply(
            T0 + 300,
            "a",
            &received,
            &Action::ExtendVisibility {
                name: "a".into(),
                visible_at: T0 + 900,
                applied_change_at: T0 + 299,
                clipped: true,
            },
        );
        let c = cond(&s, CONDITION_RECEIVED);
        assert_eq!(c["lastTransitionTime"], "2027-01-02T05:00:05Z");
        assert_eq!(c["reason"], "VisibilityExtended");
        assert_eq!(
            s.applied_change_requested_at
                .as_deref()
                .and_then(parse_time),
            Some(T0 + 299)
        );
    }

    #[test]
    fn 終えた理由ごとに_終わりの条件が理由つきで真になるか() {
        for (state, reason) in [
            (State::Deleted, Reason::Deleted),
            (State::Cancelled, Reason::CancelledBeforeReceive),
            (State::DeadLetter, Reason::VisibilityExpired),
            (State::DeadLetter, Reason::HolderGone),
            (State::DeadLetter, Reason::MaxHoldReached),
            (State::Expired, Reason::RetentionExpired),
            (State::DeadLetter, Reason::GroupPaused),
        ] {
            let s = apply(
                T0 + 9,
                "a",
                &accepted(T0, T0, T0),
                &Action::End {
                    name: "a".into(),
                    state,
                    reason,
                },
            );
            assert_eq!(s.state.as_deref(), Some(state_name(state)));
            assert_eq!(s.reason.as_deref(), Some(reason_name(reason)));
            assert_eq!(cond(&s, CONDITION_ENDED)["status"], "True");
            assert_eq!(cond(&s, CONDITION_ENDED)["reason"], reason_name(reason));
            assert_eq!(cond(&s, CONDITION_RECEIVED)["status"], "False");
        }
    }

    #[test]
    fn ほかの要求の手は当てないか() {
        let before = accepted(T0, T0, T0);
        let after = apply(
            T0 + 5,
            "a",
            &before,
            &Action::Receive {
                name: "b".into(),
                first_received_at: T0 + 5,
                visible_at: T0 + 605,
            },
        );
        assert_eq!(before, after);
    }

    #[test]
    fn 断った要求は終わったと読めるか() {
        let s = rejected(T0, "priority 99 is not 100 or 50");
        assert_eq!(s.state.as_deref(), Some("Rejected"));
        assert_eq!(cond(&s, CONDITION_ENDED)["status"], "True");
    }
}
