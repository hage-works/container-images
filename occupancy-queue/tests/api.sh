#!/usr/bin/env bash
# 本物の API サーバー（etcd と kube-apiserver。ノードも Pod も無い）で、CRD と順番係と入口の道具を確かめる。
#
# 使い方：tools/occupancy/tests/api.sh <etcd と kube-apiserver と kubectl のあるディレクトリ>
#   ディレクトリは setup-envtest（controller-runtime の道具）で取れる：setup-envtest use -p path
# 先に cargo build で順番係（target/debug/occupancy-queue）と入口の道具（target/debug/occupancy）を作っておく。
# jq が要る（道具の JSON の出力を読む）。
#
# kind を使わないのは、入れ子のコンテナが動かない作業の機械でも流せるようにするため。順番係が触るのは API だけなので、
# ノードが無くても同じことを確かめられる（持ち主は Pod の代わりに ConfigMap で置く）。
set -u

bin="${1:?etcd・kube-apiserver・kubectl のあるディレクトリを渡す}"
here="$(cd "$(dirname "$0")/.." && pwd)"
queue_bin="${here}/target/debug/occupancy-queue"
occ_bin="${here}/target/debug/occupancy"
work="$(mktemp -d)"
port=$((20000 + RANDOM % 20000))
fails=0

cleanup() {
  # kube-apiserver は TERM で止まるまで長く待つことがあるので、KILL で止める（状態は捨てる一時のもの）
  [ -n "${api_pid:-}" ] && kill -9 "${api_pid}" 2>/dev/null
  [ -n "${etcd_pid:-}" ] && kill -9 "${etcd_pid}" 2>/dev/null
  sleep 1
  rm -rf "${work}"
}
trap cleanup EXIT

ok() { echo "合格: $1"; }
ng() { echo "不合格: $1"; fails=$((fails + 1)); }

# --- API サーバーを立てる ----------------------------------------------------
openssl genrsa -out "${work}/sa.key" 2048 2>/dev/null
openssl rsa -in "${work}/sa.key" -pubout -out "${work}/sa.pub" 2>/dev/null
token="$(openssl rand -hex 16)"
printf '%s,admin,admin-uid,system:masters\n' "${token}" >"${work}/tokens.csv"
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
cat >"${work}/kubeconfig" <<EOF
apiVersion: v1
kind: Config
clusters: [{name: t, cluster: {server: "https://127.0.0.1:${port}", insecure-skip-tls-verify: true}}]
users: [{name: admin, user: {token: ${token}}}]
contexts: [{name: t, context: {cluster: t, user: admin}}]
current-context: t
EOF
export KUBECONFIG="${work}/kubeconfig"
# 作業の機械の外向きの中継を使う設定があっても、この API サーバーへは直につなぐ
export NO_PROXY="127.0.0.1,localhost${NO_PROXY:+,${NO_PROXY}}"
k() { "${bin}/kubectl" "$@"; }
for _ in $(seq 60); do k get --raw /readyz >/dev/null 2>&1 && break; sleep 1; done
k get --raw /readyz >/dev/null 2>&1 || { echo "API サーバーが立たない"; tail -20 "${work}/apiserver.log"; exit 1; }

k apply -f "${here}/config/crd/" >/dev/null
k wait --for=condition=Established crd --all --timeout=60s >/dev/null
k create namespace occupancy >/dev/null
k -n occupancy apply -f - >/dev/null <<'EOF'
apiVersion: occupancy.example.invalid/v1alpha1
kind: OccupancyQueue
metadata: {name: default}
spec:
  visibilityTimeoutSeconds: 600
  messageRetentionPeriodSeconds: 86400
  priorityGraceSeconds: {"100": 0, "50": 1800}
  redrivePolicy: {deadLetterTarget: dead-letter, maxReceiveCount: 1}
  purposeDefaults:
    nightly: {visibilityTimeoutSeconds: 600, maxHoldSeconds: 10800}
EOF

