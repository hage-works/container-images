// occupancy-keeper：占有のキューの 1 つのグループ（1 つの機械）の資源の係。受け取り中の占有者を、機械の常駐が読む Lease の
// 注記に写し、受け取り中があって機械が起きていなければ起こし（WorkflowTemplate を名指しして Workflow を作る）、受け取り中が
// 無くなったら眠らせる頼みを Lease に書き、常駐が復旧中の記録を書いたらグループを止める。
//
// 使い方：
//
//	occupancy-keeper --namespace <名前空間> --group <グループ ID> --lease <名前空間>/<名前> --annotation-prefix <接頭辞>
//	                 --stay-annotation <注記の名前> [--linger 10m] --wake-workflow-template <名前空間>/<名前>
//	                 [--queue default] [--api-group <API グループ>] [--class-field <種類>=<JSON Pointer>]... [--interval 10s] [--once]
//
// 周回は今の状態から決めるので（level-based）、知らせを取りこぼしても次の周回で正しいところへ寄る。
// kube-apiserver には、KUBECONFIG があればそれで、無ければ Pod の ServiceAccount で接続する。
package main

import (
	"context"
	"flag"
	"fmt"
	"os"
	"os/signal"
	"sort"
	"strings"
	"syscall"
	"time"

	"github.com/hagevvashi-info/container-images/occupancy-keeper/internal/keeper"
	"k8s.io/client-go/dynamic"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"
	"k8s.io/client-go/tools/clientcmd"
)

type classFields map[string]string

func (c classFields) String() string { return fmt.Sprint(map[string]string(c)) }

func (c classFields) Set(v string) error {
	kind, ptr, ok := strings.Cut(v, "=")
	if !ok || kind == "" || !strings.HasPrefix(ptr, "/") {
		return fmt.Errorf("<種類>=<JSON Pointer（/ で始まる）> で渡す：%s", v)
	}
	c[kind] = ptr
	return nil
}

func split(v, what string) (string, string) {
	ns, name, ok := strings.Cut(v, "/")
	if !ok || ns == "" || name == "" {
		fmt.Fprintf(os.Stderr, "%s は <名前空間>/<名前> で渡す：%q\n", what, v)
		os.Exit(2)
	}
	return ns, name
}

func main() {
	c := keeper.Config{ClassFields: classFields{}}
	var lease, wake, prefix string
	var interval time.Duration
	var once bool
	flag.StringVar(&c.Namespace, "namespace", "", "キューの名前空間")
	flag.StringVar(&c.Queue, "queue", "default", "キューの名前")
	flag.StringVar(&c.Group, "group", "", "見るグループ ID（資源の ID）")
	flag.StringVar(&c.APIGroup, "api-group", "occupancy.example.invalid", "占有のキューの CRD の API グループ")
	flag.StringVar(&lease, "lease", "", "常駐が読む Lease（<名前空間>/<名前>）")
	flag.StringVar(&prefix, "annotation-prefix", "", "Lease の注記と、起こした Workflow のラベルの接頭辞（例：example.invalid/）")
	flag.StringVar(&c.StayAnnotation, "stay-annotation", "", "要求の「終わっても眠らせない」の注記の名前（値が stay なら眠らせる頼みを出さず、linger なら --linger だけ遅らせる）")
	flag.DurationVar(&c.Linger, "linger", 10*time.Minute, "注記が linger の占有が終わってから、眠らせる頼みを出すまでの長さ")
	flag.StringVar(&wake, "wake-workflow-template", "", "起こすときに名指しする WorkflowTemplate（<名前空間>/<名前>）")
	flag.Var(classFields(c.ClassFields), "class-field", "占有者の種類ごとに、クラスの語を読む JSON Pointer（<種類>=<Pointer>、何度でも）")
	flag.DurationVar(&interval, "interval", 10*time.Second, "周回の間隔")
	flag.BoolVar(&once, "once", false, "1 回だけ流して終わる")
	flag.Parse()
	if c.Namespace == "" || c.Group == "" || lease == "" || prefix == "" || c.StayAnnotation == "" || wake == "" || flag.NArg() != 0 {
		flag.Usage()
		os.Exit(2)
	}
	c.LeaseNamespace, c.LeaseName = split(lease, "--lease")
	c.WakeTemplateNamespace, c.WakeTemplateName = split(wake, "--wake-workflow-template")
	c.Names = keeper.NewNames(prefix)
	c.WakeLabel = prefix + "wake-group"

	cfg, err := restConfig()
	if err != nil {
		fmt.Fprintf(os.Stderr, "kube-apiserver に接続できない：%v\n", err)
		os.Exit(1)
	}
	clock := keeper.WrapDate(cfg)
	kube, err := kubernetes.NewForConfig(cfg)
	if err != nil {
		fmt.Fprintf(os.Stderr, "kube-apiserver に接続できない：%v\n", err)
		os.Exit(1)
	}
	dyn, err := dynamic.NewForConfig(cfg)
	if err != nil {
		fmt.Fprintf(os.Stderr, "kube-apiserver に接続できない：%v\n", err)
		os.Exit(1)
	}
	cl := keeper.Clients{Kube: kube, Dynamic: dyn, Clock: clock}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	for {
		r, err := keeper.Round(ctx, cl, c)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			if once {
				os.Exit(1)
			}
		} else {
			report(r)
		}
		if once {
			return
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(interval):
		}
	}
}

func restConfig() (*rest.Config, error) {
	if os.Getenv("KUBECONFIG") != "" {
		return clientcmd.NewNonInteractiveDeferredLoadingClientConfig(clientcmd.NewDefaultClientConfigLoadingRules(), nil).ClientConfig()
	}
	return rest.InClusterConfig()
}

func report(r keeper.Result) {
	for _, p := range r.Plan.Problems {
		fmt.Fprintf(os.Stderr, "写せない：%s\n", p)
	}
	var did []string
	if r.Written {
		keys := make([]string, 0, len(r.Plan.Annotations))
		for k, v := range r.Plan.Annotations {
			if v == nil {
				keys = append(keys, "-"+k)
			} else {
				keys = append(keys, k)
			}
		}
		sort.Strings(keys)
		did = append(did, "注記を書いた（"+strings.Join(keys, " ")+"）")
	}
	if r.Conflicted {
		did = append(did, "注記の書き込みが断られたので、次に読み直す")
	}
	if r.WokeBy != "" {
		did = append(did, "起こした（"+r.WokeBy+"）")
	}
	if r.Paused {
		did = append(did, "グループを止めた")
	}
	if r.Resumed {
		did = append(did, "グループの止めを外した")
	}
	if len(did) > 0 {
		fmt.Fprintln(os.Stderr, strings.Join(did, "。"))
	}
}
