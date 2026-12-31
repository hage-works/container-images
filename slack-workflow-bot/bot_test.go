package main

import (
	"context"
	"errors"
	"io"
	"log/slog"
	"strings"
	"sync"
	"testing"
	"time"

	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/apis/meta/v1/unstructured"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/runtime/schema"
	dynfake "k8s.io/client-go/dynamic/fake"
	k8stesting "k8s.io/client-go/testing"
)

const testConfig = `
allowedUsers: [U_OWNER]
allowedChannels: [C_BOT]
namespace: jobs
waitTimeout: 2s
commands:
  - command: /start
    target: web
    workflowTemplate: start-web
    description: web を動かす
  - command: /stop
    target: web
    workflowTemplate: stop-web
    description: web を止める
  - command: /stop
    option: --force
    target: web
    workflowTemplate: stop-web-force
    description: web をすぐ止める
`

func mustConfig(t *testing.T) *Config {
	t.Helper()
	c, err := ParseConfig([]byte(testConfig))
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func TestParseConfigRejects(t *testing.T) {
	const head = "namespace: v\nallowedUsers: [U]\n"
	const cmd = "commands: [{command: /a, target: x, workflowTemplate: t}]\n"
	if _, err := ParseConfig([]byte(head + cmd)); err != nil {
		t.Fatalf("正しい設定が誤りになった: %v", err)
	}
	cases := map[string]string{
		"許す人がいない":          "namespace: v\nallowedUsers: []\n" + cmd,
		"名前空間がない":          "allowedUsers: [U]\n" + cmd,
		"合図がない":            head,
		"スラッシュがない":         head + "commands: [{command: a, target: x, workflowTemplate: t}]\n",
		"対象がない":            head + "commands: [{command: /a, workflowTemplate: t}]\n",
		"テンプレートがない":        head + "commands: [{command: /a, target: x}]\n",
		"オプションの形が違う":       head + "commands: [{command: /a, option: force, target: x, workflowTemplate: t}]\n",
		"help は使い方に使う":     head + "commands: [{command: /a, target: help, workflowTemplate: t}]\n",
		"対象に空白":            head + "commands: [{command: /a, target: x y, workflowTemplate: t}]\n",
		"重なり":              head + "commands: [{command: /a, target: x, workflowTemplate: t}, {command: /A, target: X, workflowTemplate: u}]\n",
		"知らない項目":           head + cmd + "unknown: 1\n",
		"印がスラッシュ":          head + cmd + "messagePrefix: /\n",
		"印に空白":             head + cmd + "messagePrefix: \"! \"\n",
		"メンションの形が違う":       head + cmd + "messagePrefix: \"<@U|bot>\"\n",
		"スラッシュもメッセージも使えない": head + cmd + "slashDisabled: true\n",
		"合図の人が全体にいない":      head + "commands: [{command: /a, target: x, workflowTemplate: t, allowedUsers: [V]}]\n",
		"送信元の文が空":          head + cmd + "messageTrailers: [\" \"]\n",
		"待つ時間が読めない":        head + cmd + "waitTimeout: soon\n",
		"待つ時間が長すぎる":        head + cmd + "waitTimeout: 30m\n",
	}
	for name, y := range cases {
		if _, err := ParseConfig([]byte(y)); err == nil {
			t.Errorf("%s: 誤りにならなかった", name)
		}
	}
}

func TestParse(t *testing.T) {
	c := mustConfig(t)
	cases := []struct{ text, template string }{
		{"/start web", "start-web"},
		{"start web", "start-web"},
		{" /START  Web ", "start-web"},
		{"/stop web", "stop-web"},
		{"/stop --force web", "stop-web-force"},
		{"/stop web --force", "stop-web-force"},
		{"/stop —force web", "stop-web-force"}, // macOS が -- を変えたもの
		{"/stop –force web", "stop-web-force"},
		{"/stop --froce web", ""},
		{"/stop --force --now web", ""},
		{"/stop -- web", ""},
		{"/stop web now", ""},
		{"/stop --force", ""},
		{"/start --force web", ""},
		{"/stop db", ""},
	}
	for _, tc := range cases {
		inv, ok := parse(tc.text)
		cmd, found := c.find(inv)
		if got := cmd.WorkflowTemplate; (ok && found) != (tc.template != "") || (ok && got != tc.template) {
			t.Errorf("%q: %q を期待したが %q（ok=%v found=%v）", tc.text, tc.template, got, ok, found)
		}
	}
	for _, text := range []string{"/stop", "/stop help", "/stop --help"} {
		if inv, ok := parse(text); !ok || !inv.help {
			t.Errorf("%q: 使い方になっていない", text)
		}
	}
}

func TestAuthorized(t *testing.T) {
	c := mustConfig(t)
	cases := []struct {
		req  Request
		want bool
	}{
		{Request{Source: SourceSlash, User: "U_OWNER", Channel: "C_ANY"}, true},
		{Request{Source: SourceSlash, User: "U_OTHER", Channel: "C_BOT"}, false},
		{Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT"}, true},
		{Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_ANY"}, false},
		{Request{Source: SourceMessage, User: "U_OTHER", Channel: "C_BOT"}, false},
	}
	for _, tc := range cases {
		if got := c.Authorized(tc.req); got != tc.want {
			t.Errorf("%+v: %v を期待したが %v", tc.req, tc.want, got)
		}
	}
}

func TestNewWorkflowOnlyNamesTheTemplate(t *testing.T) {
	wf := NewWorkflow("jobs", Command{Command: "/start", Target: "web", WorkflowTemplate: "start-web"})
	spec, _, _ := unstructured.NestedMap(wf.Object, "spec")
	if len(spec) != 1 {
		t.Fatalf("spec は workflowTemplateRef だけのはず: %v", spec)
	}
	ref, _, _ := unstructured.NestedMap(wf.Object, "spec", "workflowTemplateRef")
	if len(ref) != 1 || ref["name"] != "start-web" {
		t.Fatalf("workflowTemplateRef は name だけのはず: %v", ref)
	}
	if wf.GetNamespace() != "jobs" || !strings.HasPrefix(wf.GetGenerateName(), "start-web-") {
		t.Fatalf("名前空間か名前が違う: %s %s", wf.GetNamespace(), wf.GetGenerateName())
	}
}

// --- Bot.Handle を、Slack と Kubernetes の代わりの部品で確かめる ---

type fakeReplier struct {
	mu    sync.Mutex
	texts []string
}

func (f *fakeReplier) Reply(_ context.Context, text string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.texts = append(f.texts, text)
	return nil
}

type fakeSubmitter struct {
	submitted []Command
	result    Result
	submitErr error
	waitErr   error
}

func (f *fakeSubmitter) Submit(_ context.Context, cmd Command) (string, error) {
	f.submitted = append(f.submitted, cmd)
	if f.submitErr != nil {
		return "", f.submitErr
	}
	return cmd.WorkflowTemplate + "-slack-abcde", nil
}

func (f *fakeSubmitter) Wait(_ context.Context, _ string) (Result, error) {
	return f.result, f.waitErr
}

func newBot(t *testing.T, sub Submitter) *Bot {
	return &Bot{Config: mustConfig(t), Submitter: sub, Log: slog.New(slog.NewTextHandler(io.Discard, nil))}
}

func TestHandleWakeSucceeds(t *testing.T) {
	sub := &fakeSubmitter{result: Result{Phase: "Succeeded"}}
	r := &fakeReplier{}
	newBot(t, sub).Handle(context.Background(), Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "start web"}, r)
	if len(sub.submitted) != 1 || sub.submitted[0].WorkflowTemplate != "start-web" {
		t.Fatalf("start-web を 1 回出すはず: %+v", sub.submitted)
	}
	if len(r.texts) != 2 || !strings.Contains(r.texts[0], "受け付けました") || !strings.Contains(r.texts[1], "成功") {
		t.Fatalf("受けた返事と成功の返事の 2 つのはず: %q", r.texts)
	}
}

func TestHandleIgnoresStrangers(t *testing.T) {
	sub := &fakeSubmitter{}
	r := &fakeReplier{}
	b := newBot(t, sub)
	// 許していない人のメッセージ、許していないチャンネル、この bot あてでないメッセージ：何も出さず、返事もしない
	for _, req := range []Request{
		{Source: SourceMessage, User: "U_OTHER", Channel: "C_BOT", Text: "start web"},
		{Source: SourceMessage, User: "U_OWNER", Channel: "C_ANY", Text: "start web"},
		{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "今日は寒い"},
		{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "おはよう start web"},
	} {
		b.Handle(context.Background(), req, r)
	}
	if len(sub.submitted) != 0 || len(r.texts) != 0 {
		t.Fatalf("何もしないはず: %+v %q", sub.submitted, r.texts)
	}
	// 許していない人のスラッシュコマンド：出さず、断りだけを返す（本人にだけ見える返事）
	b.Handle(context.Background(), Request{Source: SourceSlash, User: "U_OTHER", Text: "/start web"}, r)
	if len(sub.submitted) != 0 || len(r.texts) != 1 || !strings.Contains(r.texts[0], "受け付けていません") {
		t.Fatalf("断りだけのはず: %+v %q", sub.submitted, r.texts)
	}
}

func TestHandleHelpAndUnknown(t *testing.T) {
	sub := &fakeSubmitter{}
	r := &fakeReplier{}
	b := newBot(t, sub)
	b.Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/start"}, r)
	b.Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/start db"}, r)
	if len(sub.submitted) != 0 {
		t.Fatalf("何も出さないはず: %+v", sub.submitted)
	}
	if len(r.texts) != 2 || !strings.Contains(r.texts[0], "`/stop --force web`：web をすぐ止める") || !strings.Contains(r.texts[1], "「/start db」という合図はありません") {
		t.Fatalf("一覧と、知らない合図の返事のはず: %q", r.texts)
	}
}

func TestHandleReportsFailureAndTimeout(t *testing.T) {
	r := &fakeReplier{}
	newBot(t, &fakeSubmitter{submitErr: errors.New("forbidden")}).Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/start web"}, r)
	newBot(t, &fakeSubmitter{result: Result{Phase: "Failed", Message: "child failed"}}).Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/start web"}, r)
	newBot(t, &fakeSubmitter{result: Result{Phase: "Running"}, waitErr: context.DeadlineExceeded}).Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/start web"}, r)
	want := []string{"出せませんでした", "受け付けました", "Failed で終わりました。child failed", "受け付けました", "終わっていません（状態 Running）"}
	if len(r.texts) != len(want) {
		t.Fatalf("返事の数が違う: %q", r.texts)
	}
	for i, w := range want {
		if !strings.Contains(r.texts[i], w) {
			t.Errorf("%d 番目の返事に %q がない: %q", i, w, r.texts[i])
		}
	}
}

// --- KubeSubmitter を、client-go の偽の dynamic client で確かめる ---

func newFakeDynamic(objects ...runtime.Object) *dynfake.FakeDynamicClient {
	c := dynfake.NewSimpleDynamicClientWithCustomListKinds(runtime.NewScheme(), map[schema.GroupVersionResource]string{workflowGVR: "WorkflowList"}, objects...)
	// 偽の client は generateName から名前を作らないので、作るときに名前を付ける
	c.PrependReactor("create", "workflows", func(a k8stesting.Action) (bool, runtime.Object, error) {
		u := a.(k8stesting.CreateAction).GetObject().(*unstructured.Unstructured)
		if u.GetName() == "" {
			u.SetName(u.GetGenerateName() + "abcde")
		}
		return false, nil, nil
	})
	return c
}

func TestKubeSubmitterSubmitAndWait(t *testing.T) {
	c := newFakeDynamic()
	s := &KubeSubmitter{Client: c, Namespace: "jobs", Interval: 10 * time.Millisecond}
	name, err := s.Submit(context.Background(), Command{Command: "/start", Target: "web", WorkflowTemplate: "start-web"})
	if err != nil || name != "start-web-slack-abcde" {
		t.Fatalf("作れるはず: %q %v", name, err)
	}
	// コントローラーの代わりに、少し後で phase を Succeeded にする
	go func() {
		time.Sleep(50 * time.Millisecond)
		wf, _ := c.Resource(workflowGVR).Namespace("jobs").Get(context.Background(), name, metav1.GetOptions{})
		_ = unstructured.SetNestedField(wf.Object, "Succeeded", "status", "phase")
		_, _ = c.Resource(workflowGVR).Namespace("jobs").Update(context.Background(), wf, metav1.UpdateOptions{})
	}()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	res, err := s.Wait(ctx, name)
	if err != nil || !res.Succeeded() {
		t.Fatalf("成功を読むはず: %+v %v", res, err)
	}
}

func TestKubeSubmitterWaitTimesOut(t *testing.T) {
	running := NewWorkflow("jobs", Command{Command: "/start", Target: "web", WorkflowTemplate: "start-web"})
	running.SetName("start-web-slack-xyz")
	_ = unstructured.SetNestedField(running.Object, "Running", "status", "phase")
	s := &KubeSubmitter{Client: newFakeDynamic(running), Namespace: "jobs", Interval: 10 * time.Millisecond}
	ctx, cancel := context.WithTimeout(context.Background(), 100*time.Millisecond)
	defer cancel()
	res, err := s.Wait(ctx, "start-web-slack-xyz")
	if !errors.Is(err, context.DeadlineExceeded) || res.Phase != "Running" {
		t.Fatalf("期限切れと Running を返すはず: %+v %v", res, err)
	}
}

func TestHandleRepliesWithTheWorkflowsOwnText(t *testing.T) {
	r := &fakeReplier{}
	newBot(t, &fakeSubmitter{result: Result{Phase: "Succeeded", Text: "使用中なので止めませんでした"}}).Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/stop web"}, r)
	if len(r.texts) != 2 || r.texts[1] != "使用中なので止めませんでした" {
		t.Fatalf("Workflow の文をそのまま返すはず: %q", r.texts)
	}
}

func TestMessageOutputs(t *testing.T) {
	wf := NewWorkflow("jobs", Command{Command: "/start", Target: "web", WorkflowTemplate: "start-web"})
	if got := messageOutputs(wf); got != "" {
		t.Fatalf("出力が無いのに %q", got)
	}
	_ = unstructured.SetNestedSlice(wf.Object, []any{
		map[string]any{"name": "message-2", "value": "動きました\n"},
		map[string]any{"name": "other", "value": "x"},
		map[string]any{"name": "message-1", "value": "起こしました"},
		map[string]any{"name": "message-3", "value": " "},
	}, "status", "outputs", "parameters")
	if got := messageOutputs(wf); got != "起こしました\n動きました" {
		t.Fatalf("%q", got)
	}
}

func prefixedBot(t *testing.T, prefix string, sub Submitter) *Bot {
	t.Helper()
	y := strings.Replace(testConfig, "    description: web をすぐ止める\n", "    description: web をすぐ止める\n    allowedUsers: [U_OWNER]\n", 1)
	y = strings.Replace(y, "allowedUsers: [U_OWNER]", "allowedUsers: [U_OWNER, U_AGENT]", 1)
	c, err := ParseConfig([]byte("messagePrefix: \"" + prefix + "\"\nmessageTrailers: [\"*Sent using* Example\", \"*使用して送信されました* Claude\"]\n" + y))
	if err != nil {
		t.Fatal(err)
	}
	return &Bot{Config: c, Submitter: sub, Log: slog.New(slog.NewTextHandler(io.Discard, nil))}
}

func TestHandleMessagePrefix(t *testing.T) {
	cases := []struct {
		prefix, text, template string
		old                    bool // 古い書き方として、新しい書き方を返す
	}{
		{"!", "!start web", "start-web", false},
		{"!", "!start web\n*Sent using* Example", "start-web", false}, // 後ろに足された送信元の文は読まない
		{"!", "！ｓｔａｒｔ　ｗｅｂ", "start-web", false},
		{"!", "! start web", "start-web", false},
		{"!", "!/start web", "start-web", false},
		{"!", "start web", "", true},
		{"!", "/start web", "", true},
		{"!", "おはよう\n!start web", "", false},
		{"!", "!すごい", "", false},
		{"!", "!", "", false},
		{"<@U_BOT>", "<@U_BOT> start web\n*Sent using* Example", "start-web", false},
		// 実際に届いた文。Slack の画面では 2 行でも、イベントでは改行でない空白でつながっていた
		{"<@U_BOT>", "<@U_BOT> start web *使用して送信されました* Claude", "start-web", false},
		{"<@U_BOT>", "<@U_BOT> start web\n*使用して送信されました* Claude", "start-web", false},
		{"<@U_BOT>", "<@U_BOT|bot> start web\u00a0\u2028*使用して送信されました*\u00a0Claude", "start-web", false},
		{"<@U_BOT>", "<@U_BOT|bot> start web", "start-web", false},
		{"<@U_BOT>", "<@U_BOT>start web", "start-web", false},
		{"<@U_BOT>", "<@U_OTHER> start web", "", false},
		{"<@U_BOT>", "<@U_BOT2> start web", "", false},
		{"<@U_BOT>", "start web", "", true},
		{"<@U_BOT>", "見て <@U_BOT> start web", "", false},
		{"", "start web\n*Sent using* Example", "start-web", false},
	}
	for _, tc := range cases {
		sub, r := &fakeSubmitter{result: Result{Phase: "Succeeded"}}, &fakeReplier{}
		prefixedBot(t, tc.prefix, sub).Handle(context.Background(), Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: tc.text}, r)
		got := ""
		if len(sub.submitted) > 0 {
			got = sub.submitted[0].WorkflowTemplate
		}
		if hinted := len(r.texts) == 1 && strings.Contains(r.texts[0], "古い書き方"); got != tc.template || (tc.template == "" && len(r.texts) != 0 && !hinted) || hinted != tc.old {
			t.Errorf("印 %q の %q: %q を期待したが %q（返事 %q）", tc.prefix, tc.text, tc.template, got, r.texts)
		}
	}
}

// 古い書き方（スラッシュコマンドと、印のない文）では何も動かさず、新しい書き方を返す
func TestHandleOldStyles(t *testing.T) {
	const newForm = "<@U_BOT> `stop web` と打ってください"
	cases := []struct {
		name string
		req  Request
		want string // 空なら返事もしない
	}{
		{"スラッシュ", Request{Source: SourceSlash, User: "U_OWNER", Text: "/stop web"}, newForm},
		{"スラッシュの --force", Request{Source: SourceSlash, User: "U_OWNER", Text: "/stop --force web"}, "`stop --force web` と打ってください"},
		{"スラッシュの書き間違い", Request{Source: SourceSlash, User: "U_OWNER", Text: "/stop db"}, "スラッシュコマンドは、古い書き方"},
		{"許していない人のスラッシュ", Request{Source: SourceSlash, User: "U_OTHER", Text: "/stop web"}, "受け付けていません"},
		{"印のない文", Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "stop web"}, newForm},
		{"印のない文と送信元の行", Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "stop web\n*Sent using* Example"}, newForm},
		{"スラッシュを本文に書いた文", Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "/stop web"}, newForm},
		{"許していない人の印のない文", Request{Source: SourceMessage, User: "U_OTHER", Channel: "C_BOT", Text: "stop web"}, ""},
		{"許していないチャンネル", Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_ANY", Text: "stop web"}, ""},
		{"合図の言葉で始まる会話", Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "stop web したい"}, ""},
		{"合図の言葉だけ", Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "stop"}, ""},
	}
	for _, tc := range cases {
		sub, r := &fakeSubmitter{}, &fakeReplier{}
		b := prefixedBot(t, "<@U_BOT>", sub)
		b.Config.SlashDisabled = true
		b.Handle(context.Background(), tc.req, r)
		if len(sub.submitted) != 0 {
			t.Errorf("%s: 動かした: %+v", tc.name, sub.submitted)
		}
		if tc.want == "" && len(r.texts) != 0 || tc.want != "" && (len(r.texts) != 1 || !strings.Contains(r.texts[0], tc.want)) {
			t.Errorf("%s: %q を期待したが %q", tc.name, tc.want, r.texts)
		}
	}
}