# 要求を 1 件作る：send <名前> <グループ> <優先度> [<追加の spec の行>...]
send() {
  local name="$1" group="$2" priority="$3"
  shift 3
  {
    printf 'apiVersion: occupancy.example.invalid/v1alpha1\nkind: Occupancy\nmetadata: {name: %s}\nspec:\n' "${name}"
    printf '  queue: default\n  messageGroupId: %s\n  priority: %s\n  purpose: {kind: nightly}\n' "${group}" "${priority}"
    printf '  holder: {kind: workflow, class: {name: CronWorkflow/verify/nightly}, instance: {name: Workflow/verify/%s, uid: u-%s}}\n' "${name}" "${name}"
    for line in "$@"; do printf '  %s\n' "${line}"; done
  } | k -n occupancy apply -f - 2>&1
}
state() { k -n occupancy get occupancy "$1" -o jsonpath='{.status.state}'; }
reason() { k -n occupancy get occupancy "$1" -o jsonpath='{.status.reason}'; }
run_queue() { "${queue_bin}" --namespace occupancy --once 2>>"${work}/queue.log"; }

# --- CRD の検査 ---------------------------------------------------------
if send p70 g 70 | grep -q 'Unsupported value: 70'; then ok "優先度 70 の要求は拒まれる"; else ng "優先度 70 の要求が作れた"; fi
if send hold g 100 'maxHoldSeconds: 43201' | grep -q 'less than or equal to 43200'; then ok "延長の上限 43201 の要求は拒まれる"; else ng "延長の上限 43201 の要求が作れた"; fi
if send hold2 g 100 'maxHoldSeconds: 43200' | grep -q created; then ok "延長の上限 43200 の要求は作れる"; else ng "延長の上限 43200 の要求が作れない"; fi
k -n occupancy delete occupancy hold2 >/dev/null
if printf 'apiVersion: occupancy.example.invalid/v1alpha1\nkind: Occupancy\nmetadata: {name: noholder}\nspec: {queue: default, messageGroupId: g, priority: 100, purpose: {kind: use}}\n' |
  k -n occupancy apply -f - 2>&1 | grep -q 'spec.holder: Required value'; then
  ok "占有者の欠けた要求は拒まれる"
else
  ng "占有者の欠けた要求が作れた"
fi
send cols g 100 >/dev/null
cols="$(k -n occupancy get occupancies | head -1)"
want="NAME OCCUPANCY.STATE OCCUPANCY.PURPOSE MESSAGE.GROUP_ID MESSAGE.PRIORITY MESSAGE.ORDER_AT HOLDER.CLASS HOLDER.INSTANCE HOLDER.INSTANCE.UID HOLDER.WORK MESSAGE.SENT_AT OCCUPANCY.STARTED_AT OCCUPANCY.EXPIRES_AT OCCUPANCY.ENDED_AT"
if [ "$(echo ${cols})" = "${want}" ]; then ok "kubectl get の列名が決めた形のとおり"; else ng "列名が違う：${cols}"; fi
# 占有者は本体に status を書いても無視される（status のサブリソースなので）
printf 'apiVersion: occupancy.example.invalid/v1alpha1\nkind: Occupancy\nmetadata: {name: cols}\nstatus: {state: InFlight}\n' |
  k -n occupancy apply --server-side --force-conflicts -f - >/dev/null 2>&1
if [ -z "$(state cols)" ]; then ok "占有者が本体に書いた status は無視される"; else ng "占有者の status が入った：$(state cols)"; fi
k -n occupancy delete occupancy cols >/dev/null

# --- 順番係 --------------------------------------------------------------
send a machine-x 100 >/dev/null
sleep 1
send b machine-x 100 >/dev/null
run_queue
if [ "$(state a)" = InFlight ] && [ "$(state b)" = Queued ]; then ok "同じグループの先の要求が受け取られ、後は待つ"; else ng "a=$(state a) b=$(state b)"; fi
k -n occupancy get occupancies -l occupancy.example.invalid/message-group-id=machine-x -o name | grep -q '/b$' &&
  ok "グループ ID がラベルに写り、-l で 1 つの資源の並びを読める" || ng "ラベルで読めない"

k -n occupancy patch occupancy a --type=merge -p '{"spec":{"deleted":true}}' >/dev/null
run_queue
if [ "$(state a)" = Deleted ] && [ "$(state b)" = InFlight ]; then ok "使い終わると、次が受け取られる"; else ng "a=$(state a) b=$(state b)"; fi
if k -n occupancy patch occupancy a --type=merge -p '{"spec":{"deleted":false}}' 2>&1 | grep -q '一度 true にしたら戻せない'; then
  ok "消した印は戻せない"
else
  ng "消した印を戻せた"
fi

