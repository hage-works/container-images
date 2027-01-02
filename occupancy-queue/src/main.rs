//! 順番係。キュー 1 本の要求を読み、status を書き換える。
//!
//! 使い方：occupancy-queue --namespace <名前空間> [--queue <キュー>] [--interval <秒>] [--once]
//!                          [--leader-lease <Lease の名前>] [--holder <自分の名前>]
//! - 要求と止める印の知らせ（watch）を受けたらすぐ、知らせが無くても `--interval` 秒おきに周回する。
//!   周回は今の状態から決めるので、知らせを取りこぼしても次の周回で正しいところへ寄る。
//! - 周回するのは、Lease `--leader-lease`（既定 occupancy-queue-leader）を持っている 1 つだけ（リーダー選出）。
//!   正しさはリーダー選出に頼らない（書き込みは resourceVersion つき）。2 つ同時に動いても、無駄な書き込みが増えるだけ。
//! - `--once`：リーダー選出も知らせも使わず、断られなくなるまで周回して終わる（試験と手での確かめ）。
//!
//! クラスタへの接続は、Pod の中ならその ServiceAccount、外なら KUBECONFIG（kube-rs の Config::infer）。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::{StreamExt, stream};
use kube::api::{Api, DynamicObject};
use kube::runtime::watcher;
use kube_leader_election::{LeaseLock, LeaseLockParams, LeaseLockResult};
use occupancy_queue::cluster;

/// リーダーの Lease の長さ。周回のたびに延ばす。
const LEASE_TTL: Duration = Duration::from_secs(15);

fn usage() -> ! {
    eprintln!(
        "使い方：occupancy-queue --namespace <名前空間> [--queue <キュー>] [--interval <秒>] [--once] [--leader-lease <名前>] [--holder <名前>]"
    );
    std::process::exit(2);
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut namespace = None;
    let mut queue = "default".to_string();
    let mut interval = 5u64;
    let mut once = false;
    let mut leader_lease = "occupancy-queue-leader".to_string();
    let mut holder = std::env::var("POD_NAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| format!("occupancy-queue-{}", std::process::id()));
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--namespace" => namespace = Some(args.next().unwrap_or_else(|| usage())),
            "--queue" => queue = args.next().unwrap_or_else(|| usage()),
            "--interval" => {
                interval = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--leader-lease" => leader_lease = args.next().unwrap_or_else(|| usage()),
            "--holder" => holder = args.next().unwrap_or_else(|| usage()),
            "--once" => once = true,
            _ => usage(),
        }
    }
    let namespace = namespace.unwrap_or_else(|| usage());
    let client = match kube::Client::try_default().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("クラスタにつなげない：{e}");
            std::process::exit(1);
        }
    };

    if once {
        loop {
            match cluster::round(&client, &namespace, &queue, now()).await {
                Ok(r) => {
                    report(&r);
                    if !r.conflicted {
                        return;
                    }
                }
                Err(e) => {
                    eprintln!("周回が失敗した：{e}");
                    std::process::exit(1);
                }
            }
            // 断られたら、少し待って全部を読み直す
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    // 要求と止める印の知らせ。どちらも「何か変わった」ことだけを使い、中身は周回で読み直す。
    let messages: Api<DynamicObject> =
        Api::namespaced_with(client.clone(), &namespace, &cluster::occupancy_resource());
    let pauses: Api<DynamicObject> =
        Api::namespaced_with(client.clone(), &namespace, &cluster::pause_resource());
    let mut changes = stream::select(
        watcher(messages, watcher::Config::default()).map(|_| ()),
        watcher(pauses, watcher::Config::default()).map(|_| ()),
    )
    .boxed();

    let lock = LeaseLock::new(
        client.clone(),
        &namespace,
        LeaseLockParams {
            lease_name: leader_lease,
            holder_id: holder.clone(),
            lease_ttl: LEASE_TTL,
        },
    );
    let mut leading = false;
    loop {
        match lock.try_acquire_or_renew().await {
            Ok(LeaseLockResult::Acquired(_)) => {
                if !leading {
                    eprintln!("リーダーになった：{holder}");
                }
                leading = true;
            }
            Ok(LeaseLockResult::NotAcquired(_)) => {
                if leading {
                    eprintln!("リーダーでなくなった：{holder}");
                }
                leading = false;
            }
            Err(e) => {
                eprintln!("リーダーの Lease を読み書きできない：{e}");
                leading = false;
            }
        }
        if leading {
            match cluster::round(&client, &namespace, &queue, now()).await {
                Ok(r) => report(&r),
                Err(e) => eprintln!("周回が失敗した：{e}"),
            }
        }
        // 知らせか、間隔か、Lease を延ばす時刻のどれか早いほうまで待つ
        let wait = Duration::from_secs(interval).min(LEASE_TTL / 3);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = changes.next() => {
                // 続けて来た知らせはまとめて 1 回の周回にする
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

fn report(r: &cluster::Round) {
    for (name, why) in &r.skipped {
        eprintln!("飛ばした：{name}（{why}）");
    }
    if r.written > 0 || r.deleted > 0 || r.conflicted {
        eprintln!(
            "書いた：{} 件、消した：{} 件{}",
            r.written,
            r.deleted,
            if r.conflicted {
                "（断られたので読み直す）"
            } else {
                ""
            }
        );
    }
}