func TestHandleHelpListsMentionForms(t *testing.T) {
	r := &fakeReplier{}
	b := prefixedBot(t, "<@U_BOT>", &fakeSubmitter{})
	b.Config.SlashDisabled = true
	b.Handle(context.Background(), Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: "<@U_BOT> help"}, r)
	want := "使える合図：\n• <@U_BOT> `start web`：web を動かす\n• <@U_BOT> `stop web`：web を止める\n• <@U_BOT> `stop --force web`：web をすぐ止める\n• <@U_BOT> `help`：この一覧を出す"
	if len(r.texts) != 1 || r.texts[0] != want {
		t.Fatalf("今の書き方だけの一覧のはず: %q", r.texts)
	}
}

// 合図ごとの allowedUsers：全体では許した人でも、その合図は断る
func TestHandleCommandAllowedUsers(t *testing.T) {
	send := func(user, text string) (*fakeSubmitter, *fakeReplier) {
		sub, r := &fakeSubmitter{result: Result{Phase: "Succeeded"}}, &fakeReplier{}
		prefixedBot(t, "<@U_BOT>", sub).Handle(context.Background(), Request{Source: SourceMessage, User: user, Channel: "C_BOT", Text: text}, r)
		return sub, r
	}
	if sub, r := send("U_AGENT", "<@U_BOT> stop --force web"); len(sub.submitted) != 0 || len(r.texts) != 1 || !strings.Contains(r.texts[0], "あなたのアカウントでは使えません") {
		t.Errorf("U_AGENT の --force は断るはず: %+v %q", sub.submitted, r.texts)
	}
	if sub, _ := send("U_AGENT", "<@U_BOT> stop web"); len(sub.submitted) != 1 {
		t.Errorf("U_AGENT の stop は動くはず: %+v", sub.submitted)
	}
	if sub, _ := send("U_OWNER", "<@U_BOT> stop --force web"); len(sub.submitted) != 1 || sub.submitted[0].WorkflowTemplate != "stop-web-force" {
		t.Errorf("U_OWNER の --force は動くはず: %+v", sub.submitted)
	}
}

