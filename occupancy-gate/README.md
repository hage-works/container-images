# occupancy-gate

Windows の機械の上で動く常駐。占有のキューが受け取り中にした占有者を、クラスタの Lease の注記から読み、人が使ってよい占有のときだけ画面の扉を開ける。扉は、全部のディスプレイを覆う最前面の案内の窓と、低レベルのキーボードフックで、鍵ではない（ほかのプログラムの邪魔をせず、人の操作だけを受け付けない）。Rust と kube-rs・windows-rs で書いている。

| 入っているもの | 版 | 固定のしかた |
| --- | --- | --- |
| `occupancy-gate.exe`（Windows の実行ファイル、x86_64） | このリポジトリのコミット | Cargo.lock |
| 作る段 | GitHub Actions の標準の Windows の実行機（windows-2025）と stable の Rust | 作った回の記録（テストを流した同じ回で作る） |

実行ファイルはコンテナイメージではなく、OCI の成果物として `ghcr.io/<owner>/occupancy-gate` に置く（層は実行ファイル 1 つで、層の digest は実行ファイルの SHA-256）。使う側は manifest の digest で指定し、取った実行ファイルの SHA-256 を層の digest と照らしてから入れ替える。

## 扉の決まり

- 占有者（注記 `<接頭辞>occupancy` の JSON の `uid`・`kind`・`class`・`purpose`・`visibleAt`）が設定の `human` に当たり（種類・目的・クラスがどれも一覧にある）、期限（`visibleAt`）の前なら扉を開ける。それ以外は閉める。
- 期限は、読んだときのクラスタの時刻（応答の Date ヘッダー）からの残りを、機械の進まない時計で数える。機械の壁時計は使わないので、時計がずれても期限は変わらない。
- 30 秒おきに読み、読めない間は閉める。スリープから戻った直後は読み直すまで閉める。
- 復旧：扉を閉めている間でも、理由を書いて「復旧に入る」を押すと、上限の時間（既定 2 時間、機械が動いていた時間で数える）まで開ける。復旧中は注記 `<接頭辞>recovery` を書き、使う側は資源のグループを止める。
- 判定のたびに、注記 `<接頭辞>gate`（「<open|closed> <開けている占有の uid か -> <進まない時計>」）と生存の印 `<接頭辞>agent-seen` を書く。次の占有者は、前の占有の扉が閉まったのを `gate` で確かめてから始められる。
- 占有が無いまま 120 秒たつと機械を眠らせる。眠ってほしいの頼みごと（`<接頭辞>sleep-request` の「<ID> normal|force」）には `<接頭辞>sleep-answer` で答える。

## 設定のファイル

`--dir` の置き場所（既定 `C:\ProgramData\occupancy-gate`。管理者と SYSTEM だけが書き換えられる場所にする）の `occupancy-gate.json`：

```json
{
  "server": "https://192.0.2.1:6443",
  "serverName": "k8s-api.example.invalid",
  "ca": "<クラスタの CA の PEM を base64 にしたもの>",
  "token": "<Lease の get・update だけを持つ ServiceAccount のトークン>",
  "annotationPrefix": "example.invalid/",
  "lease": { "namespace": "machine-power", "name": "machine" },
  "human": { "kinds": ["slack-user"], "purposes": ["use"], "classes": ["U0000000000"] },
  "texts": {
    "machine": "この機械は {class}（{purpose}）が使っています。",
    "closing": "あと {minutes} 分で閉じます。"
  }
}
```

- `texts` は書かなければ、機械の名前も合図も含まない既定の文になる（`machine`・`unreadable`・`closed`・`closing`・`recovery`。`{class}`・`{purpose}`・`{minutes}`・`{reason}` は値に置き換わる）。
- 同じ置き場所に、状態（`occupancy-gate.state.json`）・復旧の記録（`occupancy-gate.recovery.json`）・記録（`occupancy-gate.log`）を書く。

