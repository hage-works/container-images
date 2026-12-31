# cluster-show

Kubernetes のクラスタの今の様子を、人が読む日本語の短い文にする道具。読むだけで、何も変えない。`--out` のファイルにも書くので、Argo Workflows の出力にして slack-workflow-bot から返せる。

| 使い方 | 見るもの | 要る権限（読むだけ） |
| --- | --- | --- |
| `cluster-show cluster` | ノード、調子の悪い Pod、Argo CD の Application（`--argocd`）、空きの少ないストレージ（`--metrics-port`） | nodes・pods・applications の `list` |
| `cluster-show node --name=<ノード>` | Ready か、CPU・メモリ・ストレージ・MAC アドレス（`--metrics-port`）、Pod の数、IP | nodes の `get`、pods の `list` |
| `cluster-show lease --namespace=… --lease=…` | Lease を使う権利にしている機械（lease-lock）が起きているか、だれが使っているか | その Lease の `get` |
| `cluster-show workflows --namespace=… --selector=…` | Workflow の最近の結果 | workflows の `list` |

- Secret は読まない。権限が足りないなど、一部が読めないときは、そこだけ「読めませんでした」と書いて続ける。
- CPU・メモリ・ストレージ・MAC は、各ノードの node_exporter（`http://<ノードの IP>:<--metrics-port>/metrics`）から読む。kubelet の API（`nodes/proxy`）は、コンテナの中でコマンドを動かす権限にもなるので使わない。
- 起きてから 5 分たっていない Pod の不調と、Workflow の Pod は、`cluster` に出さない。`--optional-node=<ノード>=<言葉>` のノードは、止まっていても問題に数えない。

```bash
go vet ./... && go test ./...
```
