//! 入口が使う道具の部品。送る・待つ・延長・消す・取り下げる・一覧・止める・止めを外す。
//!
//! コマンド（`occupancy`）も、この部品を呼ぶだけ。プログラムから呼ぶ入口（Slack の bot、資源の係など）も同じ部品を使う。
//!
//! - 書くのは spec だけ（status は順番係だけが書く）。受け取る・期限切れ・保持期間切れは順番係の中で起きる。
//! - 事前条件（延長と消すは受け取り中、取り下げは待ち）は、読んだ状態で確かめ、読んだときの resourceVersion をつけて書く。
//!   間で順番係が状態を変えたら 409 で断られるので、読み直して確かめ直す（確かめた状態と違う状態に書かない）。
//! - 送るのは冪等：同じ名前の要求があれば、新しく作らずにその要求を返す（SQS の `MessageDeduplicationId` にあたる）。

use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use kube::api::{Api, DynamicObject, ListParams, Patch, PatchParams, PostParams};
use kube::runtime::watcher;
use kube::{Client, ResourceExt};
use serde_json::{Value, json};

use crate::cluster::{occupancy_resource, pause_resource};
use crate::crd::{ChangeVisibility, OccupancySpec, OccupancyStatus, format_time, parse_time};
use crate::names;

/// 順に反する待ち（すでに資源を持つ占有者が、ID が前の資源を後から待つ）の上限の秒数。
pub const OUT_OF_ORDER_WAIT_LIMIT: u64 = 300;

/// 409 で断られたときに読み直す回数。
const RETRIES: usize = 5;

#[derive(Debug)]
pub enum Error {
    Kube(kube::Error),
    /// 要求が無い。
    NotFound(String),
    /// 事前条件に合わない（今の状態と、その操作ができる状態）。
    State {
        name: String,
        state: String,
        want: &'static str,
    },
    /// 読めない値。
    Invalid(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Kube(e) => write!(f, "k8s の API：{e}"),
            Error::NotFound(n) => write!(f, "要求 {n} が無い"),
            Error::State { name, state, want } => {
                write!(
                    f,
                    "要求 {name} は {state} なので、この操作はできない（{want} のときだけできる）"
                )
            }
            Error::Invalid(e) => write!(f, "{e}"),
        }
    }
}

impl From<kube::Error> for Error {
    fn from(e: kube::Error) -> Self {
        match e {
            kube::Error::Api(ref s) if s.code == 404 => Error::NotFound(s.message.clone()),
            e => Error::Kube(e),
        }
    }
}

fn is_conflict(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 409)
}

fn occupancies(client: &Client, namespace: &str) -> Api<DynamicObject> {
    Api::namespaced_with(client.clone(), namespace, &occupancy_resource())
}

/// 要求 1 件の、道具が使う読み取り。
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub name: String,
    pub spec: OccupancySpec,
    pub status: OccupancyStatus,
    pub resource_version: Option<String>,
    /// `metadata.creationTimestamp`（RFC 3339）。
    pub created_at: String,
}

impl Message {
    /// 今の状態の名前。順番係がまだ書いていなければ `Queued`（送っただけの要求は待ち）。
    pub fn state(&self) -> &str {
        self.status.state.as_deref().unwrap_or("Queued")
    }

    fn from_object(o: &DynamicObject) -> Result<Self, Error> {
        let name = o.name_any();
        let spec = serde_json::from_value(o.data["spec"].clone())
            .map_err(|e| Error::Invalid(format!("要求 {name} の spec が読めない：{e}")))?;
        let status = match o.data.get("status") {
            None | Some(Value::Null) => OccupancyStatus::default(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| Error::Invalid(format!("要求 {name} の status が読めない：{e}")))?,
        };
        Ok(Message {
            name,
            spec,
            status,
            resource_version: o.metadata.resource_version.clone(),
            created_at: o
                .metadata
                .creation_timestamp
                .as_ref()
                .map(|t| t.0.to_string())
                .unwrap_or_default(),
        })
    }
}