# 持ち主が k8s のオブジェクトで、消えたら期限を待たずに切れる
k -n occupancy create configmap holder-c >/dev/null
uid="$(k -n occupancy get configmap holder-c -o jsonpath='{.metadata.uid}')"
k -n occupancy patch occupancy b --type=merge -p '{"spec":{"deleted":true}}' >/dev/null
send c machine-x 100 >/dev/null
k -n occupancy patch occupancy c --type=merge -p "{\"spec\":{\"holder\":{\"instance\":{\"objectRef\":{\"apiVersion\":\"v1\",\"kind\":\"ConfigMap\",\"name\":\"holder-c\",\"uid\":\"${uid}\"}}}}}" >/dev/null
run_queue
[ "$(state c)" = InFlight ] || ng "持ち主つきの c が受け取られない：$(state c)"
k -n occupancy delete configmap holder-c >/dev/null
run_queue
if [ "$(state c)" = DeadLetter ] && [ "$(reason c)" = HolderGone ]; then ok "持ち主が消えると、期限を待たずに切れる"; else ng "c=$(state c) $(reason c)"; fi

# グループを止めると、受け取り中は中断で終わり、待ちは残る。止めを外すと先頭から受け取る
send d machine-y 100 >/dev/null
sleep 1
send e machine-y 100 >/dev/null
run_queue
printf 'apiVersion: occupancy.example.invalid/v1alpha1\nkind: OccupancyGroupPause\nmetadata: {name: machine-y}\nspec: {interruptInFlight: true, reason: recovery}\n' |
  k -n occupancy apply -f - >/dev/null
run_queue
if [ "$(state d)" = DeadLetter ] && [ "$(reason d)" = GroupPaused ] && [ "$(state e)" = Queued ]; then
  ok "止めると受け取り中は中断で終わり、待ちは残る"
else
  ng "d=$(state d) $(reason d) e=$(state e)"
fi
k -n occupancy delete occupancygrouppause machine-y >/dev/null
run_queue
if [ "$(state e)" = InFlight ]; then ok "止めを外すと先頭から受け取る"; else ng "e=$(state e)"; fi

# 2 つの順番係が同時に動いても、1 つのグループに受け取り中は 1 件まで
for i in $(seq 1 8); do send "z${i}" machine-z 100 >/dev/null; done
for _ in 1 2 3; do
  run_queue &
  first=$!
  run_queue &
  second=$!
  wait "${first}" "${second}"
done
inflight="$(k -n occupancy get occupancies -l occupancy.example.invalid/message-group-id=machine-z -o jsonpath='{range .items[*]}{.status.state}{"\n"}{end}' | grep -c InFlight)"
if [ "${inflight}" = 1 ]; then ok "2 つの順番係が同時に動いても、受け取り中は 1 件"; else ng "受け取り中が ${inflight} 件"; fi

# 期限切れなどで終わった要求はデッドレターのキューへ移り、キューの長さに数えられる
k -n occupancy apply -f - >/dev/null <<'EOF2'
apiVersion: occupancy.example.invalid/v1alpha1
kind: OccupancyQueue
metadata: {name: dead-letter}
spec: {visibilityTimeoutSeconds: 600, messageRetentionPeriodSeconds: 1209600, priorityGraceSeconds: {"100": 0, "50": 0}}
EOF2
run_queue
dl="$(k -n occupancy get occupancies -l occupancy.example.invalid/queue=dead-letter -o name | sort | tr '\n' ' ')"
dlen="$(k -n occupancy get occupancyqueue dead-letter -o jsonpath='{.status.approximateNumberOfMessages}')"
if [ "${dl}" = "occupancy.occupancy.example.invalid/c occupancy.occupancy.example.invalid/d " ] && [ "${dlen}" = 2 ]; then
  ok "期限切れ・中断で終わった要求はデッドレターのキューへ移り、その長さに数えられる"
else
  ng "デッドレター：${dl}（長さ ${dlen}）"
fi
notvis="$(k -n occupancy get occupancyqueue default -o jsonpath='{.status.approximateNumberOfMessagesNotVisible}')"
# 受け取り中は machine-y の e と machine-z の 1 件
if [ "${notvis}" = 2 ]; then ok "キューの status に受け取り中の数が出る"; else ng "受け取り中の数 ${notvis}"; fi

