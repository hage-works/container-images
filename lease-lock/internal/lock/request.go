package lock

import (
	"context"
	"errors"
	"fmt"
	"os"
	"slices"
	"strings"
	"time"

	coordinationv1 "k8s.io/api/coordination/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
)

// 頼みごと（request）と答え（answer）は、注記 2 つでやりとりする。見張られる側（エージェント）が頼みごとを読みに行くので、
// エージェントに受け口は要らない。
//
//	<接頭辞><名前>-request  「<ID> <やり方>」。頼む側が書き、エージェントが答えるときに消す
//	<接頭辞><名前>-answer   「<ID> <答え> <補足>」。エージェントが書く。補足は無くてもよい
//
// ID は 1 回ごとに違う値にする。頼む側は自分の ID の答えだけを読むので、前の頼みごとの答えと取り違えない。

// この道具が付ける答え。エージェントの答えはこれ以外の言葉にする。
const (
	OutcomeAcquired     = "acquired"      // 取った
	OutcomeHeld         = "held"          // ほかの持ち主がいて取らなかった（補足は持ち主）
	OutcomeAlive        = "alive"         // エージェントの生存の印が変わった
	OutcomeNoAnswer     = "no-answer"     // 上限まで答え（生存の印の変化）が無かった（補足は最後の生存の印）
	OutcomeAgentSilent  = "agent-silent"  // 答えを待つ間、生存の印が決めた秒数変わらなかった（補足は最後の生存の印）
	OutcomeSuperseded   = "superseded"    // 答えの前に、頼みごとが後から来たものに置き換わったか、取り消された
	OutcomeStillRunning = "still-running" // 止まるはずの答えの後も、生存の印が変わり続けている
)

// Outcome は 1 つの操作の結果。
type Outcome struct {
	Code   string
	Detail string
}

func requestKey(prefix, name string) string { return prefix + name + "-request" }
func answerKey(prefix, name string) string  { return prefix + name + "-answer" }

// update は Lease を読み、change で直して書く。同時に書かれたら読み直す。change が nil を返したら書かない。
func (r *Runner) update(ctx context.Context, change func(*coordinationv1.Lease) *coordinationv1.Lease) error {
	for range 5 {
		l, err := r.get(ctx)
		if err != nil {
			return err
		}
		n := change(l)
		if n == nil {
			return nil
		}
		if err = r.put(ctx, n); err == nil {
			return nil
		}
		if !apierrors.IsConflict(err) {
			return err
		}
	}
	return errors.New("書けなかった（書き込みが 5 回続けてぶつかった）")
}

