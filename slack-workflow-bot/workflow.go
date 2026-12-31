package main

import (
	"context"
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"

	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/runtime/schema"
	"k8s.io/client-go/dynamic"
)

var workflowGVR = schema.GroupVersionResource{Group: "argoproj.io", Version: "v1alpha1", Resource: "workflows"}

// Result は終わった Workflow の結果
type Result struct {
	Phase   string
	Message string
	// Text は、Workflow が人に返す文（messageOutputs）。無ければ空
	Text string
}

// Succeeded は Workflow が成功したかを返す
func (r Result) Succeeded() bool { return r.Phase == "Succeeded" }

// Submitter は Workflow を出して、終わるまで待つ
type Submitter interface {
	Submit(ctx context.Context, cmd Command) (string, error)
	Wait(ctx context.Context, name string) (Result, error)
}

// NewWorkflow は、WorkflowTemplate を名指しするだけの Workflow を組み立てる。
// spec は workflowTemplateRef.name だけにする（引数・テンプレート・ServiceAccount などは持たない）。
// クラスタの ValidatingAdmissionPolicy も、bot が作る Workflow をこの形に限る。
func NewWorkflow(namespace string, cmd Command) *unstructured.Unstructured {
	return &unstructured.Unstructured{Object: map[string]any{
		"apiVersion": "argoproj.io/v1alpha1",
		"kind":       "Workflow",
		"metadata": map[string]any{
			"generateName": cmd.WorkflowTemplate + "-slack-",
			"namespace":    namespace,
			"labels": map[string]any{
				"app.kubernetes.io/managed-by": "slack-workflow-bot",
			},
		},
		"spec": map[string]any{
			"workflowTemplateRef": map[string]any{
				"name": cmd.WorkflowTemplate,
			},
		},
	}}
}

// messageOutputs は、Workflow の全体の出力（outputs.parameters の globalName）のうち、名前が message で始まるものを
// 名前の順に並べて 1 つの文にする。WorkflowTemplate が、人に返す文を自分で決めるための約束。
func messageOutputs(wf *unstructured.Unstructured) string {
	params, _, _ := unstructured.NestedSlice(wf.Object, "status", "outputs", "parameters")
	texts := map[string]string{}
	for _, p := range params {
		m, ok := p.(map[string]any)
		if !ok {
			continue
		}
		name, _ := m["name"].(string)
		value, _ := m["value"].(string)
		if value = strings.TrimSpace(value); strings.HasPrefix(name, "message") && value != "" {
			texts[name] = value
		}
	}
	lines := make([]string, 0, len(texts))
	for _, name := range slices.Sorted(maps.Keys(texts)) {
		lines = append(lines, texts[name])
	}
	return strings.Join(lines, "\n")
}

// KubeSubmitter は Kubernetes の API で Workflow を作り、状態を読む
type KubeSubmitter struct {
	Client    dynamic.Interface
	Namespace string
	Interval  time.Duration
}

func (s *KubeSubmitter) Submit(ctx context.Context, cmd Command) (string, error) {
	created, err := s.Client.Resource(workflowGVR).Namespace(s.Namespace).Create(ctx, NewWorkflow(s.Namespace, cmd), metav1.CreateOptions{})
	if err != nil {
		return "", fmt.Errorf("Workflow を作れない: %w", err)
	}
	return created.GetName(), nil
}

// Wait は Workflow の phase が Succeeded・Failed・Error になるまで、Interval ごとに読む。
// ctx の期限が来たら、そのときの phase と ctx のエラーを返す。
func (s *KubeSubmitter) Wait(ctx context.Context, name string) (Result, error) {
	interval := s.Interval
	if interval <= 0 {
		interval = 5 * time.Second
	}
	var last Result
	for {
		wf, err := s.Client.Resource(workflowGVR).Namespace(s.Namespace).Get(ctx, name, metav1.GetOptions{})
		if err == nil {
			phase, _, _ := unstructured.NestedString(wf.Object, "status", "phase")
			message, _, _ := unstructured.NestedString(wf.Object, "status", "message")
			last = Result{Phase: phase, Message: message, Text: messageOutputs(wf)}
			switch phase {
			case "Succeeded", "Failed", "Error":
				return last, nil
			}
		}
		select {
		case <-ctx.Done():
			return last, ctx.Err()
		case <-time.After(interval):
		}
	}
}
