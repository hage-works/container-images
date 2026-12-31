package main

import (
	"context"
	"fmt"
	"slices"
	"sort"
	"strings"
	"time"

	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/runtime/schema"
)

var (
	applications = schema.GroupVersionResource{Group: "argoproj.io", Version: "v1alpha1", Resource: "applications"}
	workflowsGVR = schema.GroupVersionResource{Group: "argoproj.io", Version: "v1alpha1", Resource: "workflows"}
)

// settle より新しい不調は、起動の途中とみなして出さない
const settle = 5 * time.Minute

// maxItems は、1 つの種類で名前を並べる上限
const maxItems = 10

func (v *viewer) clock(t time.Time) string {
	t = t.In(v.loc)
	if n := v.now().In(v.loc); t.Year() == n.Year() && t.YearDay() == n.YearDay() {
		return t.Format("15:04")
	}
	return t.Format("1/2 15:04")
}

func span(d time.Duration) string {
	switch {
	case d < time.Minute:
		return fmt.Sprintf("%d 秒", int(d.Seconds()))
	case d < time.Hour:
		return fmt.Sprintf("%d 分", int(d.Minutes()))
	case d < 24*time.Hour:
		return fmt.Sprintf("%d 時間 %d 分", int(d.Hours()), int(d.Minutes())%60)
	}
	return fmt.Sprintf("%d 日 %d 時間", int(d.Hours())/24, int(d.Hours())%24)
}

func ready(n corev1.Node) (bool, corev1.NodeCondition) {
	for _, c := range n.Status.Conditions {
		if c.Type == corev1.NodeReady {
			return c.Status == corev1.ConditionTrue, c
		}
	}
	return false, corev1.NodeCondition{}
}

func internalIP(n corev1.Node) string {
	for _, a := range n.Status.Addresses {
		if a.Type == corev1.NodeInternalIP {
			return a.Address
		}
	}
	return ""
}

// section は「• 題：文」と、その下に並べる行
func section(title, text string, items []string) string {
	s := "• " + title + "：" + text
	for i, it := range items {
		if i == maxItems {
			return s + fmt.Sprintf("\n    - ほか %d 件", len(items)-maxItems)
		}
		s += "\n    - " + it
	}
	return s
}

func unreadable(title string, err error) string {
	return section(title, fmt.Sprintf("読めませんでした（%v）", err), nil)
}

// --- cluster ---

type clusterOptions struct {
	Optional        pairs
	ArgoCD, Metrics bool
	DiskFreePercent float64
}

