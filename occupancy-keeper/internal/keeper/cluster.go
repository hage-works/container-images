package keeper

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"sort"
	"strings"
	"sync"
	"time"

	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/apimachinery/pkg/types"
	"k8s.io/client-go/dynamic"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"
)

// Config は、係が見るものと書く先。家ごとの名前は、どれも使う側が引数で渡す。
type Config struct {
	// Namespace・Queue・Group は、見るキューの名前空間・キューの名前・グループ ID。
	Namespace, Queue, Group string
	// APIGroup は、占有のキューの CRD の API グループ（版は v1alpha1）。
	APIGroup string
	// LeaseNamespace・LeaseName は、常駐が読む Lease。
	LeaseNamespace, LeaseName string
	// Names は、Lease の注記の名前。
	Names Names
	// StayAnnotation は、要求の「終わっても眠らせない」の注記の名前（値が [StayValue] なら眠らせる頼みを出さず、
	// [LingerValue] なら Linger の長さだけ遅らせる）。
	StayAnnotation string
	// Linger は、注記が [LingerValue] の占有が終わってから、眠らせる頼みを出すまでの長さ。
	Linger time.Duration
	// WakeLabel は、起こすために作った Workflow に付けるラベルの名前（値はグループ ID）。最後に起こした時刻を、これで読む。
	WakeLabel string
	// WakeTemplateNamespace・WakeTemplateName は、起こすときに名指しする Argo Workflows の WorkflowTemplate。
	WakeTemplateNamespace, WakeTemplateName string
	// ClassFields は、占有者の種類（spec.holder.kind）ごとに、クラスの語を読む JSON Pointer（RFC 6901、spec.holder から）。
	// 種類が無ければ /class/name を読む。
	ClassFields map[string]string
}

// DefaultClassField は、占有者の種類が ClassFields に無いときに読むクラスの語。
const DefaultClassField = "/class/name"

// Clients は、係が使う API の窓口。
type Clients struct {
	Kube    kubernetes.Interface
	Dynamic dynamic.Interface
	// Clock は、最後に受け取った応答の Date ヘッダーの時刻（[WrapDate] で作る）。Lease を読んだ直後に読む。
	Clock *DateClock
}

// DateClock は、API サーバーの応答の Date ヘッダーを覚える。常駐が書く生存の印と同じ時計（API サーバーの時刻）で比べるため。
type DateClock struct {
	mu   sync.Mutex
	last time.Time
}

// Now は、最後の応答の時刻を返す（まだ無ければ、この機械の時刻）。
func (c *DateClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.last.IsZero() {
		return time.Now()
	}
	return c.last
}

type dateTripper struct {
	next  http.RoundTripper
	clock *DateClock
}

func (d dateTripper) RoundTrip(r *http.Request) (*http.Response, error) {
	resp, err := d.next.RoundTrip(r)
	if err == nil {
		if t, perr := http.ParseTime(resp.Header.Get("Date")); perr == nil {
			d.clock.mu.Lock()
			d.clock.last = t
			d.clock.mu.Unlock()
		}
	}
	return resp, err
}

// WrapDate は、rest.Config に Date ヘッダーを覚える仕掛けを付け、その時計を返す。
func WrapDate(cfg *rest.Config) *DateClock {
	clock := &DateClock{}
	prev := cfg.WrapTransport
	cfg.WrapTransport = func(rt http.RoundTripper) http.RoundTripper {
		if prev != nil {
			rt = prev(rt)
		}
		return dateTripper{next: rt, clock: clock}
	}
	return clock
}

func (c Config) occupancies() schema.GroupVersionResource {
	return schema.GroupVersionResource{Group: c.APIGroup, Version: "v1alpha1", Resource: "occupancies"}
}

func (c Config) pauses() schema.GroupVersionResource {
	return schema.GroupVersionResource{Group: c.APIGroup, Version: "v1alpha1", Resource: "occupancygrouppauses"}
}

var workflows = schema.GroupVersionResource{Group: "argoproj.io", Version: "v1alpha1", Resource: "workflows"}

