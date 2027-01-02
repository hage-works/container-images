//! 順番係が k8s の API を読み書きする部分。
//!
//! 1 回の周回：キュー・止める印・キューの全部の要求を読み、持ち主がまだいるかを調べ、[`plan`](crate::reconcile::plan)
//! の結果を、読んだときの resourceVersion をつけて status のサブリソースに書く。グループ ID と状態は
//! ラベルにも写す（`kubectl get -l` で 1 つの資源の並びを読むため）。書き込みが 409 で断られたら、その周回を
//! やめて次の周回で全部を読み直す（今の状態から決めるので、読み直せば正しいところへ寄る）。

use std::collections::BTreeMap;

use kube::api::{Api, DynamicObject, ListParams, Patch, PatchParams, PostParams};
use kube::core::{ApiResource, GroupVersionKind};
use kube::{Client, discovery};
use serde_json::{Value, json};

use crate::crd::{Observed, OccupancySpec, OccupancyStatus, QueueSpec};
use crate::decide::{GroupPause, Seconds};
use crate::names;
use crate::reconcile::{QueueStatus, Write, current_queue, expired_history, plan, queue_statuses};

fn resource(kind: &str, plural: &str) -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(names::API_GROUP, names::API_VERSION, kind),
        plural,
    )
}

/// `Occupancy` の API の場所。
pub fn occupancy_resource() -> ApiResource {
    resource(names::MESSAGE_KIND, "occupancies")
}

/// `OccupancyQueue` の API の場所。
pub fn queue_resource() -> ApiResource {
    resource(names::QUEUE_KIND, "occupancyqueues")
}

/// `OccupancyGroupPause` の API の場所。
pub fn pause_resource() -> ApiResource {
    resource(names::PAUSE_KIND, "occupancygrouppauses")
}

/// 1 回の周回の結果。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Round {
    /// 書いた status の数。
    pub written: usize,
    /// 残す長さを過ぎて消した履歴の数。
    pub deleted: usize,
    /// 409 で断られ、読み直しが要るか。
    pub conflicted: bool,
    /// 読めずに飛ばした要求の名前と理由（status が読めない要求など）。
    pub skipped: Vec<(String, String)>,
}

#[derive(Debug)]
pub enum Error {
    Kube(kube::Error),
    Queue(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Kube(e) => write!(f, "k8s の API：{e}"),
            Error::Queue(e) => write!(f, "キュー：{e}"),
        }
    }
}

impl From<kube::Error> for Error {
    fn from(e: kube::Error) -> Self {
        Error::Kube(e)
    }
}

fn is_conflict(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 409)
}

/// 持ち主のオブジェクト（`spec.holder.instance.objectRef`）が、同じ uid でまだあるか。
/// objectRef が無い持ち主（k8s のオブジェクトでないもの）は、いるとみなす（期限で切る）。
async fn holder_present(
    client: &Client,
    namespace: &str,
    holder: &Value,
) -> Result<bool, kube::Error> {
    let Some(r) = holder.pointer("/instance/objectRef") else {
        return Ok(true);
    };
    let (Some(api_version), Some(kind), Some(name), Some(uid)) = (
        r["apiVersion"].as_str(),
        r["kind"].as_str(),
        r["name"].as_str(),
        r["uid"].as_str(),
    ) else {
        return Ok(true);
    };
    let (group, version) = match api_version.split_once('/') {
        Some((g, v)) => (g, v),
        None => ("", api_version),
    };
    let (ar, caps) =
        discovery::pinned_kind(client, &GroupVersionKind::gvk(group, version, kind)).await?;
    let ns = r["namespace"].as_str().unwrap_or(namespace);
    let api: Api<DynamicObject> = match caps.scope {
        discovery::Scope::Cluster => Api::all_with(client.clone(), &ar),
        discovery::Scope::Namespaced => Api::namespaced_with(client.clone(), ns, &ar),
    };
    Ok(api
        .get_opt(name)
        .await?
        .is_some_and(|o| o.metadata.uid.as_deref() == Some(uid)))
}