# 終わった要求は、残す長さを過ぎたら消える（長さを 1 秒にして確かめる）
k -n occupancy patch occupancyqueue default --type=merge -p '{"spec":{"endedRetentionSeconds":1}}' >/dev/null
sleep 2
run_queue
if ! k -n occupancy get occupancy a >/dev/null 2>&1 && k -n occupancy get occupancy e >/dev/null 2>&1; then
  ok "終わった要求は残す長さを過ぎたら消え、受け取り中は残る"
else
  ng "a が残った、または e が消えた"
fi

# 常駐の形（知らせとリーダー選出）：2 つ立て、間隔を 60 秒にしても、知らせで 5 秒のうちに受け取られ、
# リーダーの Lease の持ち主は 1 つだけ
"${queue_bin}" --namespace occupancy --interval 60 --holder q1 2>>"${work}/queue.log" &
q1=$!
disown "${q1}"
"${queue_bin}" --namespace occupancy --interval 60 --holder q2 2>>"${work}/queue.log" &
q2=$!
disown "${q2}"
sleep 3
send w1 machine-w 100 >/dev/null
got=""
for _ in 1 2 3 4 5 6 7 8 9 10; do
  got="$(state w1)"
  [ "${got}" = InFlight ] && break
  sleep 0.5
done
if [ "${got}" = InFlight ]; then ok "知らせを受けて、間隔（60 秒）を待たずに受け取る"; else ng "5 秒のうちに受け取られない：${got}"; fi
holder="$(k -n occupancy get lease occupancy-queue-leader -o jsonpath='{.spec.holderIdentity}')"
if [ "${holder}" = q1 ] || [ "${holder}" = q2 ]; then ok "リーダーの Lease の持ち主は 1 つ（${holder}）"; else ng "リーダーの持ち主：${holder}"; fi
# リーダーを止めると、もう 1 つが Lease の期限（15 秒）の後に引き継いで受け取る
if [ "${holder}" = q1 ]; then kill -9 "${q1}"; other=q2; else kill -9 "${q2}"; other=q1; fi
k -n occupancy patch occupancy w1 --type=merge -p '{"spec":{"deleted":true}}' >/dev/null
send w2 machine-w 100 >/dev/null
got=""
for _ in $(seq 1 60); do
  got="$(state w2)"
  [ "${got}" = InFlight ] && break
  sleep 0.5
done
now_holder="$(k -n occupancy get lease occupancy-queue-leader -o jsonpath='{.spec.holderIdentity}')"
if [ "${got}" = InFlight ] && [ "${now_holder}" = "${other}" ]; then
  ok "リーダーが止まると、もう 1 つが引き継いで受け取る"
else
  ng "引き継ぎ：w2=${got} 持ち主=${now_holder}"
fi
kill -9 "${q1}" "${q2}" 2>/dev/null

# --- 入口の道具（occupancy） ---------------------------------------------
occ() { "${occ_bin}" "$1" --namespace occupancy "${@:2}" 2>>"${work}/occ.log"; }
holder() { printf '{"kind":"workflow","class":{"name":"CronWorkflow/verify/nightly"},"instance":{"name":"Workflow/verify/%s","uid":"u-%s"}}' "$1" "$1"; }
sendm() { occ send-message --name "$1" --message-group-id "$2" --priority 100 --holder "$(holder "${3:-$1}")" --purpose-kind nightly; }
field() { printf '%s' "$1" | jq -r ".$2"; }
# 上の確かめで残す長さを 1 秒にしたので、終わった要求が一覧に残る長さへ戻す
k -n occupancy patch occupancyqueue default --type=merge -p '{"spec":{"endedRetentionSeconds":604800}}' >/dev/null

first="$(sendm t1 machine-t)"
again="$(sendm t1 machine-t)"
if [ "$(field "${first}" created)" = true ] && [ "$(field "${again}" created)" = false ] && [ "$(field "${again}" state)" = Queued ]; then
  ok "同じ名前の二重送信は、作らずに既にある要求を成功として返す"
else
  ng "二重送信：${first} / ${again}"
fi
run_queue
got="$(occ wait --name t1 --timeout 10)"
if [ $? -eq 0 ] && [ "$(field "${got}" state)" = InFlight ]; then ok "wait は受け取られたら 0 で戻る"; else ng "wait：${got}"; fi