func (v *viewer) cluster(ctx context.Context, o clusterOptions) string {
	var body []string
	problems, unknown := 0, false
	add := func(title string, total int, unit string, bad, notes []string) {
		problems += len(bad)
		text := fmt.Sprintf("%d %s、すべて正常", total, unit)
		if len(bad) > 0 {
			text = fmt.Sprintf("%d %sのうち %d %sに問題", total, unit, len(bad), unit)
		}
		if len(bad) == 0 && len(notes) > 0 {
			text = fmt.Sprintf("%d %s、問題なし", total, unit)
		}
		body = append(body, section(title, text, append(bad, notes...)))
	}

	asleep := map[string]bool{} // 止まっていてよいノードのうち、いま止まっているもの
	nodes, err := v.kube.CoreV1().Nodes().List(ctx, metav1.ListOptions{})
	if err != nil {
		unknown = true
		body = append(body, unreadable("ノード", err))
	} else {
		var bad, notes []string
		for _, n := range nodes.Items {
			ok, c := ready(n)
			note, optional := o.Optional[n.Name]
			switch {
			case !ok && optional:
				asleep[n.Name] = true
				notes = append(notes, fmt.Sprintf("%s：止まっています（%s）", n.Name, note))
			case !ok:
				bad = append(bad, fmt.Sprintf("%s：Ready ではありません（%s から。%s）", n.Name, v.clock(c.LastTransitionTime.Time), c.Reason))
			case n.Spec.Unschedulable:
				notes = append(notes, n.Name+"：新しい Pod を置かない設定です（cordon）")
			}
		}
		add("ノード", len(nodes.Items), "台", bad, notes)
	}

	pods, err := v.kube.CoreV1().Pods("").List(ctx, metav1.ListOptions{})
	if err != nil {
		unknown = true
		body = append(body, unreadable("Pod", err))
	} else {
		var bad []string
		total := 0
		for _, p := range pods.Items {
			// 終わった仕事と、止まっていてよいノードの上のものは数えない
			if p.Status.Phase == corev1.PodSucceeded || asleep[p.Spec.NodeName] || p.Labels["workflows.argoproj.io/workflow"] != "" {
				continue
			}
			total++
			if why := v.podTrouble(p); why != "" {
				bad = append(bad, fmt.Sprintf("%s/%s：%s", p.Namespace, p.Name, why))
			}
		}
		add("Pod", total, "個", bad, nil)
	}

	if o.ArgoCD {
		apps, err := v.dyn.Resource(applications).List(ctx, metav1.ListOptions{})
		if err != nil {
			unknown = true
			body = append(body, unreadable("Argo CD", err))
		} else {
			var bad []string
			for _, a := range apps.Items {
				sync, _, _ := unstructured.NestedString(a.Object, "status", "sync", "status")
				health, _, _ := unstructured.NestedString(a.Object, "status", "health", "status")
				if sync != "Synced" || health != "Healthy" {
					bad = append(bad, fmt.Sprintf("%s：%s / %s", a.GetName(), orUnknown(sync), orUnknown(health)))
				}
			}
			add("Argo CD", len(apps.Items), "個", bad, nil)
		}
	}

	if o.Metrics && nodes != nil {
		var bad, notes []string
		total := 0
		for _, n := range nodes.Items {
			if ok, _ := ready(n); !ok {
				continue
			}
			total++
			s, err := v.metrics(ctx, internalIP(n))
			if err != nil {
				unknown = true
				notes = append(notes, fmt.Sprintf("%s：読めませんでした（%v）", n.Name, err))
				continue
			}
			size, ok1 := s.get("node_filesystem_size_bytes", "mountpoint", "/")
			avail, ok2 := s.get("node_filesystem_avail_bytes", "mountpoint", "/")
			if ok1 && ok2 && avail/size*100 < o.DiskFreePercent {
				bad = append(bad, fmt.Sprintf("%s：%s", n.Name, usage(size-avail, size)))
			}
		}
		add("ストレージ", total, "台", bad, notes)
	}

	head := "クラスタ：問題はありません。"
	switch {
	case problems > 0:
		head = fmt.Sprintf("クラスタ：気になる所が %d 件あります。", problems)
	case unknown:
		head = "クラスタ：読めた範囲では問題はありません。"
	}
	return head + "\n" + strings.Join(body, "\n")
}

func orUnknown(s string) string {
	if s == "" {
		return "不明"
	}
	return s
}

// podTrouble は、Pod の調子が悪い理由（悪くなければ空）
func (v *viewer) podTrouble(p corev1.Pod) string {
	old := v.now().Sub(p.CreationTimestamp.Time) > settle
	restarts := int32(0)
	for _, c := range slices.Concat(p.Status.InitContainerStatuses, p.Status.ContainerStatuses) {
		restarts += c.RestartCount
		if w := c.State.Waiting; w != nil && w.Reason != "ContainerCreating" && w.Reason != "PodInitializing" && w.Reason != "" {
			return fmt.Sprintf("%s（再起動 %d 回）", w.Reason, c.RestartCount)
		}
	}
	switch {
	case p.DeletionTimestamp != nil:
		if v.now().Sub(p.DeletionTimestamp.Time) > settle {
			return "消えかけたまま止まっています"
		}
	case p.Status.Phase == corev1.PodFailed:
		return "失敗（" + orUnknown(p.Status.Reason) + "）"
	case p.Status.Phase == corev1.PodPending && old:
		return "始まっていません（Pending）"
	case p.Status.Phase == corev1.PodRunning:
		for _, c := range p.Status.Conditions {
			if c.Type == corev1.PodReady && c.Status != corev1.ConditionTrue && v.now().Sub(c.LastTransitionTime.Time) > settle {
				return fmt.Sprintf("Ready ではありません（再起動 %d 回）", restarts)
			}
		}
	}
	return ""
}