/// キュー 1 本で、1 回の周回を流す。`now` は Unix 時刻の秒。
pub async fn round(
    client: &Client,
    namespace: &str,
    queue_name: &str,
    now: Seconds,
) -> Result<Round, Error> {
    let queues: Api<DynamicObject> =
        Api::namespaced_with(client.clone(), namespace, &queue_resource());
    let queue = queues.get(queue_name).await?;
    let queue: QueueSpec = serde_json::from_value(queue.data["spec"].clone())
        .map_err(|e| Error::Queue(format!("{queue_name} の spec が読めない：{e}")))?;

    let pauses: Api<DynamicObject> =
        Api::namespaced_with(client.clone(), namespace, &pause_resource());
    let pauses: Vec<GroupPause> = pauses
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter_map(|p| {
            Some(GroupPause {
                group: p.metadata.name?,
                interrupt_in_flight: p.data["spec"]["interruptInFlight"]
                    .as_bool()
                    .unwrap_or(false),
            })
        })
        .collect();

    let api: Api<DynamicObject> =
        Api::namespaced_with(client.clone(), namespace, &occupancy_resource());
    let objects = api.list(&ListParams::default()).await?.items;
    let mut result = Round::default();
    let mut items = Vec::new();
    let mut by_name: BTreeMap<String, DynamicObject> = BTreeMap::new();
    for o in objects {
        let Some(name) = o.metadata.name.clone() else {
            continue;
        };
        if o.data["spec"]["queue"].as_str() != Some(queue_name) {
            continue;
        }
        let spec: OccupancySpec = match serde_json::from_value(o.data["spec"].clone()) {
            Ok(s) => s,
            Err(e) => {
                result.skipped.push((name, format!("spec が読めない：{e}")));
                continue;
            }
        };
        let status: OccupancyStatus = match o.data.get("status") {
            None => OccupancyStatus::default(),
            Some(v) => match serde_json::from_value(v.clone()) {
                Ok(s) => s,
                Err(e) => {
                    result
                        .skipped
                        .push((name, format!("status が読めない：{e}")));
                    continue;
                }
            },
        };
        let created_at = o
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|t| t.0.to_string())
            .unwrap_or_default();
        let present = holder_present(client, namespace, &spec.holder).await?;
        items.push(Observed {
            name: name.clone(),
            created_at,
            spec,
            status,
            holder_present: present,
        });
        by_name.insert(name, o);
    }

    // 残す長さを過ぎた履歴を消す（消せなくても次の周回でまた消す）
    for name in expired_history(now, &queue, &items) {
        match api.delete(&name, &Default::default()).await {
            Ok(_) => result.deleted += 1,
            Err(kube::Error::Api(s)) if s.code == 404 || s.code == 409 => {}
            Err(e) => return Err(e.into()),
        }
    }

    let expired = expired_history(now, &queue, &items);
    let mut after: BTreeMap<String, OccupancyStatus> = items
        .iter()
        .map(|o| (o.name.clone(), o.status.clone()))
        .collect();
    for Write { name, status } in plan(now, &queue, &pauses, &items) {
        let mut obj = by_name[&name].clone();
        obj.data["status"] = serde_json::to_value(&status).expect("status は JSON にできる");
        // resourceVersion は読んだときの値のまま。先に誰かが書いていれば 409 で断られる。
        match api
            .replace_status(&name, &PostParams::default(), &obj)
            .await
        {
            Ok(written) => {
                result.written += 1;
                by_name.insert(name.clone(), written);
                after.insert(name, status);
            }
            Err(e) if is_conflict(&e) => {
                result.conflicted = true;
                return Ok(result);
            }
            Err(e) => return Err(e.into()),
        }
    }

    // グループ ID・状態・今いるキューをラベルに写す（status が変わらない要求にも、欠けていれば写す）。
    let now_items: Vec<Observed> = items
        .iter()
        .filter(|o| !expired.contains(&o.name))
        .map(|o| Observed {
            status: after[&o.name].clone(),
            ..o.clone()
        })
        .collect();
    for o in &now_items {
        if o.status.state.is_some() {
            label(
                &api,
                &by_name[&o.name],
                &o.status,
                current_queue(queue_name, &queue, o),
            )
            .await?;
        }
    }

    // キューとデッドレターの先の長さを、キューの status に書く（変わったときだけ）。
    for (name, st) in queue_statuses(queue_name, &queue, &now_items) {
        write_queue_status(&queues, &name, &st).await?;
    }
    Ok(result)
}

/// キューの status を書く（キューが無いか、値が同じなら何もしない）。
async fn write_queue_status(
    queues: &Api<DynamicObject>,
    name: &str,
    st: &QueueStatus,
) -> Result<(), Error> {
    let Some(mut q) = queues.get_opt(name).await? else {
        return Ok(());
    };
    let want = serde_json::to_value(st).expect("status は JSON にできる");
    if q.data.get("status") == Some(&want) {
        return Ok(());
    }
    q.data["status"] = want;
    match queues
        .replace_status(name, &PostParams::default(), &q)
        .await
    {
        Ok(_) => Ok(()),
        Err(e) if is_conflict(&e) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// グループ ID・状態・今いるキューをラベルに写す（違っていれば）。
async fn label(
    api: &Api<DynamicObject>,
    obj: &DynamicObject,
    status: &OccupancyStatus,
    queue: &str,
) -> Result<(), Error> {
    let Some(name) = obj.metadata.name.as_deref() else {
        return Ok(());
    };
    let group = obj.data["spec"]["messageGroupId"]
        .as_str()
        .unwrap_or_default();
    let state = status.state.as_deref().unwrap_or_default();
    let labels = obj.metadata.labels.clone().unwrap_or_default();
    // ラベルの値は 63 文字までで、英数字で始まり英数字で終わる（グループ ID は 128 文字まで書けるので、写せないものは写さない）。
    let want: Vec<(String, &str)> = [
        (names::message_group_label(), group),
        (names::state_label(), state),
        (names::queue_label(), queue),
    ]
    .into_iter()
    .filter(|(_, v)| label_value_ok(v))
    .collect();
    if want
        .iter()
        .all(|(k, v)| labels.get(k).map(String::as_str) == Some(*v))
    {
        return Ok(());
    }
    let patch = json!({"metadata": {"labels": want.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<serde_json::Map<_, _>>()}});
    match api
        .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
    {
        Ok(_) => Ok(()),
        Err(e) if is_conflict(&e) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// k8s のラベルの値として書けるか（「must be 63 characters or less ... begin and end with an alphanumeric character」）。
pub fn label_value_ok(v: &str) -> bool {
    let b = v.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b.first().is_some_and(u8::is_ascii_alphanumeric)
        && b.last().is_some_and(u8::is_ascii_alphanumeric)
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ラベルに写せるグループ_id_の境目() {
        assert!(label_value_ok("machine-a"));
        assert!(label_value_ok(&"a".repeat(63)));
        assert!(!label_value_ok(&"a".repeat(64)));
        assert!(!label_value_ok("-a"));
        assert!(!label_value_ok("a/b"));
        assert!(!label_value_ok(""));
    }
}
