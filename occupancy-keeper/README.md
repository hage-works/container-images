# occupancy-keeper

占有のキュー（Kubernetes の CRD `Occupancy`・`OccupancyGroupPause`）の 1 つのグループ（1 つの機械）の資源の係のイメージ。Go と client-go で書いている。係は、機械の常駐が読む Lease 1 つを通して、占有が始まった・終わったに合わせて機械を起こし、眠らせる。

| 入っているもの | 版 | 固定のしかた |
| --- | --- | --- |
| `occupancy-keeper`（Go の実行ファイル、cgo なし） | このリポジトリのコミット | go.mod・go.sum（client-go v0.38.0） |
| 作る段の Go | 公式の `golang:1.27.5-trixie` | Dockerfile の digest（amd64 と arm64 を含む索引） |
| 動かす段 | `scratch`（何も入っていない。シェルも無い） | なし |

ユーザーは 65532（root ではない）。実行ファイルは `/usr/local/bin/occupancy-keeper`。ENTRYPOINT は無いので、使う側が `command` で指定する。

## 係がすること

周回ごとに今の状態を読み、変わった瞬間の知らせではなく今の状態から決める（level-based）。知らせを取りこぼしても、次の周回で正しいところへ寄る。

| 今の状態 | 係がすること |
| --- | --- |
| グループに受け取り中（`status.state` が `InFlight`）の要求が 1 件 | Lease の注記 `<接頭辞>occupancy` に、その占有者を ASCII の JSON `{"uid","kind","class","purpose","visibleAt"}`（256 文字まで）で写す。クラスは、占有者の種類（`spec.holder.kind`）ごとに `--class-field` の JSON Pointer で読む 1 つの語（無ければ `/class/name`）。ASCII でない文字は `\uXXXX` で書く |
| 受け取り中が無い、または 2 件以上（順番係の決まりが破れている）、または写しが 256 文字を超える | 写しの注記を消す（2 件以上と長すぎは知らせる） |
| 受け取り中があり、機械が起きていない（常駐の生存の印 `<接頭辞>agent-seen` が 90 秒のうちに書かれていない） | `--wake-workflow-template` を名指しした Argo Workflows の Workflow を作って起こす。届いたかが分からないので、起きるまで 60 秒おきに作り直す。最後に起こした時刻は、作った Workflow のラベル `<接頭辞>wake-group` から読む（係が立ち上がり直しても間隔が保たれる） |
| 受け取り中も待ち（`Queued`）も無く、機械が起きていて、復旧中でない | 最後に使い終わった要求（`Deleted`・`DeadLetter`）の uid で、眠らせる頼み `<接頭辞>sleep-request` に「<uid> normal」を書く。同じ uid の頼みか答え（`<接頭辞>sleep-answer`）が Lease にあれば出し直さない。最後の要求の注記 `--stay-annotation` が `stay` なら出さず、`linger` なら終わってから `--linger`（初期値 10 分）たつまで出さない（続けて使う見込みの使い手が、使うたびに機械を起こし直さないため。待っている次の要求は、その間も受け取られる） |
| 受け取り中か待ちがあり、Lease の眠らせる頼みの ID がグループの要求の uid（この係が出した頼み）で、常駐がまだ答えていない | 頼みを消す（前の占有が終わった後に次の占有が来たとき、常駐が次の占有の前で眠らないように）。ID が要求の uid でない頼み（ほかの者が出したもの）は消さない |
| 常駐が復旧中の記録 `<接頭辞>recovery` を書いている | グループを止める印（`OccupancyGroupPause`、受け取り中を中断する）を作る。記録が消えたら印を消す |

- Lease の注記は、読んだときの `resourceVersion` を付けて書く。常駐が間で書いたら 409 で断られ、次の周回で読み直す。
- 時刻は、Lease を読んだ応答の `Date` ヘッダー（API サーバーの時計）で比べる。常駐の生存の印と同じ時計で比べるため。

## 使い方

```bash
occupancy-keeper --namespace QUEUE_NS --group machine-a --lease POWER_NS/machine-a --annotation-prefix example.com/ \
  --stay-annotation example.com/on-end --wake-workflow-template RUNS_NS/wake-machine-a \
  --class-field person=/class/userId [--queue default] [--api-group occupancy.example.invalid] [--interval 10s] [--once]
```

kube-apiserver には、`KUBECONFIG` があればそれで、無ければ Pod の ServiceAccount で接続する。係の鍵に要る権限：要求の get・list（キューの名前空間）、止める印の get・create・delete（そのグループの名前だけ）、Lease の get・patch（その名前だけ）、Workflow の list・create（起こす名前空間）。

## 確かめ方

```bash
cd occupancy-keeper && go vet ./... && go test ./... && go build -o /tmp/occupancy-keeper ./cmd/occupancy-keeper
# 本物の API サーバー（setup-envtest の etcd と kube-apiserver）で、読み書きを確かめる（jq が要る）
occupancy-keeper/tests/api.sh "$(setup-envtest use 1.38.0 -p path)" /tmp/occupancy-keeper
```