// Request は、エージェントに頼みごとを書き、答えを待つ。
//   - wait を過ぎても答えが無ければ、頼みごとを消して no-answer を返す（後で起きたエージェントに、古い頼みごとを残さない）。
//   - silent が 0 より大きく、待つ間にエージェントの生存の印が silent の間変わらなければ、wait を待たずに頼みごとを消し、
//     agent-silent を返す（止まっているエージェントを、答えの遅いエージェントと見分ける）。
//     このとき、releaseHolders の持ち主が権利を持っていれば手放す（更新するはずのエージェントが止まっているため）。
//   - 答えの前に、自分の頼みごとがほかの頼みごとに置き換わったか消されていたら、待たずに superseded を返す。
//   - 答えが confirm と同じなら、エージェントの生存の印が confirmFor の間変わらないことを確かめる。変わったら still-running を返す。
func (r *Runner) Request(ctx context.Context, prefix, name, id, mode, confirm string, wait, interval, confirmFor, silent time.Duration, releaseHolders []string) (Outcome, error) {
	reqKey, ansKey := requestKey(prefix, name), answerKey(prefix, name)
	want := id + " " + mode
	err := r.update(ctx, func(l *coordinationv1.Lease) *coordinationv1.Lease {
		n := l.DeepCopy()
		if n.Annotations == nil {
			n.Annotations = map[string]string{}
		}
		n.Annotations[reqKey] = want
		return n
	})
	if err != nil {
		return Outcome{}, err
	}
	r.Logf("頼みごと %s（%s）を書いた。答えを待つ（上限 %d 秒）", name, mode, int(wait.Seconds()))
	deadline := r.Now().Add(wait)
	unanswered := OutcomeNoAnswer
	var agent Unchanged
	for {
		if err := ctx.Err(); err != nil {
			return Outcome{}, err
		}
		l, err := r.get(ctx)
		if err != nil {
			r.Logf("Lease を読めなかった（%v）。次の読みで確かめる", err)
		} else if out, ok := r.answerFor(ctx, l, ansKey, id); ok {
			r.Logf("答え: %s %s", out.Code, out.Detail)
			if confirm != "" && out.Code == confirm {
				return r.confirmStopped(ctx, out, l.Annotations[r.Annotations.AgentSeen], interval, confirmFor)
			}
			return out, nil
		} else if l.Annotations[reqKey] != want {
			// AnswerLease のときは、答える側は頼みごとを消さないので、消えていれば頼む側の誰かが取り消した
			// エージェントは頼みごとを消すのと答えを書くのを 1 回の書き込みで行うので、答えが無いのに消えていれば、エージェントの仕事ではない
			r.Logf("頼みごとが、後から来たものに置き換わったか取り消された")
			return Outcome{Code: OutcomeSuperseded}, nil
		} else if quiet := agent.Observe(l.Annotations[r.Annotations.AgentSeen], r.Now()); silent > 0 && quiet >= silent {
			r.Logf("見張られる側の生存の印が %d 秒変わらない（止まっている）", int(quiet.Seconds()))
			unanswered = OutcomeAgentSilent
			break
		}
		if !r.Now().Before(deadline) {
			break
		}
		r.Sleep(interval)
	}
	// 自分の頼みごとが残っていれば消す。消す直前に答えが書かれていたら、それを返す
	var late *Outcome
	if r.AnswerLease != "" {
		if al, aerr := r.Leases.Get(ctx, r.AnswerLease, metav1.GetOptions{}); aerr == nil {
			if out, ok := r.finalAnswerOf(al, ansKey, id); ok {
				late = &out
			}
		}
	}
	last := ""
	err = r.update(ctx, func(l *coordinationv1.Lease) *coordinationv1.Lease {
		last = l.Annotations[r.Annotations.AgentSeen]
		if late != nil {
			// 答えは別の Lease にあった。頼みごとは頼む側が消す
			if l.Annotations[reqKey] != want {
				return nil
			}
			n := l.DeepCopy()
			delete(n.Annotations, reqKey)
			return n
		}
		if r.AnswerLease == "" {
			if out, ok := r.finalAnswerOf(l, ansKey, id); ok {
				late = &out
				return nil
			}
		}
		if l.Annotations[reqKey] != want {
			unanswered = OutcomeSuperseded
			return nil
		}
		n := l.DeepCopy()
		if who := CurrentHolder(l, r.Now()); unanswered == OutcomeAgentSilent && slices.Contains(releaseHolders, who) {
			r.Logf("%s の権利を手放す", who)
			n = r.Annotations.Released(l)
		}
		delete(n.Annotations, reqKey)
		return n
	})
	if err != nil {
		return Outcome{}, err
	}
	if late != nil {
		if confirm != "" && late.Code == confirm {
			return r.confirmStopped(ctx, *late, last, interval, confirmFor)
		}
		return *late, nil
	}
	if unanswered == OutcomeSuperseded {
		return Outcome{Code: OutcomeSuperseded}, nil
	}
	r.Logf("答えが無かった。頼みごとを消した")
	return Outcome{unanswered, last}, nil
}

// WithDeadline は、やり方の {deadline} を now+d の時刻（RFC 3339、UTC、秒まで）に置き換える。
func WithDeadline(mode string, now time.Time, d time.Duration) string {
	return strings.ReplaceAll(mode, "{deadline}", now.Add(d).UTC().Truncate(time.Second).Format(time.RFC3339))
}

// Cancel は、残っている頼みごとを消す（誰が頼んだものでも）。頼んだ側は superseded で終わる。
func (r *Runner) Cancel(ctx context.Context, prefix, name string) error {
	key := requestKey(prefix, name)
	return r.update(ctx, func(l *coordinationv1.Lease) *coordinationv1.Lease {
		v, ok := l.Annotations[key]
		if !ok {
			return nil
		}
		r.Logf("頼みごと %s（%s）を取り消す", name, v)
		n := l.DeepCopy()
		delete(n.Annotations, key)
		return n
	})
}

// answerFor は、自分の ID の終わりの答えを読む。AnswerLease があれば、そちらの Lease から読む。
// AnswerLease のときは、答えを見つけたら、頼みごとを書いた Lease から自分の頼みごとを消す。
func (r *Runner) answerFor(ctx context.Context, l *coordinationv1.Lease, key, id string) (Outcome, bool) {
	if r.AnswerLease == "" {
		return r.finalAnswerOf(l, key, id)
	}
	al, err := r.Leases.Get(ctx, r.AnswerLease, metav1.GetOptions{})
	if err != nil {
		r.Logf("答えの Lease %s を読めなかった（%v）。次の読みで確かめる", r.AnswerLease, err)
		return Outcome{}, false
	}
	out, ok := r.finalAnswerOf(al, key, id)
	if !ok {
		return Outcome{}, false
	}
	reqKey := strings.TrimSuffix(key, "-answer") + "-request"
	want := l.Annotations[reqKey]
	if strings.HasPrefix(want, id+" ") {
		if err := r.update(ctx, func(l *coordinationv1.Lease) *coordinationv1.Lease {
			if l.Annotations[reqKey] != want {
				return nil
			}
			n := l.DeepCopy()
			delete(n.Annotations, reqKey)
			return n
		}); err != nil {
			r.Logf("答えの後に頼みごとを消せなかった（%v）", err)
		}
	}
	return out, true
}

