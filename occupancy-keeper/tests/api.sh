#!/usr/bin/env bash
# 本物の API サーバー（etcd と kube-apiserver。ノードも Pod も無い）で、係が読み書きする部分を確かめる。
#
# 使い方：occupancy-keeper/tests/api.sh <etcd と kube-apiserver と kubectl のあるディレクトリ> <係の実行ファイル>
#   ディレクトリは setup-envtest（controller-runtime の道具）で取れる：setup-envtest use -p path
# jq が要る。
set -u

bin="${1:?etcd・kube-apiserver・kubectl のあるディレクトリを渡す}"
keeper="${2:?係の実行ファイルを渡す}"
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
port=$((20000 + RANDOM % 20000))
fails=0

cleanup() {
  [ -n "${api_pid:-}" ] && kill -9 "${api_pid}" 2>/dev/null
  [ -n "${etcd_pid:-}" ] && kill -9 "${etcd_pid}" 2>/dev/null
  sleep 1
  rm -rf "${work}"
}
trap cleanup EXIT

ok() { echo "合格: $1"; }
ng() { echo "不合格: $1"; fails=$((fails + 1)); }

token="$(openssl rand -hex 16)"
printf '%s,admin,admin-uid,system:masters\n' "${token}" >"${work}/tokens.csv"
openssl genrsa -out "${work}/sa.key" 2048 2>/dev/null
openssl rsa -in "${work}/sa.key" -pubout -out "${work}/sa.pub" 2>/dev/null
"${bin}/etcd" --data-dir "${work}/etcd" --listen-client-urls "http://127.0.0.1:$((port + 1))" \
  --advertise-client-urls "http://127.0.0.1:$((port + 1))" --listen-peer-urls "http://127.0.0.1:$((port + 2))" \
  >"${work}/etcd.log" 2>&1 &
etcd_pid=$!
disown "${etcd_pid}"
"${bin}/kube-apiserver" --etcd-servers="http://127.0.0.1:$((port + 1))" --cert-dir="${work}/certs" \
  --secure-port="${port}" --bind-address=127.0.0.1 --token-auth-file="${work}/tokens.csv" --authorization-mode=RBAC \
  --service-account-issuer=https://kubernetes.default.svc --service-account-key-file="${work}/sa.pub" \
  --service-account-signing-key-file="${work}/sa.key" --service-cluster-ip-range=10.0.0.0/24 \
  >"${work}/apiserver.log" 2>&1 &
api_pid=$!
disown "${api_pid}"
cat >"${work}/kubeconfig" <<EOF2
apiVersion: v1
kind: Config
clusters: [{name: t, cluster: {server: "https://127.0.0.1:${port}", insecure-skip-tls-verify: true}}]
users: [{name: admin, user: {token: ${token}}}]
contexts: [{name: t, context: {cluster: t, user: admin}}]
current-context: t
EOF2
export KUBECONFIG="${work}/kubeconfig"
export NO_PROXY="127.0.0.1,localhost${NO_PROXY:+,${NO_PROXY}}"
k() { "${bin}/kubectl" "$@"; }
for _ in $(seq 60); do k get --raw /readyz >/dev/null 2>&1 && break; sleep 1; done
k get --raw /readyz >/dev/null 2>&1 || { echo "API サーバーが立たない"; tail -20 "${work}/apiserver.log"; exit 1; }

k apply -f "${here}/crd.yaml" >/dev/null
k wait --for=condition=Established crd --all --timeout=60s >/dev/null
k create namespace queue >/dev/null
k create namespace power >/dev/null
k create namespace runs >/dev/null
k -n power apply -f - >/dev/null <<'EOF2'
apiVersion: coordination.k8s.io/v1
kind: Lease
metadata: {name: machine-a}
spec: {}
EOF2

P=example.invalid/
run() { "${keeper}" --namespace queue --group machine-a --lease power/machine-a --annotation-prefix "${P}" \
  --stay-annotation "${P}on-end" --wake-workflow-template runs/wake-machine-a \
  --class-field person=/class/userId --once 2>>"${work}/keeper.log"; }
ann() { k -n power get lease machine-a -o json | jq -r --arg k "${P}$1" '.metadata.annotations[$k] // ""'; }
wakes() { k -n runs get workflows -l "${P}wake-group=machine-a" -o name | wc -l | tr -d ' '; }
# 要求を 1 件置く：put <名前> <グループ> <状態> [<status の追加の JSON>] [<注記の JSON>]
put() {
  k -n queue apply -f - >/dev/null <<EOF2
apiVersion: occupancy.example.invalid/v1alpha1
kind: Occupancy
metadata: {name: $1, annotations: ${5:-{\}}}
spec:
  queue: default
  messageGroupId: $2
  priority: 100
  holder: {kind: person, class: {name: 表示名, userId: U0001}, instance: {name: m-$1}}
  purpose: {kind: use}
EOF2
  k -n queue patch occupancy "$1" --subresource=status --type=merge -p "{\"status\":{\"state\":\"$3\"${4:+,$4}}}" >/dev/null
}
uid() { k -n queue get occupancy "$1" -o jsonpath='{.metadata.uid}'; }
iso() { date -u -d "$1" +%Y-%m-%dT%H:%M:%SZ; }