/// 要求を 1 件読む。
pub async fn get_message(client: &Client, namespace: &str, name: &str) -> Result<Message, Error> {
    match occupancies(client, namespace).get_opt(name).await? {
        Some(o) => Message::from_object(&o),
        None => Err(Error::NotFound(name.to_string())),
    }
}

/// 送った結果。
#[derive(Debug)]
pub struct Sent {
    pub message: Message,
    /// 新しく作ったか（false なら、同じ名前の要求が既にあった）。
    pub created: bool,
    /// 既にあった要求の spec が、送ろうとした spec と違うか（送り手の名前の付け方の誤りを知らせるため）。
    pub differs: bool,
}

/// 送る（`send-message`）。同じ名前の要求が既にあれば、作らずにその要求を返す（成功）。
pub async fn send_message(
    client: &Client,
    namespace: &str,
    name: &str,
    spec: &OccupancySpec,
    annotations: &BTreeMap<String, String>,
) -> Result<Sent, Error> {
    let api = occupancies(client, namespace);
    let object: DynamicObject = serde_json::from_value(json!({
        "apiVersion": format!("{}/{}", names::API_GROUP, names::API_VERSION),
        "kind": names::MESSAGE_KIND,
        "metadata": {"name": name, "namespace": namespace, "annotations": annotations},
        "spec": spec,
    }))
    .map_err(|e| Error::Invalid(format!("要求が組み立てられない：{e}")))?;
    match api.create(&PostParams::default(), &object).await {
        Ok(o) => Ok(Sent {
            message: Message::from_object(&o)?,
            created: true,
            differs: false,
        }),
        Err(kube::Error::Api(s)) if s.code == 409 && s.reason == "AlreadyExists" => {
            let message = get_message(client, namespace, name).await?;
            let differs = &message.spec != spec;
            Ok(Sent {
                message,
                created: false,
                differs,
            })
        }
        Err(e) => Err(e.into()),
    }
}

