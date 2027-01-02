//! 順番係が 1 回に何をするかを決める。
//!
//! 入力は、今の時刻、キューの設定、キューの全部の要求。出力は、要求ごとにする手（受け取る・期限を延ばす・終える）の一覧。
//! k8s の API にも時計にも触らないので、同じ入力からは必ず同じ出力が出る。
//!
//! 決まり（SQS の FIFO キューに合わせたもの）：
//! - 1 つのグループ（資源の ID）で受け取り中になれるのは 1 件だけ。グループどうしは互いに待たない。
//! - グループの中は、並べる時刻（送った時刻 ＋ 優先度ごとの猶予）の早い順。同じなら送った時刻、それも同じなら名前の順。
//! - 受け取り中は、期限（可視性）を過ぎる・持ち主がいなくなる・延長の上限に達するとデッドレターへ移る（受け取りの回数の上限は 1）。
//! - 待ちの要求は、保持期間を過ぎると時間切れで終わる。取り下げられた要求は、渡さずに終える。
//! - 複数の資源の組は、組の中で資源の ID が前の要求がすべて受け取り中になるまで、後の要求を受け取らない。
//!   そのあいだ、後の資源のグループは次の要求にも渡さない（グループの中の順を守る）。

use std::collections::{BTreeMap, BTreeSet};

/// Unix 時刻（秒）。
pub type Seconds = i64;

/// SQS の可視性タイムアウトの上限（初めて受け取ってから 12 時間）。
pub const MAX_HOLD_CAP_SECONDS: Seconds = 43_200;

/// 優先度。 2 種類だけを持つ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// 100：結果を待っている者がいる。
    Waiting,
    /// 50：無人の定期実行など。
    Unattended,
}

impl Priority {
    /// CRD に書く値。
    pub fn value(self) -> u8 {
        match self {
            Priority::Waiting => 100,
            Priority::Unattended => 50,
        }
    }

    /// CRD に書かれた値から読む。100 と 50 のほかは読まない。
    pub fn from_value(value: u8) -> Option<Self> {
        match value {
            100 => Some(Priority::Waiting),
            50 => Some(Priority::Unattended),
            _ => None,
        }
    }
}

/// キューの設定（`OccupancyQueue` の spec）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueSettings {
    /// 優先度 100 の猶予（並べる時刻に足す秒数）。
    pub grace_waiting: Seconds,
    /// 優先度 50 の猶予。
    pub grace_unattended: Seconds,
    /// 保持期間（送ってから受け取られないまま持つ最長の秒数）。
    pub retention: Seconds,
    /// 要求が可視性を書かなかったときの既定。
    pub default_visibility: Seconds,
}

impl QueueSettings {
    /// 標準の設定の値（可視性 600 秒・保持期間 86400 秒・猶予は 100 が 0 秒、50 が 1800 秒）。
    pub fn reference_defaults() -> Self {
        QueueSettings {
            grace_waiting: 0,
            grace_unattended: 1_800,
            retention: 86_400,
            default_visibility: 600,
        }
    }

    fn grace(&self, priority: Priority) -> Seconds {
        match priority {
            Priority::Waiting => self.grace_waiting,
            Priority::Unattended => self.grace_unattended,
        }
    }
}

/// 要求の状態（`Occupancy` の status.state）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    InFlight,
    Deleted,
    Cancelled,
    DeadLetter,
    Expired,
    Rejected,
}

impl State {
    /// 終わった状態か。
    pub fn is_ended(self) -> bool {
        !matches!(self, State::Queued | State::InFlight)
    }
}

/// 延長の頼み（spec.changeVisibility）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibilityRequest {
    /// 頼んだ時刻。
    pub requested_at: Seconds,
    /// 頼んだ時刻から何秒持つか。
    pub seconds: Seconds,
}

/// 複数の資源の組（spec.batch）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    /// 組の ID。
    pub id: String,
    /// 組の最初の要求を送った時刻。組の要求はどれも、この時刻から並べる。
    pub first_sent_at: Seconds,
}