func TestHandleMentionAnswersUnknown(t *testing.T) {
	for text, want := range map[string]string{
		"<@U_BOT>":                            "使える合図",
		"<@U_BOT> help\n*Sent using* Example": "使える合図",
		"<@U_BOT> help *使用して送信されました* Claude": "使える合図",
		"<@U_BOT> *使用して送信されました* Claude":      "使える合図",
		// 設定した送信元の文のほかは、何も黙って捨てない
		"<@U_BOT> start web\nお願いします":                                   "「start web お願いします」という合図はありません",
		"<@U_BOT> start web *使用して送信されました* Other":                       "「start web *使用して送信されました* Other」という合図はありません",
		"<@U_BOT> start web *使用して送信されました* Claude 後で":                   "「start web *使用して送信されました* Claude 後で」という合図はありません",
		"<@U_BOT> start web お願い *使用して送信されました* Claude":                  "「start web お願い」という合図はありません",
		"<@U_BOT> start web *Sent using* Example *使用して送信されました* Claude": "「start web *Sent using* Example」という合図はありません",
		"<@U_BOT> HELP":      "使える合図",
		"<@U_BOT> --help":    "使える合図",
		"<@U_BOT> strat web": "「strat web」という合図はありません",
	} {
		sub, r := &fakeSubmitter{}, &fakeReplier{}
		b := prefixedBot(t, "<@U_BOT>", sub)
		b.Handle(context.Background(), Request{Source: SourceMessage, User: "U_OWNER", Channel: "C_BOT", Text: text}, r)
		if len(sub.submitted) != 0 || len(r.texts) != 1 || !strings.HasPrefix(r.texts[0], want) {
			t.Errorf("%q: %q で始まる返事だけのはず: %+v %q", text, want, sub.submitted, r.texts)
		}
		b.Handle(context.Background(), Request{Source: SourceMessage, User: "U_OTHER", Channel: "C_BOT", Text: text}, r)
		if len(r.texts) != 1 {
			t.Errorf("%q: 許していない人には返事をしないはず: %q", text, r.texts)
		}
	}
}