// --- node ---

type nodeOptions struct {
	Name, DownNote string
	Metrics        bool
}

func (v *viewer) node(ctx context.Context, o nodeOptions) string {
	n, err := v.kube.CoreV1().Nodes().Get(ctx, o.Name, metav1.GetOptions{})
	if err != nil {
		return fmt.Sprintf("%s：読めませんでした（%v）", o.Name, err)
	}
	ok, c := ready(*n)
	ip := internalIP(*n)
	if !ok {
		text := fmt.Sprintf("%s：止まっているか、つながっていません（%s から）。", o.Name, v.clock(c.LastTransitionTime.Time))
		if o.DownNote != "" {
			text += o.DownNote
		}
		return text + "\n• IP：" + ip
	}
	role := "ワーカー"
	if _, cp := n.Labels["node-role.kubernetes.io/control-plane"]; cp {
		role = "コントロールプレーン"
	}
	out := []string{fmt.Sprintf("%s：動いています（Ready、%s、Kubernetes %s）。", o.Name, role, n.Status.NodeInfo.KubeletVersion)}
	for _, c := range n.Status.Conditions {
		if c.Type != corev1.NodeReady && c.Status == corev1.ConditionTrue {
			out = append(out, fmt.Sprintf("• 注意：%s（%s）", c.Type, c.Message))
		}
	}
	if n.Spec.Unschedulable {
		out = append(out, "• 注意：新しい Pod を置かない設定です（cordon）")
	}
	var macs []string
	if o.Metrics {
		s, err := v.metrics(ctx, ip)
		if err != nil {
			out = append(out, unreadable("CPU・メモリ・ストレージ", err))
		} else {
			macs = s.macs()
			out = append(out, v.resources(ctx, ip, s)...)
		}
	}
	pods, err := v.kube.CoreV1().Pods("").List(ctx, metav1.ListOptions{FieldSelector: "spec.nodeName=" + o.Name})
	if err != nil {
		out = append(out, unreadable("Pod", err))
	} else {
		running := 0
		for _, p := range pods.Items {
			if p.Status.Phase == corev1.PodRunning {
				running++
			}
		}
		out = append(out, fmt.Sprintf("• Pod：%d 個", running))
	}
	out = append(out, "• IP："+ip)
	if len(macs) > 0 {
		out = append(out, "• MAC："+strings.Join(macs, "、"))
	}
	return strings.Join(out, "\n")
}

// resources は CPU・メモリ・ストレージ・起動してからの時間。CPU は 2 秒あけて 2 回読んだ差
func (v *viewer) resources(ctx context.Context, ip string, a samples) []string {
	var out []string
	ta, ia, cpus := a.cpuTimes()
	if load, ok := a.get("node_load1"); ok && cpus > 0 {
		text := fmt.Sprintf("• CPU：%d スレッド、負荷 %.2f", cpus, load)
		v.sleep(2 * time.Second)
		if b, err := v.metrics(ctx, ip); err == nil {
			if tb, ib, _ := b.cpuTimes(); tb > ta {
				text = fmt.Sprintf("• CPU：%.0f%% 使用（%d スレッド、負荷 %.2f）", max(0, (1-(ib-ia)/(tb-ta))*100), cpus, load)
			}
		}
		out = append(out, text)
	}
	if total, ok := a.get("node_memory_MemTotal_bytes"); ok {
		if avail, ok := a.get("node_memory_MemAvailable_bytes"); ok {
			out = append(out, "• メモリ："+usage(total-avail, total))
		}
	}
	if size, ok := a.get("node_filesystem_size_bytes", "mountpoint", "/"); ok {
		if avail, ok := a.get("node_filesystem_avail_bytes", "mountpoint", "/"); ok {
			out = append(out, "• ストレージ："+usage(size-avail, size))
		}
	}
	if boot, ok := a.get("node_boot_time_seconds"); ok {
		out = append(out, "• 起動してから："+span(v.now().Sub(time.Unix(int64(boot), 0))))
	}
	return out
}