sendm t2 machine-t >/dev/null
got="$(occ wait --name t2 --timeout 2 --cancel-on-timeout)"
code=$?
run_queue
if [ "${code}" = 4 ] && [ "$(field "${got}" cancelled)" = true ] && [ "$(state t2)" = Cancelled ]; then
  ok "wait の上限で、頼めば取り下げて 4 で戻り、順番係が Cancelled にする"
else
  ng "上限の取り下げ：code=${code} ${got} state=$(state t2)"
fi
got="$(occ wait --name t2 --timeout 5)"
if [ $? -eq 3 ] && [ "$(field "${got}" state)" = Cancelled ]; then ok "終わった要求を待つと、その状態で 3 で戻る"; else ng "終わった要求の wait：${got}"; fi

sendm t3 machine-t >/dev/null
got="$(occ wait --name t3 --timeout 2)"
code=$?
run_queue
if [ "${code}" = 4 ] && [ "$(field "${got}" cancelled)" = false ] && [ "$(state t3)" = Queued ]; then
  ok "取り下げを頼まなければ、上限を過ぎても待ちのまま残る"
else
  ng "上限で残す：code=${code} ${got} state=$(state t3)"
fi
if occ delete-message --name t3 >/dev/null; then ng "待ちの要求を delete-message で消せた"; else
  grep -q 't3 は Queued なので' "${work}/occ.log" && ok "待ちの要求は delete-message で消せず、状態を理由に断る" || ng "断った理由が違う"
fi
if occ cancel-message --name t1 >/dev/null; then ng "受け取り中の要求を cancel-message で取り下げられた"; else ok "受け取り中の要求は cancel-message で取り下げられない"; fi

before="$(k -n occupancy get occupancy t1 -o jsonpath='{.status.visibleAt}')"
occ change-message-visibility --name t1 --seconds 900 >/dev/null
run_queue
after="$(k -n occupancy get occupancy t1 -o jsonpath='{.status.visibleAt}')"
applied="$(k -n occupancy get occupancy t1 -o jsonpath='{.status.appliedChangeRequestedAt}')"
if [ -n "${applied}" ] && [ "${after}" \> "${before}" ]; then ok "change-message-visibility で期限が延びる（${before} → ${after}）"; else ng "延長：${before} → ${after}（${applied}）"; fi

# 受け取り中の間、延ばし続ける（--repeat-every）。受け取り中でなくなったら 0 で終わる
occ change-message-visibility --name t1 --seconds 900 --repeat-every 1 >"${work}/repeat.log" &
rep=$!
sleep 3
n="$(grep -c requestedSeconds "${work}/repeat.log")"
sendm t4 machine-t >/dev/null
occ cancel-message --name t4 >/dev/null
k -n occupancy patch occupancy t1 --type=merge -p '{"spec":{"deleted":true}}' >/dev/null
run_queue
for _ in 1 2 3 4 5; do kill -0 "${rep}" 2>/dev/null || break; sleep 1; done
if kill -0 "${rep}" 2>/dev/null; then
  kill "${rep}"; ng "--repeat-every が、受け取り中でなくなっても終わらない"
elif wait "${rep}" && [ "${n}" -ge 2 ] && grep -q '"stopped":true' "${work}/repeat.log"; then
  ok "--repeat-every で受け取り中の間は延ばし続け（${n} 回）、受け取り中でなくなったら 0 で終わる"
else
  ng "--repeat-every：回数 ${n}、$(tail -1 "${work}/repeat.log")"
fi

# 要求に注記を付けて送る（使う側の言葉。順番係は読まない）
occ send-message --name t5 --message-group-id machine-t --priority 100 --holder "$(holder t5)" --purpose-kind nightly --annotation example.invalid/on-end=stay --annotation example.invalid/note=a=b >/dev/null
got="$(k -n occupancy get occupancy t5 -o json | jq -r '[.metadata.annotations["example.invalid/on-end"], .metadata.annotations["example.invalid/note"]] | join(" ")')"
if [ "${got}" = "stay a=b" ]; then ok "--annotation で要求に注記を付けて送れる（値の = は値に残る）"; else ng "注記：${got}"; fi
if occ send-message --name t6 --message-group-id machine-t --priority 100 --holder "$(holder t6)" --purpose-kind nightly --annotation novalue >/dev/null 2>&1; then
  ng "= の無い --annotation が通った"
else
  ok "= の無い --annotation は使い方の誤り"