/// 占有の要求 1 件（`Occupancy`）のうち、順番係が決めるのに使う項目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub name: String,
    /// 資源の ID（spec.messageGroupId）。
    pub group: String,
    pub priority: Priority,
    /// 送った時刻（status.sentAt）。
    pub sent_at: Seconds,
    pub state: State,
    /// 受け取ったときの可視性（spec.visibilityTimeoutSeconds）。無ければキューの既定。
    pub visibility_timeout: Option<Seconds>,
    /// 延長の上限（spec.maxHoldSeconds）。43200 を超える値は 43200 として扱う。
    pub max_hold: Seconds,
    /// 初めて受け取った時刻（status.firstReceivedAt）。
    pub first_received_at: Option<Seconds>,
    /// 期限（status.visibleAt）。
    pub visible_at: Option<Seconds>,
    /// 消す・取り下げる・取り消すの印（spec.deleted）。
    pub deleted: bool,
    /// 延長の頼み（spec.changeVisibility）。
    pub change_visibility: Option<VisibilityRequest>,
    /// 最後に延ばした頼みの時刻（status に写した値）。同じ頼みを 2 回延ばさない。
    pub applied_change_at: Option<Seconds>,
    /// 複数の資源の組。
    pub batch: Option<Batch>,
    /// 持ち主のインスタンス（Workflow・Pod など）がまだいるか。順番係が k8s から読んで渡す。
    pub holder_present: bool,
}

impl Message {
    fn order_base(&self) -> Seconds {
        self.batch
            .as_ref()
            .map(|b| b.first_sent_at)
            .unwrap_or(self.sent_at)
    }

    fn hold_limit(&self) -> Option<Seconds> {
        self.first_received_at
            .map(|first| first + self.max_hold.clamp(0, MAX_HOLD_CAP_SECONDS))
    }
}

/// 並べる時刻（status.orderAt）。
pub fn order_at(settings: &QueueSettings, message: &Message) -> Seconds {
    message.order_base() + settings.grace(message.priority)
}

/// 終えた理由（status.reason）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// 受け取り中の要求が消された（使い終わり、または取り消し）。
    Deleted,
    /// 受け取られる前に取り下げられた。
    CancelledBeforeReceive,
    /// 可視性の期限を過ぎた。
    VisibilityExpired,
    /// 持ち主のインスタンスがいなくなった。
    HolderGone,
    /// 延長の上限に達した。
    MaxHoldReached,
    /// 保持期間のうちに受け取られなかった。
    RetentionExpired,
    /// 資源のグループが止められ、受け取り中を中断した（OccupancyGroupPause の interruptInFlight）。
    GroupPaused,
}

/// 止められたグループ（OccupancyGroupPause。名前がグループ ID）。
///
/// 止めている間、順番係はそのグループを受け取らない。待ちの要求は残り、保持期間は進む。
/// Kafka の `KafkaConsumer.pause`（受け手の側で、パーティションを取りに行かない）と、
/// k8s の cordon（ノードに新しい Pod を割り当てない）と同じ考え方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupPause {
    pub group: String,
    /// 受け取り中の要求を、中断としてデッドレターに移すか（spec.interruptInFlight）。
    pub interrupt_in_flight: bool,
}

/// 順番係がする手。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// 受け取り中にする。
    Receive {
        name: String,
        first_received_at: Seconds,
        visible_at: Seconds,
    },
    /// 期限を延ばす。`clipped` は、頼みが延長の上限を超えたので上限まで延ばしたか。
    ExtendVisibility {
        name: String,
        visible_at: Seconds,
        applied_change_at: Seconds,
        clipped: bool,
    },
    /// 終える。
    End {
        name: String,
        state: State,
        reason: Reason,
    },
}

