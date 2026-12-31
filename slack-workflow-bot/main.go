// slack-workflow-bot は、Slack の合図（スラッシュコマンドか、許したチャンネルのメッセージ）を受けて、
// 決めた Argo Workflows の WorkflowTemplate から Workflow を出し、終わったら結果を Slack に返す。
// Slack とは Socket Mode（外向きの WebSocket）でつなぐので、インターネットに入口を開けない。
//
// 環境変数：
//
//	SLACK_BOT_TOKEN   bot のトークン（xoxb-）
//	SLACK_APP_TOKEN   アプリのトークン（xapp-、connections:write）
//	CONFIG_FILE       設定の YAML（既定 /etc/slack-workflow-bot/config.yaml）
//	HEALTH_ADDR       ヘルスチェックの待ち受け（既定 :8080。/livez と /readyz）
package main

import (
	"context"
	"errors"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/slack-go/slack"
	"github.com/slack-go/slack/slackevents"
	"github.com/slack-go/slack/socketmode"
	"k8s.io/client-go/dynamic"
	"k8s.io/client-go/rest"
)

func main() {
	log := slog.New(slog.NewJSONHandler(os.Stdout, nil))
	if err := run(log); err != nil {
		log.Error("終了する", "err", err)
		os.Exit(1)
	}
}

func run(log *slog.Logger) error {
	cfgPath := envOr("CONFIG_FILE", "/etc/slack-workflow-bot/config.yaml")
	cfg, err := LoadConfig(cfgPath)
	if err != nil {
		return err
	}
	botToken, appToken := os.Getenv("SLACK_BOT_TOKEN"), os.Getenv("SLACK_APP_TOKEN")
	if botToken == "" || appToken == "" {
		return errors.New("SLACK_BOT_TOKEN と SLACK_APP_TOKEN が要る")
	}

	restCfg, err := rest.InClusterConfig()
	if err != nil {
		return err
	}
	dyn, err := dynamic.NewForConfig(restCfg)
	if err != nil {
		return err
	}

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	api := slack.New(botToken, slack.OptionAppLevelToken(appToken))
	client := socketmode.New(api)
	bot := &Bot{Config: cfg, Submitter: &KubeSubmitter{Client: dyn, Namespace: cfg.Namespace}, Log: log}

	var connected atomic.Bool
	go serveHealth(ctx, log, envOr("HEALTH_ADDR", ":8080"), &connected)
	go dispatch(ctx, log, client, api, bot, &connected)

	log.Info("Slack に Socket Mode でつなぐ", "commands", len(cfg.Commands))
	// つなぎ直しに失敗すると RunContext がエラーで戻る。プロセスを終え、Kubernetes に起こし直してもらう
	if err := client.RunContext(ctx); err != nil && !errors.Is(err, context.Canceled) {
		return err
	}
	return nil
}

// dispatch は Socket Mode のイベントを受けて、確認（ack）を返し、合図を Bot に渡す
func dispatch(ctx context.Context, log *slog.Logger, client *socketmode.Client, api *slack.Client, bot *Bot, connected *atomic.Bool) {
	for {
		select {
		case <-ctx.Done():
			return
		case evt, ok := <-client.Events:
			if !ok {
				return
			}
			switch evt.Type {
			case socketmode.EventTypeConnected:
				connected.Store(true)
				log.Info("つながった")
			case socketmode.EventTypeConnecting, socketmode.EventTypeConnectionError, socketmode.EventTypeDisconnect:
				connected.Store(false)
				log.Info("接続の状態", "type", evt.Type)
			case socketmode.EventTypeInvalidAuth:
				connected.Store(false)
				log.Error("トークンが無効")
			case socketmode.EventTypeSlashCommand:
				cmd, ok := evt.Data.(slack.SlashCommand)
				if evt.Request != nil {
					_ = client.Ack(*evt.Request)
				}
				if !ok || !bot.Config.Knows(cmd.Command) {
					continue
				}
				req := Request{Source: SourceSlash, User: cmd.UserID, Channel: cmd.ChannelID, Text: cmd.Command + " " + cmd.Text}
				go bot.Handle(ctx, req, &webhookReplier{url: cmd.ResponseURL})
			case socketmode.EventTypeEventsAPI:
				if evt.Request != nil {
					_ = client.Ack(*evt.Request)
				}
				ev, ok := evt.Data.(slackevents.EventsAPIEvent)
				if !ok || ev.Type != slackevents.CallbackEvent {
					continue
				}
				msg, ok := ev.InnerEvent.Data.(*slackevents.MessageEvent)
				// 編集・削除・bot の投稿（自分の返事を含む）は合図にしない
				if !ok || msg.SubType != "" || msg.BotID != "" {
					continue
				}
				ts := msg.ThreadTimeStamp
				if ts == "" {
					ts = msg.TimeStamp
				}
				req := Request{Source: SourceMessage, User: msg.User, Channel: msg.Channel, Text: msg.Text}
				go bot.Handle(ctx, req, &threadReplier{api: api, channel: msg.Channel, ts: ts})
			}
		}
	}
}

// webhookReplier はスラッシュコマンドの response_url に返す（本人にだけ見える返事）
type webhookReplier struct{ url string }

func (w *webhookReplier) Reply(ctx context.Context, text string) error {
	return slack.PostWebhookContext(ctx, w.url, &slack.WebhookMessage{Text: text, ResponseType: slack.ResponseTypeEphemeral})
}

// threadReplier はメッセージのスレッドに返す
type threadReplier struct {
	api     *slack.Client
	channel string
	ts      string
}

func (t *threadReplier) Reply(ctx context.Context, text string) error {
	_, _, err := t.api.PostMessageContext(ctx, t.channel, slack.MsgOptionText(text, false), slack.MsgOptionTS(t.ts))
	return err
}

// serveHealth は /livez（プロセスが動いている）と /readyz（Slack とつながっている）を返す
func serveHealth(ctx context.Context, log *slog.Logger, addr string, connected *atomic.Bool) {
	mux := http.NewServeMux()
	mux.HandleFunc("/livez", func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusOK) })
	mux.HandleFunc("/readyz", func(w http.ResponseWriter, _ *http.Request) {
		if connected.Load() {
			w.WriteHeader(http.StatusOK)
			return
		}
		w.WriteHeader(http.StatusServiceUnavailable)
	})
	srv := &http.Server{Addr: addr, Handler: mux, ReadHeaderTimeout: 5 * time.Second}
	go func() {
		<-ctx.Done()
		_ = srv.Close()
	}()
	if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Error("ヘルスチェックの待ち受けに失敗した", "err", err)
	}
}

func envOr(key, def string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return def
}
