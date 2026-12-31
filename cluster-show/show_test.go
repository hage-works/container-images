package main

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"

	coordinationv1 "k8s.io/api/coordination/v1"
	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/runtime/schema"
	dynfake "k8s.io/client-go/dynamic/fake"
	"k8s.io/client-go/kubernetes/fake"
	k8stesting "k8s.io/client-go/testing"
)

var now = time.Date(2030, 1, 2, 3, 30, 0, 0, time.UTC)

const metricsText = `# HELP node_load1 1m load average.
# TYPE node_load1 gauge
node_load1 0.5
node_cpu_seconds_total{cpu="0",mode="idle"} 100
node_cpu_seconds_total{cpu="0",mode="user"} 100
node_cpu_seconds_total{cpu="1",mode="idle"} 100
node_cpu_seconds_total{cpu="1",mode="user"} 100
node_memory_MemTotal_bytes 1.7179869184e+10
node_memory_MemAvailable_bytes 1.2884901888e+10
node_filesystem_size_bytes{device="/dev/sda2",fstype="ext4",mountpoint="/"} 1.073741824e+11
node_filesystem_avail_bytes{device="/dev/sda2",fstype="ext4",mountpoint="/"} 1.073741824e+10
node_boot_time_seconds 1.893e+09
node_network_info{address="02:00:00:00:00:01",device="wlan0",operstate="up"} 1
node_network_info{address="ee:ee:ee:ee:ee:ee",device="cali123",operstate="up"} 1
node_network_info{address="02:00:00:00:00:02",device="eno1",operstate="down"} 1
`

func node(name, ip string, ok bool) *corev1.Node {
	st := corev1.ConditionTrue
	if !ok {
		st = corev1.ConditionUnknown
	}
	return &corev1.Node{ObjectMeta: metav1.ObjectMeta{Name: name}, Status: corev1.NodeStatus{
		NodeInfo:   corev1.NodeSystemInfo{KubeletVersion: "v1.99.0"},
		Addresses:  []corev1.NodeAddress{{Type: corev1.NodeInternalIP, Address: ip}},
		Conditions: []corev1.NodeCondition{{Type: corev1.NodeReady, Status: st, Reason: "NodeStatusUnknown", LastTransitionTime: metav1.NewTime(now.Add(-time.Hour))}},
	}}
}

func pod(name, node string, phase corev1.PodPhase, age time.Duration, edit func(*corev1.Pod)) *corev1.Pod {
	p := &corev1.Pod{ObjectMeta: metav1.ObjectMeta{Name: name, Namespace: "app", CreationTimestamp: metav1.NewTime(now.Add(-age))}, Spec: corev1.PodSpec{NodeName: node}, Status: corev1.PodStatus{Phase: phase}}
	if edit != nil {
		edit(p)
	}
	return p
}

func waiting(reason string, restarts int32) func(*corev1.Pod) {
	return func(p *corev1.Pod) {
		p.Status.ContainerStatuses = []corev1.ContainerStatus{{RestartCount: restarts, State: corev1.ContainerState{Waiting: &corev1.ContainerStateWaiting{Reason: reason}}}}
	}
}

func object(kind, ns, name string, labels map[string]any, status map[string]any, created time.Time) *unstructured.Unstructured {
	return &unstructured.Unstructured{Object: map[string]any{"apiVersion": "argoproj.io/v1alpha1", "kind": kind,
		"metadata": map[string]any{"name": name, "namespace": ns, "labels": labels, "creationTimestamp": created.Format(time.RFC3339)}, "status": status}}
}

func app(name, sync, health string) *unstructured.Unstructured {
	return object("Application", "argocd", name, nil, map[string]any{"sync": map[string]any{"status": sync}, "health": map[string]any{"status": health}}, now)
}

func newViewer(t *testing.T, kube []runtime.Object, dyn ...runtime.Object) *viewer {
	t.Helper()
	calls := 0
	return &viewer{
		kube: fake.NewClientset(kube...),
		dyn: dynfake.NewSimpleDynamicClientWithCustomListKinds(runtime.NewScheme(),
			map[schema.GroupVersionResource]string{applications: "ApplicationList", workflowsGVR: "WorkflowList"}, dyn...),
		metrics: func(_ context.Context, host string) (samples, error) {
			if host == "192.0.2.9" {
				return nil, errors.New("届かない")
			}
			text := metricsText
			if calls++; calls > 1 { // 2 回目：1 CPU あたり 1 秒ずつ進み、4 分の 1 だけ使った
				text = strings.NewReplacer(`"0",mode="idle"} 100`, `"0",mode="idle"} 101.5`, `"0",mode="user"} 100`, `"0",mode="user"} 100.5`).Replace(text)
			}
			return parseMetrics(strings.NewReader(text))
		},
		now: func() time.Time { return now }, sleep: func(time.Duration) {}, loc: time.FixedZone("JST", 9*3600),
	}
}