## 使い方

```powershell
# 常駐として動かす（スケジュールのタスクから、ログオンしたユーザーのセッションで、管理者の権限で）
occupancy-gate.exe --dir C:\ProgramData\occupancy-gate
# 1 回だけ読んで判定と、機械の上で集めた値を表示する（何も書かず、眠らせない）
occupancy-gate.exe --dir C:\ProgramData\occupancy-gate --once
# 案内の窓とフックだけを、クラスタに触らずに 10 秒確かめる
occupancy-gate.exe --notice-test 10
# 頼まれた 1 回だけの確かめを 1 度だけ読む（1 分おきのタスクから。頼みが無ければ何もしない）
occupancy-gate.exe --dir C:\ProgramData\occupancy-gate --check-poll
# 確かめの窓・フック・電源・時計の部分だけを、クラスタに触らずに 5 秒流す
occupancy-gate.exe --check-local 5
# 同じく流し、3 秒で F24 を 1 回送って、人の操作として外れる（stop=person）ことを確かめる
occupancy-gate.exe --check-local 20 --press-key-after 3
```

### 頼まれた 1 回だけの確かめ（`--check-poll`）

窓・キーボードフック・電源の要求・時計を、本物の機械の上で確かめる。常駐として動かしっぱなしにはせず、確かめる側が頼んだ 1 回だけ、期限つきで動く。判断は `src/check.rs`（OS に触らない関数）。

- 設定に `"check": {"realLease": {"namespace": "...", "name": "..."}, "image": "ghcr.io/<owner>/occupancy-gate"}` を足す。`realLease` は、機械の占有を表す本物の Lease（読むだけ）。`image` は、頼まれた版に入れ替えるときに取るイメージ。
- 実行ファイルは窓を持たない作り（GUI のサブシステム）なので、1 分おきのタスクから動かしても黒い窓は出ない。端末から流したときは親の端末に表示する（出力を受けるなら `| Out-String` で待つ）。
- 確かめる側は、本物の Lease を自分で持ってから、その注記 `<接頭辞>agent-check-request` に「`<ID> <本物の Lease の持ち主>,<期限の RFC 3339>,<版の digest>`」を書く（lease-lock の `request --answer-lease` と同じ形。答えを読んだら頼む側が消す）。
- `--check-poll` は 1 度だけ読み、次を全部満たしたときだけ始める：同じ ID への答えがまだ無い・期限まで 60 秒以上 600 秒以下・本物の Lease を頼みの持ち主が持っている・キーボードとマウスの操作が 10 分無い・コントローラーの入力が無い・動いている版が頼まれた版と同じ（置き場所の `occupancy-gate.digest`）。
- 始める前に、自分の Lease の注記 `<接頭辞>agent-check-answer` に「`<ID> started`」を書く。書けなければ始めない。途中で落ちても、同じ ID では二度と始めない。
- 窓とフックを出し、電源の要求を持つのは 20 秒まで（期限が近ければ期限まで）。キーかマウスかコントローラーの操作があった・本物の Lease の持ち主か頼みが変わった・読めなくなった・期限が来た、のどれかで、その場で外す。眠らせる処理は呼ばない。
- 終わったら「`<ID> passed|failed|stopped stop=... covered=... hook=... removed=... power=... clock=...`」を書く。版が違えば「`<ID> update <digest>`」を書き、置き場所の `Update-OccupancyGate.ps1`（使う側が置く。`-Dir`・`-Image`・`-Digest`・`-WaitPid` を受ける）を窓なしで立てて、終了コード 3 で終わる。入れ替えた次の回に始める。

## 確かめ方

```bash
cd occupancy-gate && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

扉の判定・引き継ぎ・電源まわりの決まりは OS に触らない関数で、Linux でも単体テストが流れる。窓・フック・電源・時計・イベントログ（`src/win`）は、GitHub Actions の Windows の実行機と実機で確かめる。
