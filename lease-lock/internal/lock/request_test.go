package lock

import (
	"os"
	"path/filepath"
	"testing"
	"time"
)

const (
	reqAn = "example.com/stop-request"
	ansAn = "example.com/stop-answer"
)

func (e *env) request() (Outcome, error) {
	return e.r.Request(ctx, "example.com/", "stop", "id1", "normal", "stopping", 60*time.Second, 5*time.Second, 75*time.Second, 0, nil)
}

func TestRequestReturnsAnswerOfItsOwnID(t *testing.T) {
	e := newEnv(t, lease("", t0, 0))
	e.setAnnotation(ansAn, "old stopping")
	e.onSleep = func(n int) {
		if n == 1 {
			if got := e.lease().Annotations[reqAn]; got != "id1 normal" {
				t.Errorf("頼みごとが違う: %q", got)
			}
		}
		if n == 3 {
			e.setAnnotation(ansAn, "id1 busy job 1")
		}
	}
	out, err := e.request()
	if err != nil || out != (Outcome{"busy", "job 1"}) || e.sleeps != 3 {
		t.Fatalf("自分の ID の答えを返していない: %+v %v（%d 回待った）", out, err, e.sleeps)
	}
}

func TestRequestWithoutAnswerRemovesTheRequest(t *testing.T) {
	e := newEnv(t, lease("", t0, 0))
	e.setAnnotation(an.AgentSeen, "last")
	out, err := e.request()
	if err != nil || out != (Outcome{OutcomeNoAnswer, "last"}) {
		t.Fatalf("no-answer でない: %+v %v", out, err)
	}
	if v, ok := e.lease().Annotations[reqAn]; ok {
		t.Fatalf("答えの無い頼みごとが残った: %q", v)
	}
}

func (e *env) requestSilent() (Outcome, error) {
	return e.r.Request(ctx, "example.com/", "stop", "id1", "normal", "stopping", 300*time.Second, 5*time.Second, 75*time.Second, 95*time.Second, []string{"person"})
}

func TestRequestTellsAStoppedAgentEarly(t *testing.T) {
	e := newEnv(t, lease("", t0, 0))
	e.setAnnotation(an.AgentSeen, "last")
	out, err := e.requestSilent()
	if err != nil || out != (Outcome{OutcomeAgentSilent, "last"}) {
		t.Fatalf("agent-silent でない: %+v %v", out, err)
	}
	if d := e.now.Sub(t0); d < 95*time.Second || d > 100*time.Second {
		t.Fatalf("95 秒で見分けていない: %v", d)
	}
	if v, ok := e.lease().Annotations[reqAn]; ok {
		t.Fatalf("頼みごとが残った: %q", v)
	}
}

func TestRequestWaitsForARunningAgent(t *testing.T) {
	// 30 秒おきに生存の印が変わっている間は、答えが遅くても上限まで待つ
	e := newEnv(t, lease("", t0, 0))
	e.onSleep = func(n int) {
		if n%6 == 0 {
			e.setAnnotation(an.AgentSeen, e.now.String())
		}
		if n == 40 {
			e.setAnnotation(ansAn, "id1 busy")
		}
	}
	if out, err := e.requestSilent(); err != nil || out.Code != "busy" || e.sleeps != 40 {
		t.Fatalf("動いているエージェントの答えを待っていない: %+v %v（%d 回待った）", out, err, e.sleeps)
	}
}

func TestRequestDoesNotRemoveSomeoneElsesRequest(t *testing.T) {
	e := newEnv(t, lease("", t0, 0))
	e.onSleep = func(int) { e.setAnnotation(reqAn, "id2 force") }
	if out, err := e.request(); err != nil || out.Code != OutcomeSuperseded || e.sleeps != 1 {
		t.Fatalf("置き換わったのをすぐに見分けていない: %+v %v（%d 回待った）", out, err, e.sleeps)
	}
	if e.lease().Annotations[reqAn] != "id2 force" {
		t.Fatal("後から来た頼みごとを消した")
	}
}

func TestCancelEndsTheRequest(t *testing.T) {
	e := newEnv(t, lease("", t0, 0))
	e.onSleep = func(int) {
		if err := e.r.Cancel(ctx, "example.com/", "stop"); err != nil {
			t.Fatal(err)
		}
	}
	if out, err := e.request(); err != nil || out.Code != OutcomeSuperseded {
		t.Fatalf("%+v %v", out, err)
	}
	if v, ok := e.lease().Annotations[reqAn]; ok {
		t.Fatalf("取り消した頼みごとが残った: %q", v)
	}
}

func TestStoppedAgentReleasesOnlyListedHolders(t *testing.T) {
	for who, left := range map[string]string{"person": "", "job": "job"} {
		e := newEnv(t, lease(who, t0, 9000))
		e.setAnnotation(an.AgentSeen, "last")
		if out, err := e.requestSilent(); err != nil || out.Code != OutcomeAgentSilent {
			t.Fatalf("%s: %+v %v", who, out, err)
		}
		if got := CurrentHolder(e.lease(), e.now); got != left {
			t.Errorf("%s: 残った持ち主が %q（%q のはず）", who, got, left)
		}
	}
}