func check(t *testing.T, got string, want, reject []string) {
	t.Helper()
	for _, w := range want {
		if !strings.Contains(got, w) {
			t.Errorf("%q がない:\n%s", w, got)
		}
	}
	for _, r := range reject {
		if strings.Contains(got, r) {
			t.Errorf("%q が出ている:\n%s", r, got)
		}
	}
}

func TestClusterHealthy(t *testing.T) {
	v := newViewer(t, []runtime.Object{
		node("a", "192.0.2.1", true), node("vm", "192.0.2.2", false),
		pod("web", "a", corev1.PodRunning, time.Hour, nil),
		pod("done", "a", corev1.PodSucceeded, time.Hour, nil),
		pod("on-vm", "vm", corev1.PodRunning, time.Hour, waiting("CrashLoopBackOff", 3)),
		pod("starting", "a", corev1.PodPending, time.Minute, waiting("ContainerCreating", 0)),
		pod("step", "a", corev1.PodFailed, time.Hour, func(p *corev1.Pod) { p.Labels = map[string]string{"workflows.argoproj.io/workflow": "w"} }),
	}, app("web", "Synced", "Healthy"))
	got := v.cluster(context.Background(), clusterOptions{Optional: pairs{"vm": "親の機械が眠っている間はふつう"}, ArgoCD: true, Metrics: true, DiskFreePercent: 5})
	check(t, got, []string{"クラスタ：問題はありません。", "ノード：2 台、問題なし", "vm：止まっています（親の機械が眠っている間はふつう）", "Pod：2 個、すべて正常", "Argo CD：1 個、すべて正常", "ストレージ：1 台、すべて正常"}, []string{"on-vm", "step"})
}

func TestClusterTroubles(t *testing.T) {
	v := newViewer(t, []runtime.Object{
		node("a", "192.0.2.1", true), node("b", "192.0.2.2", false), node("c", "192.0.2.9", true),
		pod("crash", "a", corev1.PodRunning, time.Hour, waiting("CrashLoopBackOff", 12)),
		pod("stuck", "", corev1.PodPending, time.Hour, nil),
		pod("unready", "a", corev1.PodRunning, time.Hour, func(p *corev1.Pod) {
			p.Status.Conditions = []corev1.PodCondition{{Type: corev1.PodReady, Status: corev1.ConditionFalse, LastTransitionTime: metav1.NewTime(now.Add(-time.Hour))}}
		}),
	}, app("web", "OutOfSync", "Degraded"))
	got := v.cluster(context.Background(), clusterOptions{ArgoCD: true, Metrics: true, DiskFreePercent: 15})
	check(t, got, []string{"気になる所が 6 件", "b：Ready ではありません（11:30 から", "app/crash：CrashLoopBackOff（再起動 12 回）", "app/stuck：始まっていません", "app/unready：Ready ではありません", "web：OutOfSync / Degraded", "a：90.0 / 100.0 GiB 使用（90%）", "c：読めませんでした"}, nil)
}

// 権限が足りないときも、読めなかった所を書いて続ける。「問題はありません」とは言い切らない
func TestClusterUnreadable(t *testing.T) {
	kube := fake.NewClientset(node("a", "192.0.2.1", true))
	kube.PrependReactor("list", "pods", func(k8stesting.Action) (bool, runtime.Object, error) { return true, nil, errors.New("forbidden") })
	v := newViewer(t, nil)
	v.kube = kube
	check(t, v.cluster(context.Background(), clusterOptions{}), []string{"読めた範囲では問題はありません", "Pod：読めませんでした（forbidden）", "ノード：1 台、すべて正常"}, nil)
}