// Result は、1 回の周回でしたこと。
type Result struct {
	Plan Plan
	// Written は Lease の注記を書いたか。Conflicted は、書き込みが 409 で断られ、次の周回で読み直すか。
	Written, Conflicted bool
	// WokeBy は、起こすために作った Workflow の名前（作らなければ空）。
	WokeBy string
	// Paused・Resumed は、止める印を作った・消したか。
	Paused, Resumed bool
}

// Round は、読む→決める→書くを 1 回流す。
func Round(ctx context.Context, cl Clients, c Config) (Result, error) {
	var r Result
	msgs, err := c.readMessages(ctx, cl)
	if err != nil {
		return r, err
	}
	lease, err := cl.Kube.CoordinationV1().Leases(c.LeaseNamespace).Get(ctx, c.LeaseName, metav1.GetOptions{})
	if err != nil {
		return r, fmt.Errorf("Lease %s/%s が読めない：%w", c.LeaseNamespace, c.LeaseName, err)
	}
	now := cl.Clock.Now()
	paused := true
	if _, err := cl.Dynamic.Resource(c.pauses()).Namespace(c.Namespace).Get(ctx, c.Group, metav1.GetOptions{}); apierrors.IsNotFound(err) {
		paused = false
	} else if err != nil {
		return r, fmt.Errorf("止める印が読めない：%w", err)
	}
	lastWake, err := c.lastWake(ctx, cl)
	if err != nil {
		return r, err
	}
	annotations := lease.Annotations
	if annotations == nil {
		annotations = map[string]string{}
	}
	r.Plan = Decide(Observed{Now: now, Messages: msgs, Lease: annotations, Paused: paused, LastWakeAt: lastWake, Linger: c.Linger}, c.Names)

	if len(r.Plan.Annotations) > 0 {
		patch := map[string]any{"metadata": map[string]any{
			"resourceVersion": lease.ResourceVersion,
			"annotations":     r.Plan.Annotations,
		}}
		body, _ := json.Marshal(patch)
		_, err := cl.Kube.CoordinationV1().Leases(c.LeaseNamespace).Patch(ctx, c.LeaseName, types.MergePatchType, body, metav1.PatchOptions{})
		switch {
		case apierrors.IsConflict(err):
			// 常駐が間で書いた。今の状態から決め直すので、このまま次の周回で読み直す。
			r.Conflicted = true
			return r, nil
		case err != nil:
			return r, fmt.Errorf("Lease の注記が書けない：%w", err)
		}
		r.Written = true
	}
	if r.Plan.Pause != nil {
		if *r.Plan.Pause {
			if err := c.pause(ctx, cl); err != nil {
				return r, err
			}
			r.Paused = true
		} else {
			err := cl.Dynamic.Resource(c.pauses()).Namespace(c.Namespace).Delete(ctx, c.Group, metav1.DeleteOptions{})
			if err != nil && !apierrors.IsNotFound(err) {
				return r, fmt.Errorf("止める印が消せない：%w", err)
			}
			r.Resumed = true
		}
	}
	if r.Plan.Wake {
		name, err := c.wake(ctx, cl)
		if err != nil {
			return r, err
		}
		r.WokeBy = name
	}
	return r, nil
}

func (c Config) readMessages(ctx context.Context, cl Clients) ([]Message, error) {
	list, err := cl.Dynamic.Resource(c.occupancies()).Namespace(c.Namespace).List(ctx, metav1.ListOptions{})
	if err != nil {
		return nil, fmt.Errorf("要求が読めない：%w", err)
	}
	var out []Message
	for _, o := range list.Items {
		spec, _ := o.Object["spec"].(map[string]any)
		if spec["queue"] != c.Queue || spec["messageGroupId"] != c.Group {
			continue
		}
		holder, _ := spec["holder"].(map[string]any)
		kind, _ := holder["kind"].(string)
		field := DefaultClassField
		if f, ok := c.ClassFields[kind]; ok {
			field = f
		}
		class, _ := Pointer(holder, field).(string)
		purpose, _, _ := unstructured.NestedString(o.Object, "spec", "purpose", "kind")
		state, _, _ := unstructured.NestedString(o.Object, "status", "state")
		if state == "" {
			state = string(Queued)
		}
		visible, _, _ := unstructured.NestedString(o.Object, "status", "visibleAt")
		ended, _, _ := unstructured.NestedString(o.Object, "status", "endedAt")
		out = append(out, Message{
			UID:         string(o.GetUID()),
			HolderKind:  kind,
			HolderClass: class,
			Purpose:     purpose,
			State:       State(state),
			VisibleAt:   parseTime(visible),
			EndedAt:     parseTime(ended),
			OnEnd:       o.GetAnnotations()[c.StayAnnotation],
		})
	}
	return out, nil
}