func TestAcquireTakesFromAHolderWhoseAgentStopped(t *testing.T) {
	opt := AcquireOptions{AgentHolders: []string{"person"}, AgentSilent: 300 * time.Second}
	acquire := func(e *env) Outcome {
		t.Helper()
		out, err := e.r.AcquireWith(ctx, "job", time.Hour, 600*time.Second, 15*time.Second, 300*time.Second, opt)
		if err != nil {
			t.Fatal(err)
		}
		return out
	}
	e := newEnv(t, lease("person", t0, 9000))
	e.setAnnotation(an.AgentSeen, "last")
	if out := acquire(e); out.Code != OutcomeAcquired || e.now.Sub(t0) != 300*time.Second {
		t.Errorf("止まった機械の人の権利を 300 秒で取っていない: %+v %v", out, e.now.Sub(t0))
	}
	e = newEnv(t, lease("person", t0, 9000))
	e.onSleep = func(n int) { e.setAnnotation(an.AgentSeen, e.now.String()) }
	if out := acquire(e); out != (Outcome{OutcomeHeld, "person"}) {
		t.Errorf("使っている人から取った: %+v", out)
	}
	e = newEnv(t, lease("other-job", t0, 9000))
	e.setAnnotation(an.AgentSeen, "last")
	if out := acquire(e); out != (Outcome{OutcomeHeld, "other-job"}) {
		t.Errorf("一覧にない持ち主から取った: %+v", out)
	}
}

func TestRequestConfirmsTheAgentStopped(t *testing.T) {
	e := newEnv(t, lease("", t0, 0))
	e.setAnnotation(an.AgentSeen, "1")
	e.onSleep = func(n int) {
		if n == 1 {
			e.setAnnotation(ansAn, "id1 stopping")
		}
	}
	out, err := e.request()
	if err != nil || out.Code != "stopping" || e.now.Sub(t0) < 80*time.Second {
		t.Fatalf("止まったことを 75 秒見ていない: %+v %v %v", out, err, e.now.Sub(t0))
	}

	e = newEnv(t, lease("", t0, 0))
	e.onSleep = func(n int) {
		if n == 1 {
			e.setAnnotation(ansAn, "id1 stopping")
		}
		if n == 6 {
			e.setAnnotation(an.AgentSeen, "again")
		}
	}
	if out, err := e.request(); err != nil || out.Code != OutcomeStillRunning {
		t.Fatalf("動き続けているのに止まったと言った: %+v %v", out, err)
	}
}

func TestAwait(t *testing.T) {
	e := newEnv(t, lease("", t0, 0))
	e.setAnnotation(an.AgentSeen, "1")
	e.onSleep = func(n int) {
		if n == 4 {
			e.setAnnotation(an.AgentSeen, "2")
		}
	}
	if out, err := e.r.Await(ctx, time.Minute, 5*time.Second); err != nil || out.Code != OutcomeAlive || e.sleeps != 4 {
		t.Fatalf("動き出したのを見ていない: %+v %v", out, err)
	}
	e.onSleep = nil
	if out, err := e.r.Await(ctx, time.Minute, 5*time.Second); err != nil || out != (Outcome{OutcomeNoAnswer, "2"}) {
		t.Fatalf("no-answer でない: %+v %v", out, err)
	}
}

func TestAcquireTakesOverAndHoldsUntilExpiry(t *testing.T) {
	opt := AcquireOptions{TakeOver: []string{"a", "b"}, UntilExpiry: true}
	e := newEnv(t, heldBy("b", 900, ""))
	out, err := e.r.AcquireWith(ctx, "me", time.Hour, 0, 15*time.Second, 300*time.Second, opt)
	if err != nil || out.Code != OutcomeAcquired || e.sleeps != 0 {
		t.Fatalf("待たずに引き継いでいない: %+v %v", out, err)
	}
	if l := e.lease(); CurrentHolder(l, e.now) != "me" || l.Annotations[an.HolderSeen] != "" {
		t.Fatalf("持ち主が me でないか、生存の印がある: %v", l.Annotations)
	}
	e = newEnv(t, heldBy("other", 900, ""))
	out, err = e.r.AcquireWith(ctx, "me", time.Hour, 0, 15*time.Second, 300*time.Second, opt)
	if err != nil || out != (Outcome{OutcomeHeld, "other"}) {
		t.Fatalf("引き継がない持ち主から取った: %+v %v", out, err)
	}
}

func TestSayings(t *testing.T) {
	s := Sayings{}
	if s.Set("no-equal") == nil || s.Set("held={detail} が使用中（a=b）") != nil {
		t.Fatal("言葉=文 の読み方が違う")
	}
	p := filepath.Join(t.TempDir(), "out")
	if err := s.Write(p, Outcome{OutcomeHeld, "x"}); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(p); string(b) != "x が使用中（a=b）\n" {
		t.Fatalf("%q", b)
	}
	if got := s.Text(Outcome{"other", "y"}); got != "other y" {
		t.Fatalf("%q", got)
	}
}
