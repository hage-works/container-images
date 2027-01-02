package main

import (
	"fmt"
	"os"
	"regexp"
	"slices"
	"strings"
	"time"

	yaml "go.yaml.in/yaml/v4"
)

// Config は bot の設定。許す人・チャンネル・合図の表は、使う側が渡す。
type Config struct {
	// AllowedUsers は合図を受け付ける Slack のユーザー ID
	AllowedUsers []string `yaml:"allowedUsers"`
	// AllowedChannels は、メッセージの合図を受け付ける Slack のチャンネル ID（スラッシュコマンドには使わない）。空ならメッセージは受けない
	AllowedChannels []string `yaml:"allowedChannels"`
	// MessagePrefix は、メッセージの合図の先頭に付ける印（例 "!"。「!restart web」）。bot へのメンション（"<@U…>"）も書ける。
	// 空なら、印なしで表のコマンドから始まるメッセージを合図にする
	MessagePrefix string `yaml:"messagePrefix"`
	// MessageTrailers は、投稿する側（Slack のコネクターなど）がメッセージの後ろに足す送信元の文。末尾にちょうど同じ文があれば除いて読む
	MessageTrailers []string `yaml:"messageTrailers"`
	// SlashDisabled なら、スラッシュコマンドでは動かさず、メッセージでの打ち方を返す（messagePrefix と allowedChannels が要る）
	SlashDisabled bool `yaml:"slashDisabled"`
	// Namespace は Workflow を作る名前空間
	Namespace string `yaml:"namespace"`
	// WaitTimeout は Workflow が終わるのを待つ上限（例 "10m"）。空なら 10 分
	WaitTimeout string `yaml:"waitTimeout"`
	// Commands は合図と WorkflowTemplate の表
	Commands []Command `yaml:"commands"`

	waitTimeout time.Duration
}

// Command は 1 つの合図。「<Command> [<Option> [<Value>]] <Target>」を WorkflowTemplate に結びつける。
// 例：command: /restart、option: --force、target: web は「/restart --force web」。
// 値を取るオプション：command: /test、option: --case、value: login、target: web は「/test --case login web」。
// 打たれた値は WorkflowTemplate の名前や引数に入れず、表の中のちょうど同じ組み合わせだけを動かす。
type Command struct {
	Command          string `yaml:"command"`
	Option           string `yaml:"option"`
	Value            string `yaml:"value"`
	Target           string `yaml:"target"`
	WorkflowTemplate string `yaml:"workflowTemplate"`
	Description      string `yaml:"description"`
	// AllowedUsers は、この合図を打てる人を、全体の allowedUsers の中からさらに絞る。空なら絞らない
	AllowedUsers []string `yaml:"allowedUsers"`
}

// String は、スラッシュコマンドで打つときの形
func (c Command) String() string {
	switch {
	case c.Option == "":
		return c.Command + " " + c.Target
	case c.Value == "":
		return c.Command + " " + c.Option + " " + c.Target
	default:
		return c.Command + " " + c.Option + " " + c.Value + " " + c.Target
	}
}

// LoadConfig は YAML の設定を読んで確かめる
func LoadConfig(path string) (*Config, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return nil, fmt.Errorf("設定を読めない: %w", err)
	}
	return ParseConfig(b)
}

// responseURLLifetime は、スラッシュコマンドの返事の URL（response_url）が使える時間。これより長く待つと結果を返せない
const responseURLLifetime = 30 * time.Minute

var mentionPattern = regexp.MustCompile(`^<@[A-Z0-9_]+>$`)

