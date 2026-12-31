# slack-workflow-bot

Slack の合図（スラッシュコマンドか、許したチャンネルのメッセージ）を受けて、決めた Argo Workflows の WorkflowTemplate から Workflow を出し、終わったら結果を Slack に返す bot。Slack とは Socket Mode（外向きの WebSocket）でつなぐので、インターネットに入口を開けない。

合図の表・許す人・許すチャンネルは設定の YAML で渡す（環境変数 `CONFIG_FILE`、既定 `/etc/slack-workflow-bot/config.yaml`）。使う側の名前はコードに持たない。

```yaml
allowedUsers: [U0123456789]     # 合図を受け付ける人
allowedChannels: [C0123456789]  # メッセージの合図を受け付けるチャンネル。空ならスラッシュコマンドだけ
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
```

- 合図は「`/コマンド [--オプション] 対象`」。オプションは対象の後ろでもよい。macOS と iOS が `--` を `—` に変えても同じに読む。表に無い組み合わせ・余分な言葉があるときは、何もせずに使い方を返す。
- メッセージの合図は同じ文で、先頭の `/` は無くてもよい（`restart web`）。表のコマンドで始まらないメッセージには、返事もしない。
- 作る Workflow は `spec.workflowTemplateRef.name` だけを持つ。引数もテンプレートも書かないので、使う側はクラスタの ValidatingAdmissionPolicy で bot の作れる Workflow をこの形に限れる。
- 結果の文は WorkflowTemplate が決められる。Workflow の全体の出力（`outputs.parameters` の `globalName`）のうち、名前が `message` で始まるものを名前の順に並べて返す。無ければ成功か失敗かを返す。
- 返事：スラッシュコマンドは打った人にだけ見える返事（`response_url`）、メッセージはそのスレッド。
- 環境変数：`SLACK_BOT_TOKEN`（`xoxb-`、スコープ `commands`・`chat:write`、メッセージも受けるなら `groups:history`）、`SLACK_APP_TOKEN`（`xapp-`、`connections:write`）、`HEALTH_ADDR`（既定 `:8080`。`/livez` と、Slack とつながっているときだけ 200 の `/readyz`）。
- 要る権限：Workflow の `create`・`get`。

```bash
go vet ./... && go test ./...
```

`Dockerfile` は amd64 と arm64 のイメージを作る（基のイメージは digest で固定）。
