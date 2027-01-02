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
	// Text は打たれた文。スラッシュコマンドなら「/コマンド 後ろの文字列」、メッセージなら本文（印の後の / は無くてもよい）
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

// withoutTrailer は、設定した送信元の文（messageTrailers。Slack のコネクターなどが投稿の後ろに足す）を末尾から 1 つだけ除き、
// 残りの言葉を空白 1 つでつなぐ。送信元の文の前は、Slack の画面では改行でも、イベントの text では改行とは限らないので、空白の種類は見ない。
// ほかの言葉は残す（余分な言葉のある合図を、黙って動かさない）。
func (c *Config) withoutTrailer(text string) string {
	words := strings.Fields(text)
	for _, t := range c.MessageTrailers {
		trailer := strings.Fields(t)
		if n := len(words) - len(trailer); n >= 0 && slices.Equal(words[n:], trailer) {
			words = words[:n]
			break
		}
	}
	return strings.Join(words, " ")
}

// messageCommand は、メッセージの本文から合図を取り出す。合図でなければ ok が false。
// 全角で打たれた記号と英数字（日本語入力の「！」など）は、半角と同じに読む。
func (c *Config) messageCommand(text string) (string, bool) {
	line := strings.Map(func(r rune) rune {
		if r >= '！' && r <= '～' {
			return r - '！' + '!'
		}
		return r
	}, c.withoutTrailer(text))
	if c.prefixIsMention() {
		// Slack は「<@U…>」を「<@U…|表示名>」で渡すこともある
		id := strings.TrimSuffix(c.MessagePrefix, ">")
		rest, ok := strings.CutPrefix(line, id)
		name, rest, closed := strings.Cut(rest, ">")
		if !ok || !closed || (name != "" && !strings.HasPrefix(name, "|")) {
			return "", false
		}
		return strings.TrimSpace(rest), true
	}
	rest, ok := strings.CutPrefix(line, c.MessagePrefix)
	return strings.TrimSpace(rest), ok
}

// prefixIsMention は、メッセージの印が bot へのメンションかを返す
func (c *Config) prefixIsMention() bool { return strings.HasPrefix(c.MessagePrefix, "<@") }

// typed は、いま受け付ける打ち方で、この合図を書いたもの（返事に出す）
func (c *Config) typed(cmd Command) string {
	if !c.SlashDisabled {
		return "`" + cmd.String() + "`"
	}
	body := strings.TrimPrefix(cmd.String(), "/")
	if c.prefixIsMention() { // コードの書式の中では、Slack がメンションを名前に変えて見せない
		return c.MessagePrefix + " `" + body + "`"
	}
	return "`" + c.MessagePrefix + body + "`"
}

// oldStyle は、印のないメッセージが、表の合図とちょうど同じ文かを返す。ふつうの会話には反応しない
func (c *Config) oldStyle(text string) (Command, bool) {
	inv, ok := c.parse(c.withoutTrailer(text))
	if !ok || inv.help {
		return Command{}, false
	}
	return c.find(inv)
}

// invocation は打たれた文を読み取ったもの
type invocation struct {
	command string // 先頭の / を含む
	option  string // -- で始まる。無ければ空
	value   string // 値を取るオプション（例 --case）の値。無ければ空
	target  string
	help    bool
}

func (i invocation) matches(c Command) bool {
	return strings.EqualFold(i.command, c.Command) && strings.EqualFold(i.option, c.Option) &&
		strings.EqualFold(i.value, c.Value) && strings.EqualFold(i.target, c.Target)
}

// valueOptions は、表の中で値を取るオプション（value を書いた合図のオプション）
func (c *Config) valueOptions() map[string]bool {
	m := map[string]bool{}
	for _, cmd := range c.Commands {
		if cmd.Value != "" {
			m[strings.ToLower(cmd.Option)] = true
		}
	}
	return m
}

// parse は、表の中で値を取るオプションを知ったうえで、打たれた文を読む
func (c *Config) parse(text string) (invocation, bool) {
	return parseWith(text, c.valueOptions())
}

// parse は、値を取るオプションの無い表で打たれた文を読む（値を取るオプションがあれば、Config の parse を使う）
func parse(text string) (invocation, bool) {
	return parseWith(text, nil)
}

// parseWith は「/コマンド [--オプション [値]] 対象」を読む。オプションは対象の前でも後ろでもよい。
// valueOpts に入っているオプションは、すぐ後ろの言葉を値として取る（値が無い・値がオプションの形なら ok が false）。
// 対象が無いか help なら、使い方を求めているものとして読む。余分な言葉があるとき・オプションが 2 つ以上のときは ok が false
// （書き間違いを、似た別の合図として動かさない）。
func parseWith(text string, valueOpts map[string]bool) (inv invocation, ok bool) {
	words := strings.Fields(text)
	if len(words) == 0 {
		return inv, false
	}
	inv.command = "/" + strings.TrimPrefix(words[0], "/")
	rest := words[1:]
	for i := 0; i < len(rest); i++ {
		w := rest[i]
		if opt, isOpt := option(w); isOpt {
			if inv.option != "" || opt == "--" {
				return inv, false
			}
			inv.option = opt
			if valueOpts[opt] {
				if i+1 >= len(rest) {
					return inv, false
				}
				if _, next := option(rest[i+1]); next {
					return inv, false
				}
				i++
				inv.value = rest[i]
			}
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
