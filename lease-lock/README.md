# lease-lock

Kubernetes の Lease 1 つを「持ち主が 1 人だけの排他の権利」として、クラスタの Pod から取る・手放す・見張る道具（`lease-lock`）と、Wake on LAN のマジックパケットを送る道具（`wol`）のイメージ。Go と client-go で書いている。

| 入っているもの | 版 | 固定のしかた |
| --- | --- | --- |
| `lease-lock`・`wol`（Go の実行ファイル、cgo なし） | このリポジトリのコミット | go.mod・go.sum（client-go v0.38.0） |
| 作る段の Go | 公式の `golang:1.27.5-trixie` | Dockerfile の digest（amd64 と arm64 を含む索引） |
| 動かす段 | `scratch`（何も入っていない。シェルも無い） | なし |

ユーザーは 65532（root ではない）。実行ファイルは `/usr/local/bin/lease-lock` と `/usr/local/bin/wol`。ENTRYPOINT は無いので、使う側が `command` で指定する。

## 権利の決まり

- 持ち主は `spec.holderIdentity`、期限は `renewTime`（無ければ `acquireTime`）＋ `leaseDurationSeconds`。期限を過ぎたら持ち主はいないものとして扱う。
- 持ち主は注記 `<接頭辞>holder-seen` に「<持ち主> <時刻>」を書き続ける（持ち主の生存の印）。ほかの人は、印の値が自分の時計で `--holder-stale-seconds` 変わらなければ、その持ち主は止まったものとして取る。値は比べず変わったかだけを見るので、時計の差に頼らない。印の無い持ち主は期限だけで決まる。
- 注記 `<接頭辞>stop-requested` が書かれたら、見張り（`watch`）は Workflow を止める。
- 見張られる側（例：起こした機械の常駐）は注記 `<接頭辞>agent-seen` を書き続ける。見張りは、一度変わったのを見た後に `--agent-stale-seconds` 変わらなければ、権利を手放してから Workflow を止める。`--agent-first-seconds` を 0 より大きくすると、見張りを始めてからその秒数のあいだ一度も変わらないとき（見張られる側が動いていない）も、同じく手放して止める（既定 0 は見ない）。
- 頼みごと（`request`）は、注記 `<接頭辞><名前>-request` に「<ID> <やり方>」を書く。エージェントは読みに行き、消してから `<接頭辞><名前>-answer` に「<ID> <答え> <補足>」を書く。エージェントに受け口は要らない。答えが無ければ、頼んだ側が頼みごとを消す。`--agent-silent-seconds` を付けると、待つ間にエージェントの生存の印がその秒数変わらないとき、止まっているとみなして早く終わる（`agent-silent`）。後から来た頼みごとに置き換わったときと、`acquire --cancel-request <名前>` で取り消されたときは、すぐ `superseded` で終わる。
- エージェントが動いている間だけ意味のある持ち主（その機械を使っている人など）は、`--agent-holders` に並べる。`--agent-silent-seconds` の間エージェントの生存の印が変わらなければ、`acquire` は期限の前でも取り、`request` は手放す。
- 書くときは読んだときの `resourceVersion` を付けるので、同時に書いたら片方が 409 で失敗し、読み直す。

## 使い方

```bash
# 権利を取る（ほかの持ち主がいれば 15 秒おきに読み直し、待つ上限を過ぎたら終了コード 3）
lease-lock acquire --namespace NS --lease NAME --annotation-prefix example.com/ --holder H --hold-seconds 9000 --wait-seconds 3600
# 手放す（ほかの人が持っていれば何もしない）
lease-lock release --namespace NS --lease NAME --annotation-prefix example.com/ --holder H
# 持ち主の間、30 秒おきに生存の印を書き、止めてほしい・見張られる側が止まったを見たら Argo Workflows の Workflow を止める
lease-lock watch --namespace NS --lease NAME --annotation-prefix example.com/ --holder H --workflow-namespace WNS --workflow W
# 生存の印を消す（権利は期限まで持ったまま、期限だけで切れる）
lease-lock stay --namespace NS --lease NAME --annotation-prefix example.com/ --holder H
# Lease が無ければ持ち主なしで作る（あれば何もしない）
lease-lock ensure --namespace NS --lease NAME
# 期限だけで切れる持ち方で取る（見張りを動かさない）。持ち主が A なら待たずに引き継ぐ
lease-lock acquire --namespace NS --lease NAME --annotation-prefix example.com/ --holder H --hold-seconds 3600 --wait-seconds 60 --until-expiry --take-over A
# 見張られる側（エージェント）に頼みごとを書き、答えを待つ。答えが stopping なら、生存の印が 75 秒止まったことも確かめる
lease-lock request --namespace NS --lease NAME --annotation-prefix example.com/ --name stop --id ID --mode normal --wait-seconds 300 --confirm stopping
# エージェントの生存の印が変わる（動き出す）まで待つ
lease-lock await --namespace NS --lease NAME --annotation-prefix example.com/ --wait-seconds 300
# マジックパケットを送る（--broadcast と 255.255.255.255 の UDP 9 番へ、1 秒おきに 3 回。--interval-seconds で間隔を変えられる）
wol --mac AA:BB:CC:DD:EE:FF --broadcast 192.168.0.255
```

- 終了コード：0 成功、1 失敗、2 引数の誤り、3 待つ上限を過ぎた（`acquire`・`request`・`await`）。
- `acquire`・`request`・`await` に `--out <ファイル> --say <言葉>=<文>` を付けると、結果を文にしてファイルに書き、待つ上限を過ぎたときも 0 で終わる。言葉は `acquired`・`held`（補足は持ち主）・`alive`・`no-answer`・`agent-silent`（補足は最後の生存の印）・`superseded`・`still-running` と、エージェントの答え。文の `{detail}` は補足に置き換わる。
- kube-apiserver には Pod の ServiceAccount で接続する。要る権限：Lease の `get`・`update`（`ensure` は `get`・`create`）、`watch` は Workflow（`argoproj.io`）の `patch`。
- `wol` で LAN のブロードキャストに届けるには、ホストのネットワークで動かす（Kubernetes なら `hostNetwork: true` の Pod）。

## 確かめ

```bash
cd lease-lock && go vet ./... && go test ./...
```

単体テストは client-go の偽のクライアント（`kubernetes/fake`・`dynamic/fake`）と偽の時計で、取る・待つ・止まった持ち主から取る・同時に書いたら読み直す・手放す・見張りが止める・作るを確かめる。イメージを作るときにも `go test` を流す。