# 受け取り中が 1 件：写し、眠っているので起こす
put a machine-a InFlight "\"visibleAt\":\"2030-01-01T00:10:00Z\""
put other machine-b InFlight "\"visibleAt\":\"2030-01-01T00:10:00Z\""
run
want="{\"uid\":\"$(uid a)\",\"kind\":\"person\",\"class\":\"U0001\",\"purpose\":\"use\",\"visibleAt\":\"2030-01-01T00:10:00Z\"}"
if [ "$(ann occupancy)" = "${want}" ]; then ok "受け取り中の占有者を、種類ごとのクラスの語で Lease の注記に写す（ほかのグループは見ない）"; else ng "写し：$(ann occupancy)"; fi
ref="$(k -n runs get workflows -l "${P}wake-group=machine-a" -o jsonpath='{.items[0].spec.workflowTemplateRef.name}')"
if [ "$(wakes)" = 1 ] && [ "${ref}" = wake-machine-a ]; then ok "眠っていれば、WorkflowTemplate を名指しした Workflow を作って起こす"; else ng "起こした数 $(wakes)（${ref}）"; fi
run
if [ "$(wakes)" = 1 ]; then ok "起こし直しは 60 秒あけ、立ち上がり直しても起こした時刻を API から読む"; else ng "続けて起こした：$(wakes)"; fi

# 起きている（生存の印が新しい）：起こさない。使い終わったら、写しを消して眠らせる頼みを 1 回だけ出す
k -n power annotate lease machine-a --overwrite "${P}agent-seen=$(iso now)" >/dev/null
put a machine-a Deleted "\"visibleAt\":\"2030-01-01T00:10:00Z\",\"endedAt\":\"$(iso now)\""
run
if [ -z "$(ann occupancy)" ] && [ "$(ann sleep-request)" = "$(uid a) normal" ]; then ok "受け取り中が無くなったら写しを消し、最後に使い終わった要求の uid で眠らせる頼みを出す"; else ng "頼み：$(ann sleep-request) 写し：$(ann occupancy)"; fi
k -n power annotate lease machine-a --overwrite "${P}sleep-answer=$(uid a) sleeping" "${P}sleep-request-" >/dev/null
k -n power annotate lease machine-a --overwrite "${P}agent-seen=$(iso now)" >/dev/null
run
if [ -z "$(ann sleep-request)" ]; then ok "常駐が答えた頼みは出し直さない（人が起こし直しても眠らせ直さない）"; else ng "出し直した：$(ann sleep-request)"; fi

# 終わっても眠らせない印のある要求が最後なら、頼みを出さない
put b machine-a Deleted "\"visibleAt\":\"2030-01-01T00:10:00Z\",\"endedAt\":\"$(iso '+1 second')\"" "{\"${P}on-end\": stay}"
run
if [ -z "$(ann sleep-request)" ]; then ok "終わっても眠らせない印の要求が最後なら、眠らせる頼みを出さない"; else ng "出した：$(ann sleep-request)"; fi

# 前の占有が終わって頼みを出した後に次の占有が待ちに来たら、頼みを取り下げ、次の占有が終わってから頼み直す
put e machine-a Deleted "\"visibleAt\":\"2030-01-01T00:10:00Z\",\"endedAt\":\"$(iso '+2 second')\""
run
asked="$(ann sleep-request)"
put f machine-a Queued
run
withdrawn="$(ann sleep-request)"
put f machine-a Deleted "\"visibleAt\":\"2030-01-01T00:10:00Z\",\"endedAt\":\"$(iso '+3 second')\""
run
if [ "${asked}" = "$(uid e) normal" ] && [ -z "${withdrawn}" ] && [ "$(ann sleep-request)" = "$(uid f) normal" ]; then ok "次の占有が待っている間は眠らせる頼みを取り下げ、次が終わってから頼み直す"; else ng "頼み：${asked} → ${withdrawn} → $(ann sleep-request)"; fi
k -n power annotate lease machine-a "${P}sleep-request-" >/dev/null

# 常駐が復旧中の記録を書いたらグループを止め（受け取り中を中断）、消えたら止めを外す
k -n power annotate lease machine-a --overwrite "${P}recovery=manual" >/dev/null
run
got="$(k -n queue get occupancygrouppause machine-a -o jsonpath='{.spec.interruptInFlight}' 2>/dev/null)"
k -n power annotate lease machine-a "${P}recovery-" >/dev/null
run
if [ "${got}" = true ] && ! k -n queue get occupancygrouppause machine-a >/dev/null 2>&1; then ok "復旧中の記録でグループを止め、消えたら止めを外す"; else ng "止める：${got}"; fi

# 受け取り中が 2 件（順番係の決まりが破れた）なら、写さずに消して知らせる
put c machine-a InFlight "\"visibleAt\":\"2030-01-01T00:10:00Z\""
put d machine-a InFlight "\"visibleAt\":\"2030-01-01T00:10:00Z\""
run
if [ -z "$(ann occupancy)" ] && grep -q '受け取り中が 2 件' "${work}/keeper.log"; then ok "受け取り中が 2 件なら写さずに知らせる"; else ng "2 件：$(ann occupancy)"; fi

if [ "${fails}" -eq 0 ]; then
  echo "結果: すべて合格"
else
  echo "結果: 不合格 ${fails} 件"
  cat "${work}/keeper.log"
  exit 1
fi
