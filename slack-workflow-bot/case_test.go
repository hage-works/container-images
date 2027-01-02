package main

import (
	"context"
	"strings"
	"testing"
)

// 値を取るオプション（--case）：表の中のちょうど同じ組み合わせだけを動かし、打たれた値は WorkflowTemplate の名前に入れない。
const caseConfig = `
allowedUsers: [U_OWNER]
allowedChannels: [C_BOT]
namespace: jobs
waitTimeout: 2s
commands:
  - command: /test
    option: --case
    value: login
    target: web
    workflowTemplate: test-login-web
    description: web のログインを試す
  - command: /test
    option: --case
    value: logout
    target: web
    workflowTemplate: test-logout-web
    description: web のログアウトを試す
  - command: /stop
    option: --force
    target: web
    workflowTemplate: stop-web-force
    description: web をすぐ止める
`

func caseBot(t *testing.T, sub Submitter) *Bot {
	t.Helper()
	c, err := ParseConfig([]byte(caseConfig))
	if err != nil {
		t.Fatal(err)
	}
	return &Bot{Config: c, Submitter: sub, Log: newBot(t, sub).Log}
}

func TestParseValueOption(t *testing.T) {
	c, err := ParseConfig([]byte(caseConfig))
	if err != nil {
		t.Fatal(err)
	}
	cases := []struct{ text, template string }{
		{"/test --case login web", "test-login-web"},
		{"test --case LOGOUT web", "test-logout-web"},
		{"/test web --case login", "test-login-web"},
		{"/test —case login web", "test-login-web"}, // macOS が -- を変えたもの
		{"/test --case web", ""},                    // 値が無い（web を値として読み、対象が無い）
		{"/test --case", ""},
		{"/test --case --force web", ""},
		{"/test --case signup web", ""},
		{"/test --case login web extra", ""},
		{"/test web", ""},
		{"/stop --force web", "stop-web-force"},
		{"/stop --force login web", ""}, // 値を取らないオプションの後ろの言葉は、対象が 2 つ
	}
	for _, tc := range cases {
		inv, ok := c.parse(tc.text)
		cmd, found := c.find(inv)
		if got := cmd.WorkflowTemplate; (ok && found) != (tc.template != "") || (ok && got != tc.template) {
			t.Errorf("%q: %q を期待したが %q（ok=%v found=%v）", tc.text, tc.template, got, ok, found)
		}
	}
}

func TestParseConfigRejectsValueMistakes(t *testing.T) {
	const head = "namespace: v\nallowedUsers: [U]\n"
	for name, y := range map[string]string{
		"値だけでオプションが無い":  head + "commands: [{command: /a, value: x, target: y, workflowTemplate: t}]\n",
		"値を取る・取らないが混ざる": head + "commands: [{command: /a, option: --case, value: x, target: y, workflowTemplate: t}, {command: /a, option: --case, target: z, workflowTemplate: u}]\n",
		"値がオプションの形":     head + "commands: [{command: /a, option: --case, value: --x, target: y, workflowTemplate: t}]\n",
		"同じ組み合わせが 2 つ":  head + "commands: [{command: /a, option: --case, value: x, target: y, workflowTemplate: t}, {command: /a, option: --case, value: X, target: Y, workflowTemplate: u}]\n",
	} {
		if _, err := ParseConfig([]byte(y)); err == nil {
			t.Errorf("%s: 誤りにならなかった", name)
		}
	}
}

func TestHandleUnknownCaseListsChoices(t *testing.T) {
	sub := &fakeSubmitter{}
	r := &fakeReplier{}
	b := caseBot(t, sub)
	b.Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/test --case signup web"}, r)
	if len(sub.submitted) != 0 {
		t.Fatalf("何も出さないはず: %+v", sub.submitted)
	}
	if len(r.texts) != 1 || !strings.Contains(r.texts[0], "「/test --case signup web」という組み合わせはありません") ||
		!strings.Contains(r.texts[0], "`/test --case login web`：web のログインを試す") ||
		!strings.Contains(r.texts[0], "`/test --case logout web`：web のログアウトを試す") ||
		strings.Contains(r.texts[0], "/stop") {
		t.Fatalf("打てる組み合わせだけを返すはず: %q", r.texts)
	}
	b.Handle(context.Background(), Request{Source: SourceSlash, User: "U_OWNER", Text: "/test --case login web"}, r)
	if len(sub.submitted) != 1 || sub.submitted[0].WorkflowTemplate != "test-login-web" {
		t.Fatalf("登録した組み合わせは動かすはず: %+v", sub.submitted)
	}
}