// finalAnswerOf は、自分の ID の答えのうち、FinalAnswers に当たるもの（空なら全部）だけを返す。
func (r *Runner) finalAnswerOf(l *coordinationv1.Lease, key, id string) (Outcome, bool) {
	out, ok := answerOf(l, key, id)
	if !ok || (len(r.FinalAnswers) > 0 && !slices.Contains(r.FinalAnswers, out.Code)) {
		return Outcome{}, false
	}
	return out, true
}

func answerOf(l *coordinationv1.Lease, key, id string) (Outcome, bool) {
	f := strings.SplitN(l.Annotations[key], " ", 3)
	if len(f) < 2 || f[0] != id || f[1] == "" {
		return Outcome{}, false
	}
	out := Outcome{Code: f[1]}
	if len(f) == 3 {
		out.Detail = f[2]
	}
	return out, true
}

// confirmStopped は、生存の印が seen のまま d の間変わらなければ out を、変わったら still-running を返す。
func (r *Runner) confirmStopped(ctx context.Context, out Outcome, seen string, interval, d time.Duration) (Outcome, error) {
	deadline := r.Now().Add(d)
	for r.Now().Before(deadline) {
		if err := ctx.Err(); err != nil {
			return Outcome{}, err
		}
		r.Sleep(interval)
		l, err := r.get(ctx)
		if err != nil {
			r.Logf("Lease を読めなかった（%v）。次の読みで確かめる", err)
			continue
		}
		if v := l.Annotations[r.Annotations.AgentSeen]; v != seen {
			r.Logf("見張られる側の生存の印がまだ変わっている（%s）", v)
			return Outcome{OutcomeStillRunning, v}, nil
		}
	}
	r.Logf("見張られる側の生存の印は %d 秒変わっていない（止まった）", int(d.Seconds()))
	return out, nil
}

// Await は、エージェントの生存の印が変わる（動いている）まで待つ。wait を過ぎたら no-answer を返す。
func (r *Runner) Await(ctx context.Context, wait, interval time.Duration) (Outcome, error) {
	deadline := r.Now().Add(wait)
	var agent Unchanged
	last := ""
	for {
		if err := ctx.Err(); err != nil {
			return Outcome{}, err
		}
		l, err := r.get(ctx)
		if err != nil {
			r.Logf("Lease を読めなかった（%v）。次の読みで確かめる", err)
		} else {
			last = l.Annotations[r.Annotations.AgentSeen]
			agent.Observe(last, r.Now())
			if agent.Changes > 0 {
				r.Logf("見張られる側の生存の印が変わった（動いている）")
				return Outcome{OutcomeAlive, last}, nil
			}
		}
		if !r.Now().Before(deadline) {
			r.Logf("見張られる側の生存の印が %d 秒変わらなかった", int(wait.Seconds()))
			return Outcome{OutcomeNoAnswer, last}, nil
		}
		r.Sleep(interval)
	}
}

// Sayings は、結果の言葉ごとの文（使う側が --say 言葉=文 で渡す）。文の {detail} は補足に置き換わる。
type Sayings map[string]string

func (s Sayings) String() string { return "" }

// Set は flag.Value。
func (s Sayings) Set(v string) error {
	code, text, ok := strings.Cut(v, "=")
	if !ok || code == "" || text == "" {
		return fmt.Errorf("言葉=文 の形でない: %q", v)
	}
	s[code] = text
	return nil
}

// Text は結果を文にする。文が渡されていない言葉は、そのまま出す。
func (s Sayings) Text(o Outcome) string {
	t, ok := s[o.Code]
	if !ok {
		return strings.TrimSpace(o.Code + " " + o.Detail)
	}
	detail := o.Detail
	if detail == "" {
		detail = "-"
	}
	return strings.ReplaceAll(t, "{detail}", detail)
}

// Write は結果の文をファイルに書く。
func (s Sayings) Write(path string, o Outcome) error {
	return os.WriteFile(path, []byte(s.Text(o)+"\n"), 0o644)
}