// --- lease ---

type leaseOptions struct {
	Label, Namespace, Name, SeenAnnotation string
	Silent                                 time.Duration
	Holders                                pairs
	Facts                                  lines
}

func (v *viewer) lease(ctx context.Context, o leaseOptions) string {
	l, err := v.kube.CoordinationV1().Leases(o.Namespace).Get(ctx, o.Name, metav1.GetOptions{})
	if err != nil {
		return fmt.Sprintf("%s：読めませんでした（%v）", o.Label, err)
	}
	now := v.now()
	var out []string
	awake := false
	if seen, err := time.Parse(time.RFC3339Nano, l.Annotations[o.SeenAnnotation]); err != nil {
		out = append(out, o.Label+"：起きているか分かりません（動いている印がありません）。")
	} else if awake = now.Sub(seen) < o.Silent; awake {
		out = append(out, o.Label+"：起きています。")
	} else {
		out = append(out, fmt.Sprintf("%s：眠っているようです（最後に動いていたのは %s）。", o.Label, v.clock(seen)))
	}
	holder, until := "", time.Time{}
	if s := l.Spec; s.HolderIdentity != nil && s.RenewTime != nil && s.LeaseDurationSeconds != nil {
		until = s.RenewTime.Add(time.Duration(*s.LeaseDurationSeconds) * time.Second)
		if until.After(now) { // 期限の切れた持ち分は、だれも持っていないのと同じ
			holder = *s.HolderIdentity
		}
	}
	text, known := o.Holders[holder]
	if !known {
		text = holder + " が使っています（{until} まで）"
	}
	// 眠っていてだれも持っていないのは、ふつうの状態なので書かない
	if (holder != "" || awake) && text != "" {
		out = append(out, "• "+strings.ReplaceAll(text, "{until}", v.clock(until)))
	}
	for _, f := range o.Facts {
		out = append(out, "• "+f)
	}
	return strings.Join(out, "\n")
}

// --- workflows ---

type workflowOptions struct {
	Label, Namespace, Selector string
	Limit                      int
}

func (v *viewer) workflows(ctx context.Context, o workflowOptions) string {
	l, err := v.dyn.Resource(workflowsGVR).Namespace(o.Namespace).List(ctx, metav1.ListOptions{LabelSelector: o.Selector})
	if err != nil {
		return fmt.Sprintf("%s：読めませんでした（%v）", o.Label, err)
	}
	if len(l.Items) == 0 {
		return o.Label + "：残っている結果はありません。"
	}
	sort.Slice(l.Items, func(i, j int) bool {
		return l.Items[i].GetCreationTimestamp().After(l.Items[j].GetCreationTimestamp().Time)
	})
	var out []string
	for i, w := range l.Items {
		if i == o.Limit {
			break
		}
		phase, _, _ := unstructured.NestedString(w.Object, "status", "phase")
		message, _, _ := unstructured.NestedString(w.Object, "status", "message")
		started, _, _ := unstructured.NestedString(w.Object, "status", "startedAt")
		finished, _, _ := unstructured.NestedString(w.Object, "status", "finishedAt")
		start, err := time.Parse(time.RFC3339, started)
		if err != nil {
			start = w.GetCreationTimestamp().Time
		}
		text := map[string]string{"Succeeded": "合格", "Failed": "不合格", "Error": "エラー", "Running": "実行中", "Pending": "待っています"}[phase]
		if text == "" {
			text = orUnknown(phase)
		}
		if i == 0 {
			out = append(out, fmt.Sprintf("%s：最新は%sです。", o.Label, text))
		}
		line := fmt.Sprintf("• %s：%s", start.In(v.loc).Format("1/2 15:04"), text)
		if end, err := time.Parse(time.RFC3339, finished); err == nil {
			line += "（" + span(end.Sub(start)) + "）"
		}
		if message != "" && phase != "Succeeded" {
			line += "。" + message
		}
		out = append(out, line)
	}
	return strings.Join(out, "\n")
}
