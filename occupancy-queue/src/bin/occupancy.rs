//! 入口の道具。AWS CLI の `aws sqs <操作>` と同じ形で、操作の名前を最初に書く。
//!
//! 使い方：occupancy <操作> --namespace <名前空間> [引数...]
//!   send-message               --name <名前> --message-group-id <資源の ID> --priority <100|50> --holder <JSON> --purpose-kind <種類>
//!                              [--purpose-note <メモ>] [--queue <キュー>] [--visibility-timeout-seconds <秒>] [--max-hold-seconds <秒>]
//!                              [--batch-id <組の ID> --batch-groups <資源の ID,...>]
//!   wait                       --name <名前> --timeout <秒> [--cancel-on-timeout]
//!   change-message-visibility  --name <名前> --seconds <秒>
//!   delete-message             --name <名前>
//!   cancel-message             --name <名前>
//!   list-messages              [--message-group-id <資源の ID>] [--state <状態>] [--output table|json]
//!   pause-group                --message-group-id <資源の ID> --reason <理由> [--interrupt-in-flight]
//!   resume-group               --message-group-id <資源の ID>
//!
//! 出力：send-message・change-message-visibility・delete-message・cancel-message・wait は、要求の名前と状態を JSON の 1 行で書く。
//! 終了コード：0 成功（wait は受け取られた）、1 失敗、2 使い方の誤り、3 wait で受け取られずに終わった、4 wait の上限を過ぎた、
//! 5 wait の間に要求が消えた。
//!
//! クラスタへの接続は、Pod の中ならその ServiceAccount、外なら KUBECONFIG（kube-rs の Config::infer）。

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use occupancy_queue::client::{self, Message, Waited};
use occupancy_queue::crd::{BatchSpec, OccupancySpec, Purpose};
use serde_json::{Value, json};

fn usage() -> ! {
    eprintln!(
        "使い方：occupancy <send-message|wait|change-message-visibility|delete-message|cancel-message|list-messages|pause-group|resume-group> --namespace <名前空間> [引数...]（詳しくは README）"
    );
    std::process::exit(2);
}

