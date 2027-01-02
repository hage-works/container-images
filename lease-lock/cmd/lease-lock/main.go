// lease-lock は、Kubernetes の Lease 1 つを「持ち主が 1 人だけの排他の権利」として、クラスタの Pod から取る・手放す・見張る。
//
//	lease-lock acquire --namespace NS --lease NAME --annotation-prefix P --holder H --hold-seconds N --wait-seconds N
//	lease-lock release --namespace NS --lease NAME --annotation-prefix P --holder H
//	lease-lock watch   --namespace NS --lease NAME --annotation-prefix P --holder H --workflow-namespace WNS --workflow W
//	lease-lock stay    --namespace NS --lease NAME --annotation-prefix P --holder H
//	lease-lock ensure  --namespace NS --lease NAME
//	lease-lock request --namespace NS --lease NAME --annotation-prefix P --name R --id ID --mode M --wait-seconds N [--answer-lease A] [--final-answers W,...]
//	lease-lock await   --namespace NS --lease NAME --annotation-prefix P --wait-seconds N
//
// kube-apiserver には Pod の ServiceAccount で接続する（rest.InClusterConfig）。
// 終了コード：0 成功、1 失敗、2 引数の誤り、3 待つ上限を過ぎた（acquire：ほかの持ち主がいるまま、request：答えが無いまま・相手が止まっている・取り消された、await：生存の印が変わらないまま）。
// acquire・request・await に --out を付けると、結果を --say の文にしてファイルに書き、待つ上限を過ぎたときも 0 で終わる
// （Argo Workflows の出力として、頼んだ人に理由を返すため）。
package main

import (
	"context"
	"flag"
	"fmt"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/hagevvashi-info/container-images/lease-lock/internal/lock"
	"k8s.io/client-go/dynamic"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"
)

func usage() {
	fmt.Fprintln(os.Stderr, "使い方: lease-lock {acquire|release|watch|stay|ensure|request|await} [引数]（lease-lock <操作> -h で引数の一覧）")
	os.Exit(2)
}

