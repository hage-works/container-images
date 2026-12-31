// cluster-show は、Kubernetes のクラスタの今の様子を、人が読む日本語の短い文にする。読むだけで、何も変えない。
//
//	cluster-show cluster    ノード・Pod・Argo CD の Application をまとめて見る
//	cluster-show node       ノード 1 台の様子（node_exporter があれば CPU・メモリ・ストレージ・MAC アドレスも）
//	cluster-show lease      Lease を「使う権利」にしている機械の様子（起きているか、だれが使っているか）
//	cluster-show workflows  Argo Workflows の Workflow の最近の結果
//
// 使う側の名前（ノード・名前空間・注記の接頭辞・表示の言葉）は引数で渡す。
// 一部が読めないときは、そこだけ「読めませんでした」と書いて続ける。
package main

import (
	"context"
	"flag"
	"fmt"
	"net/http"
	"os"
	"strings"
	"time"
	_ "time/tzdata"

	"k8s.io/client-go/dynamic"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"
	"k8s.io/client-go/tools/clientcmd"
)

// viewer は読む先と、時刻の見せ方
type viewer struct {
	kube    kubernetes.Interface
	dyn     dynamic.Interface
	metrics func(ctx context.Context, host string) (samples, error)
	now     func() time.Time
	sleep   func(time.Duration)
	loc     *time.Location
}

// pairs は「--名前 鍵=値」を何度でも書ける引数
type pairs map[string]string

func (p pairs) String() string { return "" }
func (p pairs) Set(s string) error {
	k, v, ok := strings.Cut(s, "=")
	if !ok {
		return fmt.Errorf("鍵=値 の形で書く: %q", s)
	}
	p[k] = v
	return nil
}

type lines []string

func (l *lines) String() string { return "" }
func (l *lines) Set(s string) error {
	*l = append(*l, s)
	return nil
}

func main() {
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(args []string) error {
	if len(args) == 0 {
		return fmt.Errorf("使い方: cluster-show cluster|node|lease|workflows [引数]")
	}
	fs := flag.NewFlagSet(args[0], flag.ContinueOnError)
	out := fs.String("out", "", "文を書くファイル（空なら標準出力だけ）")
	kubeconfig := fs.String("kubeconfig", "", "kubeconfig（空なら Pod の ServiceAccount）")
	timezone := fs.String("timezone", "UTC", "時刻を見せる時間帯")
	timeout := fs.Duration("timeout", 60*time.Second, "全体の上限")
	port := fs.Int("metrics-port", 0, "node_exporter のポート（0 なら読まない）")

	var show func(ctx context.Context, v *viewer) string
	switch args[0] {
	case "cluster":
		o := clusterOptions{Optional: pairs{}}
		fs.Var(o.Optional, "optional-node", "Ready でなくてもよいノードと、そのとき添える言葉（名前=言葉。何度でも）")
		fs.BoolVar(&o.ArgoCD, "argocd", false, "Argo CD の Application も見る")
		fs.Float64Var(&o.DiskFreePercent, "disk-free-percent", 15, "ストレージの空きがこの割合より少ないノードを出す")
		show = func(ctx context.Context, v *viewer) string { o.Metrics = *port != 0; return v.cluster(ctx, o) }
	case "node":
		o := nodeOptions{}
		fs.StringVar(&o.Name, "name", "", "ノードの名前")
		fs.StringVar(&o.DownNote, "down-note", "", "Ready でないときに添える言葉")
		show = func(ctx context.Context, v *viewer) string { o.Metrics = *port != 0; return v.node(ctx, o) }
	case "lease":
		o := leaseOptions{Holders: pairs{}}
		fs.StringVar(&o.Label, "label", "", "機械の呼び名")
		fs.StringVar(&o.Namespace, "namespace", "", "Lease の名前空間")
		fs.StringVar(&o.Name, "lease", "", "Lease の名前")
		fs.StringVar(&o.SeenAnnotation, "seen-annotation", "", "機械の常駐が生存の印（RFC 3339 の時刻）を書く注記")
		fs.DurationVar(&o.Silent, "silent", 95*time.Second, "生存の印がこれより古ければ、眠っているとみなす")
		fs.Var(o.Holders, "holder", "持ち主ごとの言葉（持ち主=言葉。何度でも。持ち主が空なら、だれも持っていないとき。{until} は期限の時刻）")
		fs.Var(&o.Facts, "fact", "最後に添える行（何度でも）")
		show = func(ctx context.Context, v *viewer) string { return v.lease(ctx, o) }
	case "workflows":
		o := workflowOptions{}
		fs.StringVar(&o.Label, "label", "", "呼び名")
		fs.StringVar(&o.Namespace, "namespace", "", "名前空間")
		fs.StringVar(&o.Selector, "selector", "", "ラベルの条件")
		fs.IntVar(&o.Limit, "limit", 7, "出す数")
		show = func(ctx context.Context, v *viewer) string { return v.workflows(ctx, o) }
	default:
		return fmt.Errorf("知らない見る対象: %q", args[0])
	}
	if err := fs.Parse(args[1:]); err != nil {
		return err
	}
	if fs.NArg() > 0 {
		return fmt.Errorf("余分な引数: %q", fs.Args())
	}
	loc, err := time.LoadLocation(*timezone)
	if err != nil {
		return err
	}
	var cfg *rest.Config
	if *kubeconfig == "" {
		cfg, err = rest.InClusterConfig()
	} else {
		cfg, err = clientcmd.BuildConfigFromFlags("", *kubeconfig)
	}
	if err != nil {
		return err
	}
	kube, err := kubernetes.NewForConfig(cfg)
	if err != nil {
		return err
	}
	dyn, err := dynamic.NewForConfig(cfg)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(context.Background(), *timeout)
	defer cancel()
	client := &http.Client{Timeout: 10 * time.Second}
	v := &viewer{kube: kube, dyn: dyn, now: time.Now, sleep: time.Sleep, loc: loc,
		metrics: func(ctx context.Context, host string) (samples, error) { return scrape(ctx, client, host, *port) }}
	text := show(ctx, v)
	fmt.Println(text)
	if *out == "" {
		return nil
	}
	return os.WriteFile(*out, []byte(text+"\n"), 0o644)
}