fn fail(e: impl std::fmt::Display) -> ! {
    eprintln!("{e}");
    std::process::exit(1);
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `--名前 値` と `--名前`（値の無い印）を読む。
struct Args {
    values: BTreeMap<String, String>,
    flags: Vec<String>,
    repeated: Vec<(String, String)>,
}

const FLAGS: &[&str] = &["--cancel-on-timeout", "--interrupt-in-flight"];

/// 何度でも渡せる引数（`--annotation 名前=値`）。
const REPEATED: &[&str] = &["--annotation"];

impl Args {
    fn parse(args: impl Iterator<Item = String>) -> Self {
        let mut values = BTreeMap::new();
        let mut flags = Vec::new();
        let mut repeated = Vec::new();
        let mut args = args.peekable();
        while let Some(a) = args.next() {
            if !a.starts_with("--") {
                usage();
            }
            if FLAGS.contains(&a.as_str()) {
                flags.push(a);
                continue;
            }
            let v = args.next().unwrap_or_else(|| usage());
            if REPEATED.contains(&a.as_str()) {
                repeated.push((a, v));
                continue;
            }
            if values.insert(a, v).is_some() {
                usage();
            }
        }
        Args {
            values,
            flags,
            repeated,
        }
    }

    /// 何度でも渡せる引数の値を、渡した順に取り出す。
    fn take_all(&mut self, name: &str) -> Vec<String> {
        let (got, rest) = std::mem::take(&mut self.repeated)
            .into_iter()
            .partition(|(k, _)| k == name);
        self.repeated = rest;
        got.into_iter().map(|(_, v)| v).collect()
    }

    fn take(&mut self, name: &str) -> Option<String> {
        self.values.remove(name)
    }

    fn need(&mut self, name: &str) -> String {
        self.take(name).unwrap_or_else(|| {
            eprintln!("{name} が要る");
            usage()
        })
    }

    fn number<T: std::str::FromStr>(&mut self, name: &str) -> Option<T> {
        self.take(name).map(|v| {
            v.parse().unwrap_or_else(|_| {
                eprintln!("{name} は数で渡す：{v}");
                usage()
            })
        })
    }

    fn flag(&mut self, name: &str) -> bool {
        let had = self.flags.iter().any(|f| f == name);
        self.flags.retain(|f| f != name);
        had
    }

    /// 読まなかった引数が残っていたら、使い方の誤りにする（綴りの誤りを黙って無視しない）。
    fn done(self) {
        if let Some(k) = self
            .values
            .keys()
            .chain(self.flags.iter())
            .chain(self.repeated.iter().map(|(k, _)| k))
            .next()
        {
            eprintln!("知らない引数：{k}");
            usage();
        }
    }
}

fn line(m: &Message, extra: Value) -> String {
    let mut v = json!({"name": m.name, "state": m.state()});
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        for (k, x) in e {
            o.insert(k.clone(), x.clone());
        }
    }
    v.to_string()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut argv = std::env::args().skip(1);
    let op = argv.next().unwrap_or_else(|| usage());
    let mut a = Args::parse(argv);
    let namespace = a.need("--namespace");
    let client = match kube::Client::try_default().await {
        Ok(c) => c,
        Err(e) => fail(format!("クラスタにつなげない：{e}")),
    };
    match op.as_str() {
        "send-message" => {
            let name = a.need("--name");
            let holder: Value = serde_json::from_str(&a.need("--holder"))
                .unwrap_or_else(|e| fail(format!("--holder は JSON で渡す：{e}")));
            let batch = match (a.take("--batch-id"), a.take("--batch-groups")) {
                (Some(id), Some(groups)) => Some(BatchSpec {
                    id,
                    groups: groups.split(',').map(str::to_string).collect(),
                }),
                (None, None) => None,
                _ => {
                    eprintln!("--batch-id と --batch-groups は一緒に渡す");
                    usage()
                }
            };
            let mut annotations = BTreeMap::new();
            for kv in a.take_all("--annotation") {
                let Some((k, v)) = kv.split_once('=') else {
                    eprintln!("--annotation は 名前=値 で渡す：{kv}");
                    usage()
                };
                annotations.insert(k.to_string(), v.to_string());
            }
            let spec = OccupancySpec {
                queue: a.take("--queue").unwrap_or_else(|| "default".to_string()),
                message_group_id: a.need("--message-group-id"),
                priority: a.number("--priority").unwrap_or_else(|| usage()),
                holder,
                purpose: Purpose {
                    kind: a.need("--purpose-kind"),
                    note: a.take("--purpose-note"),
                },
                visibility_timeout_seconds: a.number("--visibility-timeout-seconds"),
                max_hold_seconds: a.number("--max-hold-seconds"),
                change_visibility: None,
                deleted: false,
                batch,
            };
            a.done();
            match client::send_message(&client, &namespace, &name, &spec, &annotations).await {
                Ok(s) => {
                    if s.differs {
                        eprintln!(
                            "同じ名前の要求 {name} が既にあり、中身が違う。新しくは作らず、既にある要求を返す"
                        );
                    }
                    println!("{}", line(&s.message, json!({"created": s.created})));
                }
                Err(e) => fail(e),
            }
        }
        "wait" => {
            let name = a.need("--name");
            let timeout = a.number("--timeout").unwrap_or_else(|| usage());
            let cancel = a.flag("--cancel-on-timeout");
            a.done();
            match client::wait(&client, &namespace, &name, timeout, cancel).await {
                Ok(Waited::Received(m)) => println!("{}", line(&m, json!({}))),
                Ok(Waited::Ended(m)) => {
                    println!("{}", line(&m, json!({"reason": m.status.reason})));
                    std::process::exit(3);
                }
                Ok(Waited::TimedOut { cancelled, limit }) => {
                    println!(
                        "{}",
                        json!({"name": name, "timedOut": true, "limitSeconds": limit, "cancelled": cancelled})
                    );
                    std::process::exit(4);
                }
                Ok(Waited::Gone) => {
                    println!("{}", json!({"name": name, "gone": true}));
                    std::process::exit(5);
                }
                Err(e) => fail(e),
            }
        }
        "change-message-visibility" => {
            let name = a.need("--name");
            let seconds = a.number("--seconds").unwrap_or_else(|| usage());
            let every: Option<u64> = a.number("--repeat-every");
            a.done();
            let Some(every) = every else {
                match client::change_message_visibility(&client, &namespace, &name, seconds, now())
                    .await
                {
                    Ok(m) => println!("{}", line(&m, json!({"requestedSeconds": seconds}))),
                    Err(e) => fail(e),
                }
                return;
            };
            // 受け取り中の間、every 秒おきに延ばし続ける（使う側の生存の印。止まると、可視性の期限で要求が切れる）。
            // 受け取り中でなくなったか要求が無くなったら、0 で終わる。それ以外の失敗は知らせて次の回にやり直す
            if every == 0 {
                eprintln!("--repeat-every は 1 以上");
                usage()
            }
            loop {
                match client::change_message_visibility(&client, &namespace, &name, seconds, now())
                    .await
                {
                    Ok(m) => println!("{}", line(&m, json!({"requestedSeconds": seconds}))),
                    Err(client::Error::State { state, .. }) => {
                        println!("{}", json!({"name": name, "state": state, "stopped": true}));
                        return;
                    }
                    Err(client::Error::NotFound(_)) => {
                        println!("{}", json!({"name": name, "gone": true, "stopped": true}));
                        return;
                    }
                    Err(e) => eprintln!("延ばせなかった（次の回にやり直す）：{e}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(every)).await;
            }
        }
        "delete-message" | "cancel-message" => {
            let name = a.need("--name");
            a.done();
            let r = if op == "delete-message" {
                client::delete_message(&client, &namespace, &name).await
            } else {
                client::cancel_message(&client, &namespace, &name).await
            };
            match r {
                Ok(m) => println!("{}", line(&m, json!({"deleted": true}))),
                Err(e) => fail(e),
            }
        }
        "list-messages" => {
            let group = a.take("--message-group-id");
            let state = a.take("--state");
            let output = a.take("--output").unwrap_or_else(|| "table".to_string());
            a.done();
            let ms = client::list_messages(&client, &namespace, group.as_deref(), state.as_deref())
                .await
                .unwrap_or_else(|e| fail(e));
            match output.as_str() {
                "json" => {
                    let v: Vec<Value> = ms
                        .iter()
                        .map(|m| json!({"name": m.name, "spec": m.spec, "status": m.status}))
                        .collect();
                    println!("{}", Value::Array(v));
                }
                "table" => print_table(&ms),
                _ => usage(),
            }
        }
        "pause-group" => {
            let group = a.need("--message-group-id");
            let reason = a.need("--reason");
            let interrupt = a.flag("--interrupt-in-flight");
            a.done();
            match client::pause_group(&client, &namespace, &group, &reason, interrupt).await {
                Ok(created) => println!(
                    "{}",
                    json!({"messageGroupId": group, "paused": true, "created": created})
                ),
                Err(e) => fail(e),
            }
        }
        "resume-group" => {
            let group = a.need("--message-group-id");
            a.done();
            match client::resume_group(&client, &namespace, &group).await {
                Ok(removed) => println!(
                    "{}",
                    json!({"messageGroupId": group, "paused": false, "removed": removed})
                ),
                Err(e) => fail(e),
            }
        }
        _ => usage(),
    }
}

/// 一覧を、CRD の表示列と同じ列名で並べる。最後にグループごとの長さ（待ち・受け取り中）を書く。
fn print_table(ms: &[Message]) {
    let head = [
        "NAME",
        "OCCUPANCY.STATE",
        "OCCUPANCY.PURPOSE",
        "MESSAGE.GROUP_ID",
        "MESSAGE.PRIORITY",
        "MESSAGE.ORDER_AT",
        "HOLDER.CLASS",
        "HOLDER.INSTANCE",
        "OCCUPANCY.STARTED_AT",
        "OCCUPANCY.EXPIRES_AT",
    ];
    let dash = || "-".to_string();
    let rows: Vec<Vec<String>> = ms
        .iter()
        .map(|m| {
            vec![
                m.name.clone(),
                m.state().to_string(),
                m.spec.purpose.kind.clone(),
                m.spec.message_group_id.clone(),
                m.spec.priority.to_string(),
                m.status.order_at.clone().unwrap_or_else(dash),
                m.spec.holder["class"]["name"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(dash),
                m.spec.holder["instance"]["name"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(dash),
                m.status.first_received_at.clone().unwrap_or_else(dash),
                m.status.visible_at.clone().unwrap_or_else(dash),
            ]
        })
        .collect();
    let mut width: Vec<usize> = head.iter().map(|h| h.chars().count()).collect();
    for r in &rows {
        for (i, c) in r.iter().enumerate() {
            width[i] = width[i].max(c.chars().count());
        }
    }
    let print = |cells: Vec<&str>| {
        let s: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c}{}", " ".repeat(width[i] - c.chars().count())))
            .collect();
        println!("{}", s.join("   ").trim_end());
    };
    print(head.to_vec());
    for r in &rows {
        print(r.iter().map(String::as_str).collect());
    }
    let mut lengths: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for m in ms {
        let e = lengths.entry(m.spec.message_group_id.as_str()).or_default();
        match m.state() {
            "Queued" => e.0 += 1,
            "InFlight" => e.1 += 1,
            _ => {}
        }
    }
    println!();
    println!("MESSAGE.GROUP_ID   QUEUED   IN_FLIGHT");
    for (g, (q, f)) in lengths {
        println!("{g}   {q}   {f}");
    }
}
