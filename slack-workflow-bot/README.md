# slack-workflow-bot

Slack の合図（スラッシュコマンドか、許したチャンネルのメッセージ）を受けて、決めた Argo Workflows の WorkflowTemplate から Workflow を出し、終わったら結果を Slack に返す bot。Slack とは Socket Mode（外向きの WebSocket）でつなぐので、インターネットに入口を開けない。

合図の表・許す人・許すチャンネルは設定の YAML で渡す（環境変数 `CONFIG_FILE`、既定 `/etc/slack-workflow-bot/config.yaml`）。使う側の名前はコードに持たない。

```yaml
allowedUsers: [U0123456789]     # 合図を受け付ける人
allowedChannels: [C0123456789]  # メッセージの合図を受け付けるチャンネル。空ならスラッシュコマンドだけ
messagePrefix: "!"              # メッセージの合図の先頭に付ける印。空なら印なし。bot へのメンション（"<@U…>"）も書ける
messageTrailers: ["*Sent using* Example"] # 投稿する側がメッセージの後ろに足す送信元の文。末尾にちょうど同じ文があれば除いて読む
slashDisabled: false            # true なら、スラッシュコマンドでは動かさず、メッセージでの打ち方を返す
namespace: jobs                 # Workflow を作る名前空間
waitTimeout: 10m                # Workflow が終わるのを待つ上限（30 分より短くする）
commands:
  - command: /restart
    target: web
    workflowTemplate: restart-web
    description: web を再起動する
  - command: /restart
    option: --force
    target: web
    workflowTemplate: restart-web-force
    description: web をすぐ再起動する
    allowedUsers: [U0123456789] # この合図だけ、打てる人をさらに絞る
  - command: /test
    option: --case
    value: login                # 値を取るオプション。打たれた値は、この表のちょうど同じ組み合わせを引くことにだけ使う
    target: web
    workflowTemplate: test-login-web
    description: web のログインを試す
```

- 値を取るオプション（`value` を書いた合図のオプション）は、すぐ後ろの言葉を値として読む（`/test --case login web`）。同じオプションは、どの合図でも値を取るように書く。打たれた値は WorkflowTemplate の名前にも引数にも入れず、表のちょうど同じ組み合わせだけを動かす。表に無い値なら、同じコマンドとオプションで打てる組み合わせの一覧を返し、何も動かさない。
- 合図は「`/コマンド [--オプション [値]] 対象`」。オプションは対象の後ろでもよい。macOS と iOS が `--` を `—` に変えても同じに読む。表に無い組み合わせ・余分な言葉があるときは、何もせずに使い方を返す。
- メッセージの合図は、`/` の代わりに `messagePrefix` を付けた同じ文（`!restart web`）。Slack のコネクターなどが後ろに足す送信元の文は、`messageTrailers` に書いたものだけを末尾から除く（言葉は言語の設定で変わる。前の空白や改行の違いは見ない）。ほかの余分な言葉は、2 行目以降でも捨てずに読むので、合図にならず、使い方を返す。断った文は、受け取ったままの形でログに残す。全角の `！` も同じに読む。印と表のコマンドで始まらないメッセージには、返事もしない。印がメンションなら bot あてと分かるので、知らない合図には使い方を返す。`help` かメンションだけでも使い方を返す。
- 印を付け忘れたメッセージが、表の合図とちょうど同じ文（`restart web`）なら、何も動かさずに正しい打ち方を返す。`slashDisabled` のときのスラッシュコマンドも同じ。
- 作る Workflow は `spec.workflowTemplateRef.name` だけを持つ。引数もテンプレートも書かないので、使う側はクラスタの ValidatingAdmissionPolicy で bot の作れる Workflow をこの形に限れる。
- 結果の文は WorkflowTemplate が決められる。Workflow の全体の出力（`outputs.parameters` の `globalName`）のうち、名前が `message` で始まるものを名前の順に並べて返す。無ければ成功か失敗かを返す。
- 返事：スラッシュコマンドは打った人にだけ見える返事（`response_url`）、メッセージはそのスレッド。
- 環境変数：`SLACK_BOT_TOKEN`（`xoxb-`、スコープ `commands`・`chat:write`、メッセージも受けるなら、公開チャンネルは `channels:history`、非公開チャンネルは `groups:history`）、`SLACK_APP_TOKEN`（`xapp-`、`connections:write`）、`HEALTH_ADDR`（既定 `:8080`。`/livez` と、Slack とつながっているときだけ 200 の `/readyz`）。
- 要る権限：Workflow の `create`・`get`。

```bash
go vet ./... && go test ./...
```

`Dockerfile` は amd64 と arm64 のイメージを作る（基のイメージは digest で固定）。
