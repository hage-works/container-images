package main

import (
	"slices"
	"strings"
)

// Source は合図がどこから来たか
type Source string

const (
	SourceSlash   Source = "slash"
	SourceMessage Source = "message"
)

// Request は Slack から受けた 1 つの合図（Slack のライブラリの型から切り離したもの）
type Request struct {
	Source  Source
	User    string
	Channel string
	// Text は打たれた文。スラッシュコマンドなら「/コマンド 後ろの文字列」、メッセージなら本文（先頭の / は無くてもよい）
	Text string
}

// Authorized は、送り手とチャンネルが許したものかを返す。
// スラッシュコマンドは人だけを見る（どのチャンネルで打ってもよい。返事は打った人にだけ見える）。
// メッセージは人とチャンネルの両方を見る。
func (c *Config) Authorized(r Request) bool {
	if !slices.Contains(c.AllowedUsers, r.User) {
		return false
	}
	return r.Source == SourceSlash || slices.Contains(c.AllowedChannels, r.Channel)
}

// invocation は打たれた文を読み取ったもの
type invocation struct {
	command string // 先頭の / を含む
	option  string // -- で始まる。無ければ空
	target  string
	help    bool
}

func (i invocation) matches(c Command) bool {
	return strings.EqualFold(i.command, c.Command) && strings.EqualFold(i.option, c.Option) && strings.EqualFold(i.target, c.Target)
}

// parse は「/コマンド [--オプション] 対象」を読む。オプションは対象の前でも後ろでもよい。
// 対象が無いか help なら、使い方を求めているものとして読む。余分な言葉があるとき・オプションが 2 つ以上のときは ok が false
// （書き間違いを、似た別の合図として動かさない）。
func parse(text string) (inv invocation, ok bool) {
	words := strings.Fields(text)
	if len(words) == 0 {
		return inv, false
	}
	inv.command = "/" + strings.TrimPrefix(words[0], "/")
	for _, w := range words[1:] {
		if opt, isOpt := option(w); isOpt {
			if inv.option != "" || opt == "--" {
				return inv, false
			}
			inv.option = opt
			continue
		}
		if inv.target != "" {
			return inv, false
		}
		inv.target = w
	}
	if inv.option == "--help" || strings.EqualFold(inv.target, "help") || (inv.target == "" && inv.option == "") {
		inv.help = true
	}
	return inv, true
}

// option は言葉がオプションなら「--名前」にそろえて返す。
// macOS と iOS は「--」を自動で「—」（全角のダッシュ）に変えることがあるので、ダッシュの違いは見ない。
func option(w string) (string, bool) {
	name := strings.TrimLeft(w, "-–—")
	if name == w {
		return "", false
	}
	return "--" + strings.ToLower(name), true
}