func parseTime(s string) time.Time {
	t, err := time.Parse(time.RFC3339, s)
	if err != nil {
		return time.Time{}
	}
	return t
}

// lastWake は、起こすために作った Workflow のうち、いちばん新しい作られた時刻（無ければ零値）。
// 覚えておくのではなく API から読むので、係が立ち上がり直しても起こし直しの間隔が保たれる。
func (c Config) lastWake(ctx context.Context, cl Clients) (time.Time, error) {
	list, err := cl.Dynamic.Resource(workflows).Namespace(c.WakeTemplateNamespace).List(ctx, metav1.ListOptions{
		LabelSelector: c.WakeLabel + "=" + c.Group,
	})
	if err != nil {
		return time.Time{}, fmt.Errorf("起こした Workflow が読めない：%w", err)
	}
	var times []time.Time
	for _, w := range list.Items {
		times = append(times, w.GetCreationTimestamp().Time)
	}
	if len(times) == 0 {
		return time.Time{}, nil
	}
	sort.Slice(times, func(i, j int) bool { return times[i].After(times[j]) })
	return times[0], nil
}

func (c Config) wake(ctx context.Context, cl Clients) (string, error) {
	w := &unstructured.Unstructured{Object: map[string]any{
		"apiVersion": "argoproj.io/v1alpha1",
		"kind":       "Workflow",
		"metadata": map[string]any{
			"generateName": c.WakeTemplateName + "-",
			"namespace":    c.WakeTemplateNamespace,
			"labels":       map[string]any{c.WakeLabel: c.Group},
		},
		"spec": map[string]any{"workflowTemplateRef": map[string]any{"name": c.WakeTemplateName}},
	}}
	got, err := cl.Dynamic.Resource(workflows).Namespace(c.WakeTemplateNamespace).Create(ctx, w, metav1.CreateOptions{})
	if err != nil {
		return "", fmt.Errorf("起こす Workflow が作れない：%w", err)
	}
	return got.GetName(), nil
}

func (c Config) pause(ctx context.Context, cl Clients) error {
	p := &unstructured.Unstructured{Object: map[string]any{
		"apiVersion": c.APIGroup + "/v1alpha1",
		"kind":       "OccupancyGroupPause",
		"metadata":   map[string]any{"name": c.Group, "namespace": c.Namespace},
		"spec":       map[string]any{"interruptInFlight": true, "reason": "recovery"},
	}}
	_, err := cl.Dynamic.Resource(c.pauses()).Namespace(c.Namespace).Create(ctx, p, metav1.CreateOptions{})
	if err != nil && !apierrors.IsAlreadyExists(err) {
		return fmt.Errorf("止める印が作れない：%w", err)
	}
	return nil
}

// Pointer は、JSON Pointer（RFC 6901）で値を読む。無ければ nil。
func Pointer(v any, p string) any {
	if p == "" {
		return v
	}
	if !strings.HasPrefix(p, "/") {
		return nil
	}
	for _, tok := range strings.Split(p[1:], "/") {
		tok = strings.ReplaceAll(strings.ReplaceAll(tok, "~1", "/"), "~0", "~")
		m, ok := v.(map[string]any)
		if !ok {
			return nil
		}
		v, ok = m[tok]
		if !ok {
			return nil
		}
	}
	return v
}