/// 今の時刻とキューの全部の要求から、順番係が今回する手を決める。
///
/// 手は、受け取り中の片づけ→待ちの片づけ→受け取る、の順に並ぶ。受け取るのはグループの ID の辞書順。
/// `pauses` に載ったグループは受け取らない。
pub fn decide(
    now: Seconds,
    settings: &QueueSettings,
    pauses: &[GroupPause],
    messages: &[Message],
) -> Vec<Action> {
    let paused: BTreeMap<&str, bool> = pauses
        .iter()
        .map(|p| (p.group.as_str(), p.interrupt_in_flight))
        .collect();
    let mut actions = Vec::new();
    let mut busy_groups: BTreeSet<&str> = BTreeSet::new();
    // 組の ID ごとに、受け取り中のグループ。
    let mut batch_held: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    // 1. 受け取り中の片づけと延長
    for m in messages.iter().filter(|m| m.state == State::InFlight) {
        if let Some(end) = in_flight_end(now, m) {
            actions.push(end);
            continue;
        }
        if paused.get(m.group.as_str()) == Some(&true) {
            actions.push(end_action(m, State::DeadLetter, Reason::GroupPaused));
            continue;
        }
        let mut visible_at = m.visible_at.unwrap_or(now);
        if let (Some(req), Some(limit)) = (m.change_visibility, m.hold_limit()) {
            let fresh = m
                .applied_change_at
                .is_none_or(|applied| req.requested_at > applied);
            // 期限が切れた後の頼みは効かない（SQS でも、見えるようになったメッセージの可視性は変えられない）。
            if fresh && req.requested_at <= visible_at {
                let wanted = req.requested_at + req.seconds.max(0);
                let new_visible_at = wanted.min(limit);
                visible_at = new_visible_at;
                actions.push(Action::ExtendVisibility {
                    name: m.name.clone(),
                    visible_at: new_visible_at,
                    applied_change_at: req.requested_at,
                    clipped: wanted > limit,
                });
            }
        }
        if now > visible_at {
            actions.push(end_action(m, State::DeadLetter, Reason::VisibilityExpired));
            continue;
        }
        busy_groups.insert(m.group.as_str());
        if let Some(b) = &m.batch {
            batch_held
                .entry(b.id.as_str())
                .or_default()
                .insert(m.group.as_str());
        }
    }

    // 2. 待ちの片づけと、受け取る候補
    let mut candidates: BTreeMap<&str, Vec<&Message>> = BTreeMap::new();
    for m in messages.iter().filter(|m| m.state == State::Queued) {
        if m.deleted {
            actions.push(end_action(
                m,
                State::Cancelled,
                Reason::CancelledBeforeReceive,
            ));
        } else if now > m.sent_at + settings.retention {
            actions.push(end_action(m, State::Expired, Reason::RetentionExpired));
        } else {
            candidates.entry(m.group.as_str()).or_default().push(m);
        }
    }

    // 3. 受け取る（グループの ID の辞書順。組の前の資源が、同じ回のうちに受け取られていても数える）
    for (group, mut queued) in candidates {
        if busy_groups.contains(group) || paused.contains_key(group) {
            continue;
        }
        queued.sort_by(|a, b| {
            (order_at(settings, a), a.sent_at, a.name.as_str()).cmp(&(
                order_at(settings, b),
                b.sent_at,
                b.name.as_str(),
            ))
        });
        let head = queued[0];
        // 組の前の資源がそろうまで、このグループは誰にも渡さない。
        if let Some(b) = &head.batch
            && !batch_ready(messages, b, group, &batch_held)
        {
            continue;
        }
        let visibility = head
            .visibility_timeout
            .unwrap_or(settings.default_visibility)
            .max(0);
        let max_hold = head.max_hold.clamp(0, MAX_HOLD_CAP_SECONDS);
        actions.push(Action::Receive {
            name: head.name.clone(),
            first_received_at: now,
            visible_at: now + visibility.min(max_hold),
        });
        busy_groups.insert(group);
        if let Some(b) = &head.batch {
            batch_held.entry(b.id.as_str()).or_default().insert(group);
        }
    }

    actions
}

fn in_flight_end(now: Seconds, m: &Message) -> Option<Action> {
    if m.deleted {
        return Some(end_action(m, State::Deleted, Reason::Deleted));
    }
    if !m.holder_present {
        return Some(end_action(m, State::DeadLetter, Reason::HolderGone));
    }
    match m.hold_limit() {
        Some(limit) if now >= limit => {
            Some(end_action(m, State::DeadLetter, Reason::MaxHoldReached))
        }
        _ => None,
    }
}

fn end_action(m: &Message, state: State, reason: Reason) -> Action {
    Action::End {
        name: m.name.clone(),
        state,
        reason,
    }
}