func main() {
	if len(os.Args) < 2 {
		usage()
	}
	op := os.Args[1]
	fs := flag.NewFlagSet(op, flag.ExitOnError)
	namespace := fs.String("namespace", "", "Lease の名前空間（必須）")
	name := fs.String("lease", "", "Lease の名前（必須）")
	prefix := fs.String("annotation-prefix", "", "注記の名前の接頭辞。例 example.com/（ensure 以外で必須）")
	holder := fs.String("holder", "", "持ち主の名前（ensure 以外で必須）")
	hold := fs.Int("hold-seconds", 0, "acquire：持つ期限の秒数")
	wait := fs.Int("wait-seconds", 0, "待つ上限の秒数（acquire：ほかの持ち主がいるとき、request：答え、await：生存の印の変化）")
	interval := fs.Int("interval", 0, "読み直す間隔の秒数（既定は acquire 15、watch 30、request・await 5）")
	holderStale := fs.Int("holder-stale-seconds", 300, "acquire：ほかの持ち主の生存の印がこの秒数変わらなければ、止まったものとして取る")
	wfNamespace := fs.String("workflow-namespace", "", "watch：止める Workflow の名前空間（必須）")
	workflow := fs.String("workflow", "", "watch：止める Workflow の名前（必須）")
	agentStale := fs.Int("agent-stale-seconds", 180, "watch：見張られる側の生存の印がこの秒数変わらなければ、止まったものとして手放す")
	agentFirst := fs.Int("agent-first-seconds", 0, "watch：見張られる側の生存の印が、見張りを始めてからこの秒数一度も変わらなければ、動いていないものとして手放す（0 なら見ない）")
	takeOver := fs.String("take-over", "", "acquire：待たずに引き継ぐ持ち主（コンマ区切り）")
	untilExpiry := fs.Bool("until-expiry", false, "acquire：持ち主の生存の印を書かず、期限だけで切れる持ち方にする")
	reqName := fs.String("name", "", "request：頼みごとの名前（必須。注記 <接頭辞><名前>-request・<名前>-answer を使う）")
	reqID := fs.String("id", "", "request：1 回ごとに違う ID（必須。空白を含まない）")
	reqMode := fs.String("mode", "", "request：頼みごとのやり方（必須。空白を含まない）")
	confirm := fs.String("confirm", "", "request：この答えのとき、見張られる側の生存の印が止まったことを確かめる")
	confirmFor := fs.Int("confirm-seconds", 75, "request：--confirm のとき、生存の印が変わらないことを見る秒数")
	silent := fs.Int("agent-silent-seconds", 0, "acquire・request：待つ間、見張られる側の生存の印がこの秒数変わらなければ、止まっているとみなす。request は agent-silent で終わる（0 なら見ない）")
	agentHolders := fs.String("agent-holders", "", "acquire・request：見張られる側が動いている間だけ意味のある持ち主（コンマ区切り）。--agent-silent-seconds で止まっているとみなしたら、acquire はその持ち主から取り、request はその持ち主の権利を手放す")
	cancel := fs.String("cancel-request", "", "acquire：権利を見る前に、残っているこの名前の頼みごとを取り消す（後から来た合図を優先する）")
	answerLease := fs.String("answer-lease", "", "request：答えを、同じ名前空間のこの Lease から読む（答える側が頼みごとの Lease に書けないとき。答えを読んだら頼む側が頼みごとを消す）")
	deadlineSecs := fs.Int("deadline-seconds", 0, "request：--mode の {deadline} を、今からこの秒数後の時刻（RFC 3339、UTC、秒まで）に置き換える")
	finalAnswers := fs.String("final-answers", "", "request：この言葉（コンマ区切り）の答えだけを終わりとして扱い、ほかの言葉の答えの間は待ち続ける")
	okAnswers := fs.String("ok-answers", "", "request：結果の言葉がこのどれか（コンマ区切り）でなければ、結果を書いた後に終了コード 1 で終わる（--out のときも）")
	outFile := fs.String("out", "", "acquire・request・await：結果の文を書くファイル")
	say := lock.Sayings{}
	fs.Var(say, "say", "acquire・request・await：結果の言葉と文（言葉=文。{detail} は補足に置き換わる。何度でも書ける）")
	_ = fs.Parse(os.Args[2:])

	need := func(v *string, flagName string) {
		if *v == "" {
			fmt.Fprintf(os.Stderr, "--%s を指定してください\n", flagName)
			os.Exit(2)
		}
	}
	need(namespace, "namespace")
	need(name, "lease")
	if op != "ensure" {
		need(prefix, "annotation-prefix")
	}
	switch op {
	case "ensure", "await":
	case "request":
		need(reqName, "name")
		need(reqID, "id")
		need(reqMode, "mode")
		if strings.ContainsAny(*reqID+*reqMode, " \t\n") {
			fmt.Fprintln(os.Stderr, "--id と --mode に空白は使えない")
			os.Exit(2)
		}
	default:
		need(holder, "holder")
	}

	cfg, err := rest.InClusterConfig()
	if err != nil {
		fmt.Fprintf(os.Stderr, "kube-apiserver に接続できない: %v\n", err)
		os.Exit(1)
	}
	cs, err := kubernetes.NewForConfig(cfg)
	if err != nil {
		fmt.Fprintf(os.Stderr, "クライアントを作れない: %v\n", err)
		os.Exit(1)
	}
	ctx := context.Background()
	leases := cs.CoordinationV1().Leases(*namespace)
	logf := func(format string, args ...any) {
		fmt.Printf("%s %s\n", time.Now().UTC().Format("15:04:05Z"), fmt.Sprintf(format, args...))
	}

	if op == "ensure" {
		created, err := lock.Ensure(ctx, leases, *namespace, *name)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		if created {
			logf("Lease %s/%s は無かったので、持ち主なしで作った", *namespace, *name)
		} else {
			logf("Lease %s/%s はもうある（何もしない）", *namespace, *name)
		}
		return
	}

	r := &lock.Runner{
		Leases:      leases,
		Name:        *name,
		Annotations: lock.NewAnnotations(*prefix),
		Now:         time.Now,
		Sleep:       time.Sleep,
		Logf:        logf,
	}
	list := func(v string) []string {
		if v == "" {
			return nil
		}
		return strings.Split(v, ",")
	}
	sec := func(n int) time.Duration { return time.Duration(n) * time.Second }
	every := func(def int) time.Duration {
		if *interval > 0 {
			return sec(*interval)
		}
		return sec(def)
	}

	// finish は結果を書いて終わる。--out が無ければ、結果に合う終了コードで終わる
	finish := func(o lock.Outcome, err error) {
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		bad := *okAnswers != "" && !slices.Contains(strings.Split(*okAnswers, ","), o.Code)
		if *outFile != "" {
			if err := say.Write(*outFile, o); err != nil {
				fmt.Fprintln(os.Stderr, err)
				os.Exit(1)
			}
			if bad {
				os.Exit(1)
			}
			os.Exit(0)
		}
		if bad {
			fmt.Fprintf(os.Stderr, "結果が %s でない: %s %s\n", *okAnswers, o.Code, o.Detail)
			os.Exit(1)
		}
		if o.Code == lock.OutcomeHeld || o.Code == lock.OutcomeNoAnswer || o.Code == lock.OutcomeAgentSilent || o.Code == lock.OutcomeSuperseded {
			os.Exit(lock.ExitWaitExceeded)
		}
		os.Exit(0)
	}

	switch op {
	case "acquire":
		if *hold <= 0 {
			fmt.Fprintln(os.Stderr, "--hold-seconds を 1 以上で指定してください")
			os.Exit(2)
		}
		if *cancel != "" {
			if err := r.Cancel(ctx, *prefix, *cancel); err != nil {
				fmt.Fprintln(os.Stderr, err)
				os.Exit(1)
			}
		}
		opt := lock.AcquireOptions{UntilExpiry: *untilExpiry, AgentHolders: list(*agentHolders), AgentSilent: sec(*silent)}
		opt.TakeOver = list(*takeOver)
		finish(r.AcquireWith(ctx, *holder, sec(*hold), sec(*wait), every(15), sec(*holderStale), opt))
	case "request":
		r.AnswerLease = *answerLease
		r.FinalAnswers = list(*finalAnswers)
		if strings.Contains(*reqMode, "{deadline}") {
			if *deadlineSecs <= 0 {
				fmt.Fprintln(os.Stderr, "--mode に {deadline} を書くときは --deadline-seconds を 1 以上で指定してください")
				os.Exit(2)
			}
			*reqMode = lock.WithDeadline(*reqMode, time.Now(), sec(*deadlineSecs))
		}
		finish(r.Request(ctx, *prefix, *reqName, *reqID, *reqMode, *confirm, sec(*wait), every(5), sec(*confirmFor), sec(*silent), list(*agentHolders)))
	case "await":
		finish(r.Await(ctx, sec(*wait), every(5)))
	case "release":
		err = r.Release(ctx, *holder)
	case "stay":
		err = r.Stay(ctx, *holder)
	case "watch":
		need(wfNamespace, "workflow-namespace")
		need(workflow, "workflow")
		dyn, derr := dynamic.NewForConfig(cfg)
		if derr != nil {
			fmt.Fprintf(os.Stderr, "クライアントを作れない: %v\n", derr)
			os.Exit(1)
		}
		r.Dynamic = dyn
		err = r.Watch(ctx, *holder, *wfNamespace, *workflow, every(30), sec(*agentStale), sec(*agentFirst))
	default:
		usage()
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
