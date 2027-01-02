# occupancy-queue（仮の名前）

Kubernetes の CRD で作る占有のキューの、順番係（`occupancy-queue`）と入口の道具（`occupancy`）のイメージ。Rust と kube-rs で書いている。資源（機械・ノード・開発環境など）ごとの占有の申し込みを 1 本のキューに並べ、1 つの資源を持てるのは 1 人だけにする。概念・操作の名前・期限切れの動きは Amazon SQS の FIFO キュー（メッセージグループ ID、可視性の期限、デッドレター）に合わせている。使う側の機械の名前は知らない。

名前は仮の値で、独立したリポジトリができたら、このディレクトリごと移す。

| 入っているもの | 版 | 固定のしかた |
| --- | --- | --- |
| `occupancy-queue`・`occupancy`（Rust の実行ファイル、musl で静的にリンク） | このリポジトリのコミット | Cargo.lock（kube 5.3.0） |
| 作る段の Rust | 公式の `rust:1.100.1-trixie` | Dockerfile の digest（amd64 と arm64 を含む索引） |
| 動かす段 | `scratch`（何も入っていない。シェルも無い） | なし |

ユーザーは 65532（root ではない）。実行ファイルは `/usr/local/bin/occupancy-queue` と `/usr/local/bin/occupancy`。ENTRYPOINT は無いので、使う側が `command` で指定する。CRD と名乗りの縛りの雛形は `config/` にある（kustomize で取り込める）。

中身：

- `src/decide.rs`：順番係が 1 回に何をするか（受け取る・期限を延ばす・終える）を、時刻と止めたグループ（`GroupPause`）を引数に取って決める。k8s の API には触らない。
- `src/crd.rs`：CRD（`OccupancyQueue`・`Occupancy`）の spec・status の値の形と、API から読んだ要求を `decide` の引数へ写すこと。占有者（`spec.holder`）は家ごとの言葉なので読まずに JSON のまま持つ。依存は serde・serde_json と、時刻の jiff（k8s-openapi 0.29 の metav1.Time の中身と同じ型）。
- `src/status.rs`：決めた手を、要求の status（状態・時刻・k8s の標準の conditions `Received`・`Ended`）へ変える。受け付け（待ちにする）と断りも作る。
- `src/reconcile.rs`：1 回の周回で、どの要求の status を何に書き換えるかを決める（読む→写す→決める→status にする）。変わらない要求は返さないので、同じ状態から二度流しても二度目は書かない。
- `src/cluster.rs`・`src/main.rs`：順番係が k8s の API を読み書きする部分と、実行ファイル（`occupancy-queue --namespace <名前空間> [--queue <キュー>] [--interval <秒>] [--once] [--leader-lease <名前>] [--holder <名前>]`）。要求と止める印の知らせ（kube-runtime の watcher）で周回し、周回するのはリーダーの Lease（kube-leader-election）を持つ 1 つだけ。
- `config/crd/`：CRD 3 つ（`OccupancyQueue`・`Occupancy`・`OccupancyGroupPause`）。
- `src/client.rs`・`src/bin/occupancy.rs`：入口の道具。プログラムから呼ぶ部品と、それを呼ぶだけのコマンド `occupancy`。AWS CLI の `aws sqs` と同じ形で、操作の名前を最初に書く（下の表）。事前条件は読んだ状態で確かめ、読んだときの resourceVersion をつけて spec に書く（間で順番係が状態を変えたら、読み直して確かめ直す）。
- `config/policy/name-binding.yaml`：名乗りの縛りの雛形（ValidatingAdmissionPolicy）。Pod に結びついた鍵で spec を書く者は、占有者に自分の Pod（名前と uid）しか書けない。ほかの者の名前で送ることを家が許す ServiceAccount は、要求と同じ名前空間の ConfigMap `occupancy-name-binding` の `exemptServiceAccounts` に「名前空間/名前」をカンマで並べる（ConfigMap が無ければ拒む）。
- `tests/api.sh`：本物の etcd と kube-apiserver を立て、CRD と順番係と入口の道具と名乗りの縛りを確かめる（setup-envtest の道具のディレクトリを渡す。Pod はノードが無いので Pending のまま、鍵は `kubectl create token --bound-object-kind Pod` で結びつける）。
- `src/names.rs`：名前の仮の値（CRD の API グループなど）。リポジトリと API グループの名前が決まったら、ここと `Cargo.toml` の `package.name` だけを変える。

入口の道具 `occupancy <操作> --namespace <名前空間> [引数...]`：

| 操作 | 引数 | 結果（標準出力は JSON の 1 行。終了コード） |
| --- | --- | --- |
| `send-message` | `--name`・`--message-group-id`・`--priority`（100 か 50）・`--holder`（JSON）・`--purpose-kind`、任意で `--purpose-note`・`--queue`（既定 `default`）・`--visibility-timeout-seconds`・`--max-hold-seconds`・`--batch-id` と `--batch-groups`、何度でも `--annotation 名前=値`（要求の注記。使う側の言葉で、順番係は読まない。SQS の MessageAttributes にあたる） | 作った要求。同じ名前の要求があれば作らずにそれを返す（`created: false`、0） |
| `wait` | `--name`・`--timeout`、任意で `--cancel-on-timeout` | 受け取られたら 0。受け取られずに終わったら 3、上限を過ぎたら 4（頼めば取り下げてから）、消えたら 5。同じ占有者が後ろの ID の資源を持ったままの待ちは、上限を 300 秒までにし、必ず取り下げる |
| `change-message-visibility` | `--name`・`--seconds`、任意で `--repeat-every <秒>` | 受け取り中の要求に延長の頼みを書く（0。受け取り中でなければ 1）。`--repeat-every` を付けると、受け取り中の間その間隔で書き続け、受け取り中でなくなったか要求が無くなったら 0 で終わる（使う側の生存の印。使う側が止まれば、可視性の期限で要求が切れる） |
| `delete-message` | `--name` | 受け取り中の要求を使い終わる（0。受け取り中でなければ 1） |
| `cancel-message` | `--name` | 待ちの要求を取り下げる（0。待ちでなければ 1） |
| `list-messages` | 任意で `--message-group-id`・`--state`・`--output`（`table` か `json`） | 並べる時刻の順の一覧と、グループごとの待ち・受け取り中の数 |
| `pause-group` | `--message-group-id`・`--reason`、任意で `--interrupt-in-flight` | 止める印を作る |
| `resume-group` | `--message-group-id` | 止める印を消す |

知らない引数は使い方の誤り（2）にする（綴りの誤りを黙って無視しない）。

確かめ方（tests/static.sh も同じものを流す）：

```bash
cd tools/occupancy && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```
