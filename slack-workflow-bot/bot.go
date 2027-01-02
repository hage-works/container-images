package main

import (
	"context"
	"fmt"
	"log/slog"
	"slices"
	"strings"
)

// Replier は合図への返事を Slack に送る（スラッシュコマンドは response_url、メッセージはそのスレッド）
type Replier interface {
	Reply(ctx context.Context, text string) error
}

// Bot は合図を受けて、決めた WorkflowTemplate から Workflow を出し、結果を返す
type Bot struct {
	Config    *Config
	Submitter Submitter
	Log       *slog.Logger
}

// Handle は 1 つの合図を処理する。この bot あてでない・許していないメッセージには、何もしない（返事もしない）。
func (b *Bot) Handle(ctx context.Context, req Request, r Replier) {
	text := req.Text
	if req.Source == SourceMessage {
		var isCommand bool
		if text, isCommand = b.Config.messageCommand(text); !isCommand {
			if cmd, old := b.Config.oldStyle(req.Text); old && b.Config.Authorized(req) {
				b.replyOldStyle(ctx, r, cmd)
			}
			return
		}
	}
	inv, ok := b.Config.parse(text)
	// bot へのメンションで始まるメッセージは、bot あてと分かっているので、知らない合図にも使い方を返す
	mentioned := req.Source == SourceMessage && b.Config.prefixIsMention()
	if !b.Config.Knows(inv.command) && !mentioned {
		return
	}
	if !b.Config.Authorized(req) {
		b.Log.Warn("許していない合図を無視した", "source", req.Source, "user", req.User, "channel", req.Channel)
		if req.Source == SourceSlash {
			b.reply(ctx, r, "この合図は受け付けていません。")
		}
		return
	}
	if req.Source == SourceSlash && b.Config.SlashDisabled {
		if cmd, found := b.Config.find(inv); ok && found {
			b.replyOldStyle(ctx, r, cmd)
			return
		}
		b.reply(ctx, r, "スラッシュコマンドは、古い書き方なので使えません。何もしていません。\n"+b.help())
		return
	}
	if (ok && inv.help && b.Config.Knows(inv.command)) || (mentioned && (text == "" || strings.EqualFold(text, "help") || strings.EqualFold(text, "--help"))) {
		b.reply(ctx, r, b.help())
		return
	}
	cmd, found := b.Config.find(inv)
	if ok && !found && inv.value != "" {
		// 値を取るオプションの組み合わせが表に無い：同じコマンドとオプションで打てる組み合わせだけを返す（何も流さない）
		b.Log.Warn("表に無い組み合わせを断った", "source", req.Source, "user", req.User, "text", fmt.Sprintf("%+q", req.Text))
		b.reply(ctx, r, fmt.Sprintf("「%s」という組み合わせはありません。何もしていません。\n%s", strings.Join(strings.Fields(text), " "), b.choices(inv)))
		return
	}
	if !ok || !found {
		// 受け取ったままの文を残す（見えない文字や空白の違いを、後から確かめられるように）
		b.Log.Warn("知らない合図を断った", "source", req.Source, "user", req.User, "text", fmt.Sprintf("%+q", req.Text))
		b.reply(ctx, r, fmt.Sprintf("「%s」という合図はありません。何もしていません。\n%s", strings.Join(strings.Fields(text), " "), b.help()))
		return
	}
	if len(cmd.AllowedUsers) > 0 && !slices.Contains(cmd.AllowedUsers, req.User) {
		b.Log.Warn("この人には許していない合図を断った", "command", cmd.String(), "user", req.User)
		b.reply(ctx, r, fmt.Sprintf("%s は、あなたのアカウントでは使えません。何もしていません。", b.Config.typed(cmd)))
		return
	}
	b.Log.Info("合図を受けた", "command", cmd.String(), "template", cmd.WorkflowTemplate, "source", req.Source, "user", req.User)
	wf, err := b.Submitter.Submit(ctx, cmd)
	if err != nil {
		b.Log.Error("Workflow を出せなかった", "command", cmd.String(), "err", err)
		b.reply(ctx, r, fmt.Sprintf("%s：Workflow を出せませんでした（%v）", label(cmd), err))
		return
	}
	b.reply(ctx, r, fmt.Sprintf("%s：受け付けました。終わったら知らせます。（%s）", label(cmd), wf))

	waitCtx, cancel := context.WithTimeout(ctx, b.Config.waitTimeout)
	defer cancel()
	res, err := b.Submitter.Wait(waitCtx, wf)
	switch {
	case err != nil:
		b.reply(ctx, r, fmt.Sprintf("%s：Workflow %s は %s たっても終わっていません（状態 %s）。", label(cmd), wf, b.Config.waitTimeout, phaseOr(res.Phase)))
	case res.Text != "":
		b.reply(ctx, r, res.Text)
	case res.Succeeded():
		b.reply(ctx, r, fmt.Sprintf("%s：Workflow %s が成功しました。", label(cmd), wf))
	default:
		b.reply(ctx, r, fmt.Sprintf("%s：Workflow %s は %s で終わりました。%s", label(cmd), wf, res.Phase, res.Message))
	}
	b.Log.Info("Workflow が終わった", "workflow", wf, "phase", res.Phase, "err", err)
}

// choices は、同じコマンドとオプションで打てる組み合わせの一覧
func (b *Bot) choices(inv invocation) string {
	var s strings.Builder
	s.WriteString("打てる組み合わせ：")
	for _, cmd := range b.Config.Commands {
		if strings.EqualFold(cmd.Command, inv.command) && strings.EqualFold(cmd.Option, inv.option) {
			fmt.Fprintf(&s, "\n• %s：%s", b.Config.typed(cmd), cmd.Description)
		}
	}
	return s.String()
}

func (b *Bot) help() string {
	var s strings.Builder
	s.WriteString("使える合図：")
	for _, cmd := range b.Config.Commands {
		fmt.Fprintf(&s, "\n• %s：%s", b.Config.typed(cmd), cmd.Description)
	}
	if b.Config.prefixIsMention() {
		fmt.Fprintf(&s, "\n• %s `help`：この一覧を出す", b.Config.MessagePrefix)
	}
	if !b.Config.SlashDisabled && len(b.Config.AllowedChannels) > 0 && b.Config.MessagePrefix != "" {
		fmt.Fprintf(&s, "\nメッセージで打つときは、`/` の代わりに %s を先頭に付けます。", prefixLabel(b.Config.MessagePrefix))
	}
	return s.String()
}

func (b *Bot) replyOldStyle(ctx context.Context, r Replier, cmd Command) {
	b.reply(ctx, r, fmt.Sprintf("それは古い書き方なので、何もしていません。%s と打ってください。", b.Config.typed(cmd)))
}

func (b *Bot) reply(ctx context.Context, r Replier, text string) {
	if err := r.Reply(ctx, text); err != nil {
		b.Log.Error("Slack に返事を送れなかった", "err", err)
	}
}

// prefixLabel は、使い方に出す印の書き方（メンションは、Slack が名前に変えて見せるよう、コードの書式にしない）
func prefixLabel(prefix string) string {
	if strings.HasPrefix(prefix, "<@") {
		return prefix + " "
	}
	return "`" + prefix + "`"
}

func label(cmd Command) string {
	if cmd.Description != "" {
		return cmd.Description
	}
	return cmd.String()
}

func phaseOr(p string) string {
	if p == "" {
		return "不明"
	}
	return p
}
