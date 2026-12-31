package main

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

// sample は node_exporter の 1 行（Prometheus の文字の形式）
type sample struct {
	name   string
	labels map[string]string
	value  float64
}

type samples []sample

// 要る数値だけを読む
var wanted = map[string]bool{
	"node_cpu_seconds_total": true, "node_load1": true, "node_memory_MemTotal_bytes": true, "node_memory_MemAvailable_bytes": true,
	"node_filesystem_size_bytes": true, "node_filesystem_avail_bytes": true, "node_boot_time_seconds": true, "node_network_info": true,
}

var labelPattern = regexp.MustCompile(`([a-zA-Z_][a-zA-Z0-9_]*)="((?:[^"\\]|\\.)*)"`)

func parseMetrics(r io.Reader) (samples, error) {
	var out samples
	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 0, 64*1024), 1024*1024)
	for sc.Scan() {
		line := sc.Text()
		end := strings.IndexAny(line, "{ ")
		if end <= 0 || !wanted[line[:end]] {
			continue
		}
		s := sample{name: line[:end], labels: map[string]string{}}
		rest := line[end:]
		if strings.HasPrefix(rest, "{") {
			i := strings.LastIndex(rest, "}")
			if i < 0 {
				return nil, fmt.Errorf("読めない行: %q", line)
			}
			for _, m := range labelPattern.FindAllStringSubmatch(rest[:i], -1) {
				s.labels[m[1]] = m[2]
			}
			rest = rest[i+1:]
		}
		f := strings.Fields(rest)
		if len(f) == 0 {
			return nil, fmt.Errorf("読めない行: %q", line)
		}
		v, err := strconv.ParseFloat(f[0], 64)
		if err != nil {
			return nil, fmt.Errorf("読めない行: %q", line)
		}
		s.value = v
		out = append(out, s)
	}
	return out, sc.Err()
}

func scrape(ctx context.Context, client *http.Client, host string, port int) (samples, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "http://"+net.JoinHostPort(host, strconv.Itoa(port))+"/metrics", nil)
	if err != nil {
		return nil, err
	}
	res, err := client.Do(req)
	if err != nil {
		return nil, err
	}
	defer res.Body.Close()
	if res.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("node_exporter の応答が %s", res.Status)
	}
	return parseMetrics(res.Body)
}

// get は、名前とラベルが合う最初の値
func (s samples) get(name string, labels ...string) (float64, bool) {
next:
	for _, x := range s {
		if x.name != name {
			continue
		}
		for i := 0; i+1 < len(labels); i += 2 {
			if x.labels[labels[i]] != labels[i+1] {
				continue next
			}
		}
		return x.value, true
	}
	return 0, false
}

// cpuTimes は、全 CPU の時間の合計・何もしていない時間・CPU の数
func (s samples) cpuTimes() (total, idle float64, cpus int) {
	seen := map[string]bool{}
	for _, x := range s {
		if x.name != "node_cpu_seconds_total" {
			continue
		}
		seen[x.labels["cpu"]] = true
		total += x.value
		if m := x.labels["mode"]; m == "idle" || m == "iowait" {
			idle += x.value
		}
	}
	return total, idle, len(seen)
}

var physical = regexp.MustCompile(`^(en|eth|wl)`)

// macs は、つながっている物理のネットワークの口の MAC アドレス
func (s samples) macs() []string {
	var out []string
	for _, x := range s {
		if x.name == "node_network_info" && physical.MatchString(x.labels["device"]) && x.labels["operstate"] == "up" {
			out = append(out, fmt.Sprintf("%s（%s）", x.labels["address"], x.labels["device"]))
		}
	}
	sort.Strings(out)
	return out
}

func gib(b float64) string { return fmt.Sprintf("%.1f", b/(1<<30)) }

func usage(used, total float64) string {
	return fmt.Sprintf("%s / %s GiB 使用（%.0f%%）", gib(used), gib(total), used/total*100)
}