fi
occ cancel-message --name t5 >/dev/null
run_queue

list="$(occ list-messages --message-group-id machine-t --output json | jq -r '[.[].name] | join(" ")')"
table="$(occ list-messages --message-group-id machine-t | head -1 | awk '{print $1, $2, $4}')"
if [ "${list}" = "t1 t2 t3 t4 t5" ] && [ "${table}" = "NAME OCCUPANCY.STATE MESSAGE.GROUP_ID" ]; then
  ok "list-messages は 1 つの資源の要求を並べる時刻の順に、CRD の表示列と同じ列名で出す"
else
  ng "一覧：${list} / ${table}"
fi

# 待っている間に受け取られたら、wait はその場で戻る
occ wait --name t3 --timeout 30 >"${work}/wait-t3" &
waiter=$!
sleep 2
occ delete-message --name t1 >/dev/null
run_queue
wait "${waiter}"
code=$?
if [ "${code}" = 0 ] && [ "$(field "$(cat "${work}/wait-t3")" state)" = InFlight ]; then ok "待っている間に受け取られると、wait はその場で戻る"; else ng "待ちの途中の受け取り：code=${code} $(cat "${work}/wait-t3")"; fi

# 順に反する待ち：同じ占有者が後ろの ID の資源（machine-u）を持ったまま、前の ID の資源（machine-a）を待つと、
# 取り下げを頼まなくても上限で取り下げる（上限の 300 秒への縮みは単体テストで確かめる）
sendm hold-u machine-u same-holder >/dev/null
sendm busy-a machine-a other-holder >/dev/null
run_queue
sendm wait-a machine-a same-holder >/dev/null
got="$(occ wait --name wait-a --timeout 2)"
code=$?
run_queue
if [ "${code}" = 4 ] && [ "$(field "${got}" cancelled)" = true ] && [ "$(state wait-a)" = Cancelled ] && grep -q '順に反する待ち' "${work}/occ.log"; then
  ok "順に反する待ちは、頼まなくても上限で取り下げる"
else
  ng "順に反する待ち：code=${code} ${got} state=$(state wait-a)"
fi

occ pause-group --message-group-id machine-u --reason recovery --interrupt-in-flight >/dev/null
run_queue
paused="$(state hold-u) $(reason hold-u)"
occ resume-group --message-group-id machine-u >/dev/null
if [ "${paused}" = "DeadLetter GroupPaused" ] && ! k -n occupancy get occupancygrouppause machine-u >/dev/null 2>&1; then
  ok "pause-group で受け取り中が中断で終わり、resume-group で止めが外れる"
else
  ng "止める・外す：${paused}"
fi
if occ send-message --name bad --message-group-id g --priority 100 --holder "$(holder bad)" --purpose-kind nightly --purpose-nte x >/dev/null 2>&1; then
  ng "知らない引数で送れた"
else
  ok "知らない引数（綴りの誤り）は黙って無視せず、使い方の誤りにする"
fi

# --- 名乗りの縛り（config/policy/name-binding.yaml） ------------------------
k apply -f "${here}/config/policy/" >/dev/null
k -n occupancy create configmap occupancy-name-binding --from-literal=exemptServiceAccounts=occupancy/bot >/dev/null
k create namespace dev >/dev/null
k -n dev create serviceaccount mdc >/dev/null
k -n occupancy create serviceaccount bot >/dev/null
k -n occupancy create role occupant --verb=get,list,watch,create,patch,update --resource=occupancies.occupancy.example.invalid >/dev/null
k -n occupancy create rolebinding occupant --role=occupant --serviceaccount=dev:mdc --serviceaccount=occupancy:bot >/dev/null
# Pod はノードが無いので Pending のまま。鍵はその Pod に結びつける（kubectl create token --bound-object-*）
pod() {
  printf 'apiVersion: v1\nkind: Pod\nmetadata: {name: %s, namespace: %s}\nspec: {serviceAccountName: %s, automountServiceAccountToken: false, containers: [{name: c, image: example.invalid/x}]}\n' "$1" "$2" "$3" |
    k apply -f - >/dev/null
  k -n "$2" get pod "$1" -o jsonpath='{.metadata.uid}'
}
# 鍵 1 本の kubeconfig を作る：as <ファイル> <名前空間> <ServiceAccount> <Pod> <uid>
as() {
  local t
  t="$(k -n "$2" create token "$3" --bound-object-kind Pod --bound-object-name "$4" --bound-object-uid "$5" --duration 10m)"
  printf 'apiVersion: v1\nkind: Config\nclusters: [{name: t, cluster: {server: "https://127.0.0.1:%s", insecure-skip-tls-verify: true}}]\nusers: [{name: u, user: {token: %s}}]\ncontexts: [{name: t, context: {cluster: t, user: u}}]\ncurrent-context: t\n' "${port}" "${t}" >"$1"
}
podholder() { printf '{"kind":"pod","class":{"name":"mdc"},"instance":{"name":"Pod/dev/%s","objectRef":{"apiVersion":"v1","kind":"Pod","namespace":"dev","name":"%s","uid":"%s"}}}' "$1" "$1" "$2"; }
uid1="$(pod p1 dev mdc)"
uid2="$(pod p2 dev mdc)"
uid3="$(pod p3 occupancy bot)"
as "${work}/kc-p1" dev mdc p1 "${uid1}"
as "${work}/kc-p2" dev mdc p2 "${uid2}"
as "${work}/kc-p3" occupancy bot p3 "${uid3}"
occas() { KUBECONFIG="$1" "${occ_bin}" "$2" --namespace occupancy "${@:3}" 2>&1; }