/// 事前条件を確かめて spec に書く。409 で断られたら読み直して確かめ直す。
async fn patch_spec<F>(
    client: &Client,
    namespace: &str,
    name: &str,
    want: &'static str,
    ok: fn(&str) -> bool,
    spec_patch: F,
) -> Result<Message, Error>
where
    F: Fn(&Message) -> Value,
{
    let api = occupancies(client, namespace);
    for _ in 0..RETRIES {
        let m = get_message(client, namespace, name).await?;
        if !ok(m.state()) {
            return Err(Error::State {
                name: name.to_string(),
                state: m.state().to_string(),
                want,
            });
        }
        let patch = json!({
            "metadata": {"resourceVersion": m.resource_version},
            "spec": spec_patch(&m),
        });
        match api
            .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
        {
            Ok(o) => return Message::from_object(&o),
            Err(e) if is_conflict(&e) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Invalid(format!(
        "要求 {name} の書き込みが {RETRIES} 回続けて断られた（ほかの書き手と取り合っている）"
    )))
}

fn in_flight(s: &str) -> bool {
    s == "InFlight"
}

fn queued(s: &str) -> bool {
    s == "Queued"
}

/// 延長（`change-message-visibility`）。受け取り中の要求に、今から `seconds` 秒持つ頼みを書く。
/// 延長の上限（`maxHoldSeconds`）を超える頼みは、順番係が上限まで延ばして理由に書く。
pub async fn change_message_visibility(
    client: &Client,
    namespace: &str,
    name: &str,
    seconds: i64,
    now: i64,
) -> Result<Message, Error> {
    let requested_at = format_time(now);
    patch_spec(client, namespace, name, "InFlight", in_flight, move |_| {
        json!({"changeVisibility": ChangeVisibility { seconds, requested_at: requested_at.clone() }})
    })
    .await
}

/// 消す（`delete-message`）。受け取り中の要求を使い終わる。
pub async fn delete_message(
    client: &Client,
    namespace: &str,
    name: &str,
) -> Result<Message, Error> {
    patch_spec(
        client,
        namespace,
        name,
        "InFlight",
        in_flight,
        |_| json!({"deleted": true}),
    )
    .await
}

/// 取り下げる（`cancel-message`）。待ちの要求を、順番係が渡さずに `Cancelled` にする。
pub async fn cancel_message(
    client: &Client,
    namespace: &str,
    name: &str,
) -> Result<Message, Error> {
    patch_spec(
        client,
        namespace,
        name,
        "Queued",
        queued,
        |_| json!({"deleted": true}),
    )
    .await
}

/// 待った結果。
#[derive(Debug, PartialEq)]
pub enum Waited {
    /// 受け取られた（占有が始まった）。
    Received(Message),
    /// 受け取られずに終わった（取り下げ・保持期間切れ・送ったときの検査で断ったなど）。
    Ended(Message),
    /// 要求が消えた（履歴の保持を過ぎたか、だれかが消した）。
    Gone,
    /// 上限を過ぎた。`cancelled` は、取り下げを書いたか。
    TimedOut { cancelled: bool, limit: u64 },
}

/// 順に反する待ちか：同じ占有者（`spec.holder` が同じ）が、待つ要求のグループ ID より後ろの ID の資源を、すでに受け取っている。
/// 受け取っている要求の名前を返す。
pub async fn out_of_order_holding(
    client: &Client,
    namespace: &str,
    waiting: &Message,
) -> Result<Vec<String>, Error> {
    let items = occupancies(client, namespace)
        .list(&ListParams::default())
        .await?
        .items;
    let mut held = Vec::new();
    for o in &items {
        let Ok(m) = Message::from_object(o) else {
            continue;
        };
        if m.name != waiting.name
            && m.state() == "InFlight"
            && m.spec.holder == waiting.spec.holder
            && m.spec.message_group_id > waiting.spec.message_group_id
        {
            held.push(m.name);
        }
    }
    Ok(held)
}

/// 待つ上限の秒数と、上限で取り下げるか。順に反する待ちなら、上限を [`OUT_OF_ORDER_WAIT_LIMIT`] までに縮め、必ず取り下げる。
pub fn wait_limit(timeout: u64, cancel_on_timeout: bool, out_of_order: bool) -> (u64, bool) {
    if out_of_order {
        (timeout.min(OUT_OF_ORDER_WAIT_LIMIT), true)
    } else {
        (timeout, cancel_on_timeout)
    }
}

/// 待つ（`wait`）。受け取られるか、終わるか、上限を過ぎるまで待つ。上限は、順に反する待ちなら 300 秒まで縮め、
/// 上限で必ず取り下げる（輪を作らないため）。
pub async fn wait(
    client: &Client,
    namespace: &str,
    name: &str,
    timeout: u64,
    cancel_on_timeout: bool,
) -> Result<Waited, Error> {
    let first = get_message(client, namespace, name).await?;
    let holding = out_of_order_holding(client, namespace, &first).await?;
    let (limit, cancel) = wait_limit(timeout, cancel_on_timeout, !holding.is_empty());
    if !holding.is_empty() {
        eprintln!(
            "順に反する待ち（同じ占有者が、後ろの ID の資源を持っている：{}）なので、上限を {limit} 秒にし、上限で取り下げる",
            holding.join(",")
        );
    }
    let api = occupancies(client, namespace);
    let config = watcher::Config::default().fields(&format!("metadata.name={name}"));
    let watch = async {
        // 知らせの始まり（Init）でも今の状態が流れてくるので、読んでから watch を始めるまでの間の変化も取りこぼさない
        let mut stream = watcher(api, config).boxed();
        while let Some(ev) = stream.next().await {
            let object = match ev {
                Ok(watcher::Event::Apply(o)) | Ok(watcher::Event::InitApply(o)) => o,
                Ok(watcher::Event::Delete(_)) => return Ok(Waited::Gone),
                Ok(_) => continue,
                // 知らせが切れたら watcher が張り直す
                Err(_) => continue,
            };
            let m = Message::from_object(&object)?;
            match m.state() {
                "InFlight" => return Ok(Waited::Received(m)),
                "Queued" => continue,
                _ => return Ok(Waited::Ended(m)),
            }
        }
        Ok(Waited::Gone)
    };
    match tokio::time::timeout(Duration::from_secs(limit), watch).await {
        Ok(r) => r,
        Err(_) => {
            let mut cancelled = false;
            if cancel {
                match cancel_message(client, namespace, name).await {
                    Ok(_) => cancelled = true,
                    // 上限と同時に受け取られた：受け取り中のまま返すと占有者が知らないまま持ち続けるので、消してから上限と返す
                    Err(Error::State { ref state, .. }) if state == "InFlight" => {
                        delete_message(client, namespace, name).await?;
                        cancelled = true;
                    }
                    Err(Error::State { .. }) | Err(Error::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(Waited::TimedOut { cancelled, limit })
        }
    }
}

/// 一覧（`list-messages`）の 1 行。並べる時刻の順。
pub async fn list_messages(
    client: &Client,
    namespace: &str,
    group: Option<&str>,
    state: Option<&str>,
) -> Result<Vec<Message>, Error> {
    let items = occupancies(client, namespace)
        .list(&ListParams::default())
        .await?
        .items;
    let mut out: Vec<Message> = items
        .iter()
        .filter_map(|o| Message::from_object(o).ok())
        .filter(|m| group.is_none_or(|g| m.spec.message_group_id == g))
        .filter(|m| state.is_none_or(|s| m.state() == s))
        .collect();
    // 並べる時刻、同じなら送った時刻、それも同じなら名前。順番係がまだ書いていない要求は、作られた時刻で並べる
    let key = |m: &Message| {
        let sent = m
            .status
            .sent_at
            .as_deref()
            .and_then(parse_time)
            .or_else(|| parse_time(&m.created_at))
            .unwrap_or(i64::MAX);
        let order = m
            .status
            .order_at
            .as_deref()
            .and_then(parse_time)
            .unwrap_or(sent);
        (order, sent, m.name.clone())
    };
    out.sort_by_key(key);
    Ok(out)
}

/// 止める（`pause-group`）。グループ ID と同じ名前の `OccupancyGroupPause` を作る。既にあれば、そのままにして false を返す。
pub async fn pause_group(
    client: &Client,
    namespace: &str,
    group: &str,
    reason: &str,
    interrupt_in_flight: bool,
) -> Result<bool, Error> {
    let api: Api<DynamicObject> =
        Api::namespaced_with(client.clone(), namespace, &pause_resource());
    let object: DynamicObject = serde_json::from_value(json!({
        "apiVersion": format!("{}/{}", names::API_GROUP, names::API_VERSION),
        "kind": names::PAUSE_KIND,
        "metadata": {"name": group, "namespace": namespace},
        "spec": {"interruptInFlight": interrupt_in_flight, "reason": reason},
    }))
    .map_err(|e| Error::Invalid(format!("止める印が組み立てられない：{e}")))?;
    match api.create(&PostParams::default(), &object).await {
        Ok(_) => Ok(true),
        Err(kube::Error::Api(s)) if s.code == 409 && s.reason == "AlreadyExists" => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// 止めを外す（`resume-group`）。止めていなければ false を返す。
pub async fn resume_group(client: &Client, namespace: &str, group: &str) -> Result<bool, Error> {
    let api: Api<DynamicObject> =
        Api::namespaced_with(client.clone(), namespace, &pause_resource());
    match api.delete(group, &Default::default()).await {
        Ok(_) => Ok(true),
        Err(kube::Error::Api(s)) if s.code == 404 => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 順に反する待ちは上限が300秒に縮み必ず取り下げる() {
        assert_eq!(wait_limit(600, false, true), (300, true));
        assert_eq!(wait_limit(60, false, true), (60, true));
    }

    #[test]
    fn 順に沿った待ちは渡した上限と取り下げの指定のまま() {
        assert_eq!(wait_limit(600, false, false), (600, false));
        assert_eq!(wait_limit(600, true, false), (600, true));
    }
}