/// 組の中で、このグループより ID が前の資源の要求が、すべて受け取り中か。
fn batch_ready(
    messages: &[Message],
    batch: &Batch,
    group: &str,
    batch_held: &BTreeMap<&str, BTreeSet<&str>>,
) -> bool {
    let held = batch_held.get(batch.id.as_str());
    messages
        .iter()
        .filter(|m| m.batch.as_ref().is_some_and(|b| b.id == batch.id))
        .filter(|m| m.group.as_str() < group)
        .filter(|m| !m.state.is_ended())
        .all(|m| held.is_some_and(|h| h.contains(m.group.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> QueueSettings {
        QueueSettings::reference_defaults()
    }

    fn queued(name: &str, group: &str, priority: Priority, sent_at: Seconds) -> Message {
        Message {
            name: name.to_string(),
            group: group.to_string(),
            priority,
            sent_at,
            state: State::Queued,
            visibility_timeout: Some(600),
            max_hold: 10_800,
            first_received_at: None,
            visible_at: None,
            deleted: false,
            change_visibility: None,
            applied_change_at: None,
            batch: None,
            holder_present: true,
        }
    }

    fn in_flight(name: &str, group: &str, first: Seconds, visible_at: Seconds) -> Message {
        Message {
            state: State::InFlight,
            first_received_at: Some(first),
            visible_at: Some(visible_at),
            ..queued(name, group, Priority::Waiting, first)
        }
    }

    fn received(actions: &[Action]) -> Vec<&str> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Receive { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    fn ended(actions: &[Action]) -> Vec<(&str, State, Reason)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::End {
                    name,
                    state,
                    reason,
                } => Some((name.as_str(), *state, *reason)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn 優先度は100と50だけを読む() {
        assert_eq!(Priority::from_value(100), Some(Priority::Waiting));
        assert_eq!(Priority::from_value(50), Some(Priority::Unattended));
        assert_eq!(Priority::from_value(70), None);
        assert_eq!(Priority::Waiting.value(), 100);
    }

    #[test]
    fn グループどうしは互いに待たず先頭がそれぞれ受け取られる() {
        let ms = vec![
            in_flight("a-holder", "machine-a", 0, 10_000),
            queued("a-waiter", "machine-a", Priority::Waiting, 10),
            queued("dev-work", "sandbox-dev", Priority::Waiting, 20),
            queued("node-reboot", "node-c", Priority::Unattended, 30),
        ];
        let actions = decide(100, &settings(), &[], &ms);
        assert_eq!(received(&actions), vec!["node-reboot", "dev-work"]);
    }

    #[test]
    fn 同じグループは送った順に1件だけ受け取る() {
        let ms = vec![
            queued("second", "machine-a", Priority::Waiting, 20),
            queued("first", "machine-a", Priority::Waiting, 10),
        ];
        let actions = decide(100, &settings(), &[], &ms);
        assert_eq!(received(&actions), vec!["first"]);
        match &actions[0] {
            Action::Receive {
                first_received_at,
                visible_at,
                ..
            } => {
                assert_eq!(*first_received_at, 100);
                assert_eq!(*visible_at, 700);
            }
            other => panic!("受け取るはずが {other:?}"),
        }
    }

    #[test]
    fn 優先度100が50を抜けるのは猶予の間に送られたときだけ() {
        let nightly = queued("nightly", "machine-a", Priority::Unattended, 0);
        // 50 の並べる時刻は 0 + 1800 = 1800
        let within = queued("claude-llm", "machine-a", Priority::Waiting, 1_799);
        let actions = decide(2_000, &settings(), &[], &[nightly.clone(), within]);
        assert_eq!(received(&actions), vec!["claude-llm"]);

        let after = queued("claude-llm", "machine-a", Priority::Waiting, 1_801);
        let actions = decide(2_000, &settings(), &[], &[nightly, after]);
        assert_eq!(received(&actions), vec!["nightly"]);
    }

    #[test]
    fn 並べる時刻も送った時刻も同じなら名前の順で決まる() {
        let ms = vec![
            queued("b", "machine-a", Priority::Waiting, 10),
            queued("a", "machine-a", Priority::Waiting, 10),
        ];
        assert_eq!(received(&decide(100, &settings(), &[], &ms)), vec!["a"]);
    }

    #[test]
    fn 期限を過ぎた受け取り中はデッドレターへ移り同じ回で次が受け取られる() {
        let ms = vec![
            in_flight("forgot", "machine-a", 0, 600),
            queued("next", "machine-a", Priority::Waiting, 10),
        ];
        let actions = decide(601, &settings(), &[], &ms);
        assert_eq!(
            ended(&actions),
            vec![("forgot", State::DeadLetter, Reason::VisibilityExpired)]
        );
        assert_eq!(received(&actions), vec!["next"]);
    }

    #[test]
    fn 期限ちょうどはまだ受け取り中() {
        let ms = vec![
            in_flight("holder", "machine-a", 0, 600),
            queued("next", "machine-a", Priority::Waiting, 10),
        ];
        let actions = decide(600, &settings(), &[], &ms);
        assert!(actions.is_empty(), "{actions:?}");
    }

    #[test]
    fn 持ち主がいなくなった受け取り中は期限を待たずにデッドレターへ移る() {
        let mut gone = in_flight("gone", "machine-a", 0, 10_000);
        gone.holder_present = false;
        let ms = vec![gone, queued("next", "machine-a", Priority::Waiting, 10)];
        let actions = decide(100, &settings(), &[], &ms);
        assert_eq!(
            ended(&actions),
            vec![("gone", State::DeadLetter, Reason::HolderGone)]
        );
        assert_eq!(received(&actions), vec!["next"]);
    }

    #[test]
    fn 延長は頼んだ時刻から数え延長の上限で止まる() {
        let mut holder = in_flight("holder", "machine-a", 0, 600);
        holder.max_hold = 3_600;
        holder.change_visibility = Some(VisibilityRequest {
            requested_at: 500,
            seconds: 600,
        });
        let actions = decide(550, &settings(), &[], std::slice::from_ref(&holder));
        assert_eq!(
            actions,
            vec![Action::ExtendVisibility {
                name: "holder".into(),
                visible_at: 1_100,
                applied_change_at: 500,
                clipped: false,
            }]
        );

        holder.change_visibility = Some(VisibilityRequest {
            requested_at: 500,
            seconds: 100_000,
        });
        let actions = decide(550, &settings(), &[], &[holder]);
        assert_eq!(
            actions,
            vec![Action::ExtendVisibility {
                name: "holder".into(),
                visible_at: 3_600,
                applied_change_at: 500,
                clipped: true,
            }]
        );
    }

    #[test]
    fn 延長の上限は12時間を超えない() {
        let mut holder = in_flight("holder", "machine-a", 0, 600);
        holder.max_hold = 100_000;
        holder.change_visibility = Some(VisibilityRequest {
            requested_at: 500,
            seconds: 100_000,
        });
        let actions = decide(550, &settings(), &[], &[holder]);
        assert!(matches!(
            actions[0],
            Action::ExtendVisibility {
                visible_at: MAX_HOLD_CAP_SECONDS,
                clipped: true,
                ..
            }
        ));
    }

    #[test]
    fn 同じ延長の頼みは2回延ばさない() {
        let mut holder = in_flight("holder", "machine-a", 0, 1_100);
        holder.change_visibility = Some(VisibilityRequest {
            requested_at: 500,
            seconds: 600,
        });
        holder.applied_change_at = Some(500);
        assert!(decide(550, &settings(), &[], &[holder]).is_empty());
    }

    #[test]
    fn 期限が切れた後の延長の頼みは効かない() {
        let mut holder = in_flight("holder", "machine-a", 0, 600);
        holder.change_visibility = Some(VisibilityRequest {
            requested_at: 700,
            seconds: 600,
        });
        let actions = decide(700, &settings(), &[], &[holder]);
        assert_eq!(
            ended(&actions),
            vec![("holder", State::DeadLetter, Reason::VisibilityExpired)]
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, Action::ExtendVisibility { .. }))
        );
    }

    #[test]
    fn 延長の上限に達した受け取り中はデッドレターへ移る() {
        let mut holder = in_flight("holder", "machine-a", 0, 20_000);
        holder.max_hold = 10_800;
        let actions = decide(10_800, &settings(), &[], &[holder]);
        assert_eq!(
            ended(&actions),
            vec![("holder", State::DeadLetter, Reason::MaxHoldReached)]
        );
    }

    #[test]
    fn 消された受け取り中は終わり同じ回で次が受け取られる() {
        let mut holder = in_flight("holder", "machine-a", 0, 10_000);
        holder.deleted = true;
        let ms = vec![holder, queued("next", "machine-a", Priority::Waiting, 10)];
        let actions = decide(100, &settings(), &[], &ms);
        assert_eq!(
            ended(&actions),
            vec![("holder", State::Deleted, Reason::Deleted)]
        );
        assert_eq!(received(&actions), vec!["next"]);
    }

    #[test]
    fn 取り下げた先頭は渡さずに終え次を受け取る() {
        let mut head = queued("head", "machine-a", Priority::Waiting, 10);
        head.deleted = true;
        let ms = vec![head, queued("next", "machine-a", Priority::Waiting, 20)];
        let actions = decide(100, &settings(), &[], &ms);
        assert_eq!(
            ended(&actions),
            vec![("head", State::Cancelled, Reason::CancelledBeforeReceive)]
        );
        assert_eq!(received(&actions), vec!["next"]);
    }

    #[test]
    fn 保持期間を過ぎた待ちは時間切れで終わる() {
        let ms = vec![
            in_flight("holder", "machine-a", 80_000, 100_000),
            queued("old", "machine-a", Priority::Waiting, 0),
        ];
        let actions = decide(86_401, &settings(), &[], &ms);
        assert_eq!(
            ended(&actions),
            vec![("old", State::Expired, Reason::RetentionExpired)]
        );
    }

    fn batch_member(
        name: &str,
        group: &str,
        batch_id: &str,
        first_sent_at: Seconds,
        sent_at: Seconds,
    ) -> Message {
        Message {
            batch: Some(Batch {
                id: batch_id.to_string(),
                first_sent_at,
            }),
            ..queued(name, group, Priority::Unattended, sent_at)
        }
    }

    #[test]
    fn 組は資源のidの順に受け取り同じ回のうちに続きも受け取る() {
        let ms = vec![
            batch_member("reboot-sandbox", "sandbox-dev", "reboot-1", 0, 5),
            batch_member("reboot-node", "node-c", "reboot-1", 0, 0),
        ];
        let actions = decide(100, &settings(), &[], &ms);
        assert_eq!(received(&actions), vec!["reboot-node", "reboot-sandbox"]);
    }

    #[test]
    fn 組の前の資源がそろうまで後の資源のグループは誰にも渡さない() {
        let ms = vec![
            in_flight("someone-on-node", "node-c", 9_000, 20_000),
            batch_member("reboot-node", "node-c", "reboot-1", 0, 0),
            batch_member("reboot-sandbox", "sandbox-dev", "reboot-1", 0, 5),
            queued("claude-later", "sandbox-dev", Priority::Waiting, 10_000),
        ];
        // reboot-sandbox の並べる時刻は 0 + 1800。claude-later は 10000 なので、先頭は reboot-sandbox。
        let actions = decide(10_100, &settings(), &[], &ms);
        assert!(received(&actions).is_empty(), "{actions:?}");
    }

    #[test]
    fn 組の要求は組の最初の時刻で並ぶ() {
        let ms = vec![
            queued("claude", "sandbox-dev", Priority::Waiting, 1_000),
            in_flight("reboot-node", "node-c", 0, 10_000),
        ];
        let mut ms = ms;
        ms[1].batch = Some(Batch {
            id: "reboot-1".into(),
            first_sent_at: 0,
        });
        // ノードを受け取った後に送った開発環境の要求（sent_at 2000）も、並べる時刻は 0 + 1800 で Claude（1000）より後。
        ms.push(batch_member(
            "reboot-sandbox",
            "sandbox-dev",
            "reboot-1",
            0,
            2_000,
        ));
        assert_eq!(
            received(&decide(2_100, &settings(), &[], &ms)),
            vec!["claude"]
        );

        // Claude が 1800 より後に送っていれば、組の要求が先。
        ms[0].sent_at = 1_900;
        assert_eq!(
            received(&decide(2_100, &settings(), &[], &ms)),
            vec!["reboot-sandbox"]
        );
    }

    #[test]
    fn 同じ資源を取り合う2つの組は行き詰まらない() {
        // 2 つの組がどちらも node-c と sandbox-dev を使う。ID の順に受け取るので、先に node を受け取った組だけが sandbox に進む。
        let ms = vec![
            batch_member("a-node", "node-c", "a", 0, 0),
            batch_member("a-sandbox", "sandbox-dev", "a", 0, 0),
            batch_member("b-node", "node-c", "b", 10, 10),
            batch_member("b-sandbox", "sandbox-dev", "b", 10, 10),
        ];
        let actions = decide(100, &settings(), &[], &ms);
        assert_eq!(received(&actions), vec!["a-node", "a-sandbox"]);
    }

    #[test]
    fn 同じ入力からは同じ手が出る() {
        let ms = vec![
            queued("x", "machine-a", Priority::Waiting, 10),
            queued("y", "sandbox-dev", Priority::Unattended, 10),
        ];
        assert_eq!(
            decide(100, &settings(), &[], &ms),
            decide(100, &settings(), &[], &ms)
        );
    }

    #[test]
    fn 名前の仮の値は1か所から作られる() {
        assert_eq!(
            crate::names::message_group_label(),
            format!("{}/message-group-id", crate::names::API_GROUP)
        );
    }

    fn pause(group: &str, interrupt_in_flight: bool) -> GroupPause {
        GroupPause {
            group: group.to_string(),
            interrupt_in_flight,
        }
    }

    #[test]
    fn 止められたグループは受け取られず_ほかのグループは受け取られる() {
        let ms = [
            queued("a", "machine-a", Priority::Waiting, 10),
            queued("b", "node-s", Priority::Waiting, 10),
        ];
        let actions = decide(100, &settings(), &[pause("machine-a", true)], &ms);
        assert_eq!(received(&actions), vec!["b"]);
    }

    #[test]
    fn 中断を頼む止めでは_受け取り中はデッドレターになり_待ちは残る() {
        let ms = [
            in_flight("holder", "machine-a", 10, 5_000),
            queued("next", "machine-a", Priority::Unattended, 20),
        ];
        let actions = decide(100, &settings(), &[pause("machine-a", true)], &ms);
        assert_eq!(
            ended(&actions),
            vec![("holder", State::DeadLetter, Reason::GroupPaused)]
        );
        assert!(received(&actions).is_empty());
    }

    #[test]
    fn 中断を頼まない止めでは_受け取り中は続き_次は受け取られない() {
        let ms = [
            in_flight("holder", "machine-a", 10, 5_000),
            queued("next", "machine-a", Priority::Waiting, 20),
        ];
        let actions = decide(100, &settings(), &[pause("machine-a", false)], &ms);
        assert!(ended(&actions).is_empty());
        assert!(received(&actions).is_empty());
    }

    #[test]
    fn 止めを外すと_グループの先頭から受け取られる() {
        let ms = [
            queued("first", "machine-a", Priority::Waiting, 10),
            queued("second", "machine-a", Priority::Waiting, 20),
        ];
        let paused = decide(100, &settings(), &[pause("machine-a", true)], &ms);
        assert!(received(&paused).is_empty());
        let resumed = decide(101, &settings(), &[], &ms);
        assert_eq!(received(&resumed), vec!["first"]);
    }

    #[test]
    fn 止めている間_保持期間の1秒前までは待ちのまま() {
        let s = settings();
        let ms = [queued("old", "machine-a", Priority::Waiting, 0)];
        let actions = decide(s.retention - 1, &s, &[pause("machine-a", true)], &ms);
        assert!(ended(&actions).is_empty());
        assert!(received(&actions).is_empty());
    }

    #[test]
    fn 止めている間も保持期間は進む() {
        let s = settings();
        let ms = [queued("old", "machine-a", Priority::Waiting, 0)];
        let actions = decide(s.retention + 1, &s, &[pause("machine-a", true)], &ms);
        assert_eq!(
            ended(&actions),
            vec![("old", State::Expired, Reason::RetentionExpired)]
        );
    }

    #[test]
    fn 止めても_消された受け取り中は使い終わりとして終わる() {
        let mut holder = in_flight("holder", "machine-a", 10, 5_000);
        holder.deleted = true;
        let actions = decide(100, &settings(), &[pause("machine-a", true)], &[holder]);
        assert_eq!(
            ended(&actions),
            vec![("holder", State::Deleted, Reason::Deleted)]
        );
    }
}