# ポリシーが効くまで（API サーバーが読み込むまで）少し待つ
for _ in $(seq 1 30); do
  out="$(occas "${work}/kc-p1" send-message --name spoof --message-group-id sandbox-dev --priority 100 --holder "$(podholder p2 "${uid2}")" --purpose-kind work)"
  printf '%s' "${out}" | grep -q '呼んだ Pod 自身' && break
  k -n occupancy delete occupancy spoof >/dev/null 2>&1
  sleep 1
done
if printf '%s' "${out}" | grep -q '呼んだ Pod 自身'; then ok "Pod に結びついた鍵で、ほかの Pod を名乗った要求は拒まれる"; else ng "ほかの Pod を名乗れた：${out}"; fi
out="$(occas "${work}/kc-p1" send-message --name own-p1 --message-group-id sandbox-dev --priority 100 --holder "$(podholder p1 "${uid1}")" --purpose-kind work)"
if [ "$(field "${out}" created)" = true ]; then ok "自分の Pod を名乗った要求は送れる"; else ng "自分の名前で送れない：${out}"; fi
out="$(occas "${work}/kc-p2" cancel-message --name own-p1)"
if printf '%s' "${out}" | grep -q '呼んだ Pod 自身'; then ok "ほかの Pod の要求は取り下げられない"; else ng "ほかの Pod の要求を取り下げられた：${out}"; fi
run_queue
if [ "$(state own-p1)" = InFlight ]; then ok "縛りは順番係の書き込み（status とラベル）に当たらない"; else ng "順番係が書けない：$(state own-p1)"; fi
out="$(occas "${work}/kc-p3" send-message --name bot-person --message-group-id machine-b --priority 100 --holder '{"kind":"person","class":{"name":"slack-user"},"instance":{"name":"U0000000000"}}' --purpose-kind use)"
if [ "$(field "${out}" created)" = true ]; then ok "家が許した ServiceAccount（bot）は、ほかの者の名前で送れる"; else ng "許した bot が送れない：${out}"; fi
out="$(occas "${work}/kc-p1" delete-message --name own-p1)"
if [ "$(field "${out}" deleted)" = true ]; then ok "自分の要求は消せる"; else ng "自分の要求を消せない：${out}"; fi
k -n dev delete pod p1 --grace-period=0 --force >/dev/null 2>&1
got=""
for _ in $(seq 1 20); do
  got="$(occas "${work}/kc-p1" list-messages --output json)"
  printf '%s' "${got}" | grep -qi 'unauthorized' && break
  sleep 1
done
if printf '%s' "${got}" | grep -qi 'unauthorized'; then ok "Pod を消した後は、その Pod に結びついた鍵が使えない"; else ng "消した Pod の鍵が使えた：$(printf '%s' "${got}" | head -c 200)"; fi

if [ "${fails}" -eq 0 ]; then
  echo "結果: すべて合格"
else
  echo "結果: 不合格 ${fails} 件（順番係と道具の記録）"
  cat "${work}/queue.log" "${work}/occ.log" 2>/dev/null
  exit 1
fi