func TestNode(t *testing.T) {
	v := newViewer(t, []runtime.Object{node("a", "192.0.2.1", true), node("vm", "192.0.2.2", false), pod("web", "a", corev1.PodRunning, time.Hour, nil)})
	check(t, v.node(context.Background(), nodeOptions{Name: "a", Metrics: true}),
		[]string{"a：動いています（Ready、ワーカー、Kubernetes v1.99.0）", "CPU：25% 使用（2 スレッド、負荷 0.50）", "メモリ：4.0 / 16.0 GiB 使用（25%）", "ストレージ：90.0 / 100.0 GiB 使用（90%）", "Pod：1 個", "IP：192.0.2.1", "MAC：02:00:00:00:00:01（wlan0）"},
		[]string{"ee:ee", "eno1"})
	check(t, v.node(context.Background(), nodeOptions{Name: "vm", DownNote: "親の機械を起こすと動きます。"}), []string{"止まっているか、つながっていません（11:30 から）。親の機械を起こすと動きます。", "192.0.2.2"}, nil)
	check(t, v.node(context.Background(), nodeOptions{Name: "none"}), []string{"none：読めませんでした"}, nil)
}

func TestLease(t *testing.T) {
	str, dur := "slack", int32(3600)
	show := func(holder *string, renewed, seen time.Duration, annotated bool) string {
		renew := metav1.NewMicroTime(now.Add(-renewed))
		l := &coordinationv1.Lease{ObjectMeta: metav1.ObjectMeta{Namespace: "p", Name: "pc"}, Spec: coordinationv1.LeaseSpec{HolderIdentity: holder, RenewTime: &renew, LeaseDurationSeconds: &dur}}
		if annotated {
			l.Annotations = map[string]string{"x/seen": now.Add(-seen).Format("2006-01-02T15:04:05.000000Z")}
		}
		return newViewer(t, []runtime.Object{l}).lease(context.Background(), leaseOptions{Label: "PC", Namespace: "p", Name: "pc", SeenAnnotation: "x/seen", Silent: 95 * time.Second,
			Holders: pairs{"slack": "予約中。{until} まで", "": "だれも使っていません"}, Facts: lines{"IP：192.0.2.5"}})
	}
	other := "job"
	for _, tc := range []struct{ got, want string }{
		{show(&str, 30*time.Minute, 20*time.Second, true), "PC：起きています。\n• 予約中。13:00 まで\n• IP：192.0.2.5"},
		{show(&other, 30*time.Minute, 20*time.Second, true), "PC：起きています。\n• job が使っています（13:00 まで）\n• IP：192.0.2.5"},
		{show(&str, 2*time.Hour, 20*time.Second, true), "PC：起きています。\n• だれも使っていません\n• IP：192.0.2.5"},
		{show(nil, 0, time.Hour, true), "PC：眠っているようです（最後に動いていたのは 11:30）。\n• IP：192.0.2.5"},
		{show(nil, 0, 0, false), "PC：起きているか分かりません（動いている印がありません）。\n• IP：192.0.2.5"},
	} {
		if tc.got != tc.want {
			t.Errorf("期待:\n%s\n実際:\n%s", tc.want, tc.got)
		}
	}
}

func TestWorkflows(t *testing.T) {
	l := map[string]any{"cron": "n"}
	at := func(d int) time.Time { return now.AddDate(0, 0, -d).Add(-9 * time.Hour) }
	wf := func(name string, days int, phase, message string) *unstructured.Unstructured {
		return object("Workflow", "v", name, l, map[string]any{"phase": phase, "message": message, "startedAt": at(days).Format(time.RFC3339), "finishedAt": at(days).Add(41 * time.Minute).Format(time.RFC3339)}, at(days))
	}
	v := newViewer(t, nil, wf("n1", 2, "Succeeded", ""), wf("n3", 0, "Failed", "child failed"), wf("n2", 1, "Succeeded", ""), object("Workflow", "v", "x", nil, map[string]any{"phase": "Error"}, now))
	got := v.workflows(context.Background(), workflowOptions{Label: "毎晩", Namespace: "v", Selector: "cron=n", Limit: 2})
	if want := "毎晩：最新は不合格です。\n• 1/2 03:30：不合格（41 分）。child failed\n• 1/1 03:30：合格（41 分）"; got != want {
		t.Errorf("期待:\n%s\n実際:\n%s", want, got)
	}
	check(t, v.workflows(context.Background(), workflowOptions{Label: "毎晩", Namespace: "v", Selector: "cron=none", Limit: 2}), []string{"残っている結果はありません"}, nil)
}

func TestRunRejects(t *testing.T) {
	for _, args := range [][]string{nil, {"secrets"}, {"node", "extra"}, {"lease", "--holder=x"}} {
		if err := run(args); err == nil {
			t.Errorf("%q: 誤りにならなかった", args)
		}
	}
}