// ParseConfig は YAML の設定を解釈して確かめる
func ParseConfig(b []byte) (*Config, error) {
	var c Config
	if err := yaml.Load(b, &c, yaml.WithKnownFields()); err != nil {
		return nil, fmt.Errorf("設定を解釈できない: %w", err)
	}
	if len(c.AllowedUsers) == 0 {
		return nil, fmt.Errorf("allowedUsers が空（誰の合図も受けない設定は誤り）")
	}
	if c.Namespace == "" {
		return nil, fmt.Errorf("namespace が空")
	}
	if len(c.Commands) == 0 {
		return nil, fmt.Errorf("commands が空")
	}
	if c.prefixIsMention() && !mentionPattern.MatchString(c.MessagePrefix) {
		return nil, fmt.Errorf("messagePrefix のメンションは <@ユーザー ID> の形にする: %q", c.MessagePrefix)
	}
	if strings.HasPrefix(c.MessagePrefix, "/") || strings.ContainsAny(c.MessagePrefix, " \t\r\n") {
		return nil, fmt.Errorf("messagePrefix は空白を含まず、/ で始めない: %q", c.MessagePrefix)
	}
	for _, t := range c.MessageTrailers {
		if strings.TrimSpace(t) == "" {
			return nil, fmt.Errorf("messageTrailers に空の文がある")
		}
	}
	c.waitTimeout = 10 * time.Minute
	if c.WaitTimeout != "" {
		d, err := time.ParseDuration(c.WaitTimeout)
		if err != nil || d <= 0 {
			return nil, fmt.Errorf("waitTimeout を解釈できない: %q", c.WaitTimeout)
		}
		c.waitTimeout = d
	}
	if c.waitTimeout >= responseURLLifetime {
		return nil, fmt.Errorf("waitTimeout は %s より短くする（スラッシュコマンドに結果を返せる時間）: %s", responseURLLifetime, c.waitTimeout)
	}
	if c.SlashDisabled && (c.MessagePrefix == "" || len(c.AllowedChannels) == 0) {
		return nil, fmt.Errorf("slashDisabled には messagePrefix と allowedChannels が要る（どの打ち方でも動かない設定は誤り）")
	}
	// 値を取るオプションは、同じオプションのどの合図でも値を取る（取る・取らないが混ざると、読み方が決まらない）
	for _, cmd := range c.Commands {
		if cmd.Option != "" && cmd.Value == "" && c.valueOptions()[strings.ToLower(cmd.Option)] {
			return nil, fmt.Errorf("オプション %s は、ほかの合図で値を取るので、この合図にも value が要る: %q", cmd.Option, cmd)
		}
	}
	seen := map[string]bool{}
	for _, cmd := range c.Commands {
		if !strings.HasPrefix(cmd.Command, "/") || len(cmd.Command) < 2 {
			return nil, fmt.Errorf("command は / で始める: %q", cmd.Command)
		}
		if cmd.Target == "" || cmd.WorkflowTemplate == "" {
			return nil, fmt.Errorf("合図には target と workflowTemplate が要る: %+v", cmd)
		}
		if cmd.Option != "" && !strings.HasPrefix(cmd.Option, "--") {
			return nil, fmt.Errorf("option は -- で始める: %q", cmd.Option)
		}
		if cmd.Value != "" && cmd.Option == "" {
			return nil, fmt.Errorf("value は option と一緒に書く: %+v", cmd)
		}
		for _, u := range cmd.AllowedUsers {
			if !slices.Contains(c.AllowedUsers, u) {
				return nil, fmt.Errorf("合図 %q の allowedUsers の %q が、全体の allowedUsers にない", cmd, u)
			}
		}
		// 打たれた文と同じ読み方で読んで、自分に戻るかを確かめる（空白や、help などの紛らわしい名前を止める）
		inv, ok := c.parse(cmd.String())
		if !ok || inv.help || !inv.matches(cmd) {
			return nil, fmt.Errorf("打っても読み取れない合図: %q", cmd)
		}
		key := strings.ToLower(cmd.String())
		if seen[key] {
			return nil, fmt.Errorf("合図が重なっている: %q", cmd)
		}
		seen[key] = true
	}
	return &c, nil
}

// Knows は、このスラッシュコマンドが表にあるかを返す
func (c *Config) Knows(command string) bool {
	return slices.ContainsFunc(c.Commands, func(cmd Command) bool { return strings.EqualFold(cmd.Command, command) })
}

// find は、読み取った合図を表から引く
func (c *Config) find(inv invocation) (Command, bool) {
	for _, cmd := range c.Commands {
		if inv.matches(cmd) {
			return cmd, true
		}
	}
	return Command{}, false
}
