# container-images

汎用のコンテナイメージを作り、GitHub Container Registry（GHCR）に公開する。イメージごとにディレクトリを分け、GitHub Actions が amd64 と arm64 のイメージを作る。

| イメージ | ディレクトリ | 何か |
| --- | --- | --- |
| `ghcr.io/hage-works/cucumber-ansible` | [cucumber-ansible/](cucumber-ansible/) | cucumber-js のステップから `ansible-playbook` を呼ぶシナリオを流す道具 |
| `ghcr.io/hage-works/cluster-show` | [cluster-show/](cluster-show/) | Kubernetes のクラスタの今の様子（ノード・Pod・Argo CD・Workflow の結果）を、読むだけで人が読む短い文にする道具 |
| `ghcr.io/hage-works/lease-lock` | [lease-lock/](lease-lock/) | Kubernetes の Lease 1 つを持ち主が 1 人だけの権利として取る・手放す・見張る道具と、Wake on LAN のマジックパケットを送る道具 |
| `ghcr.io/hage-works/occupancy-keeper` | [occupancy-keeper/](occupancy-keeper/) | 占有のキューの 1 つのグループ（1 つの機械）の資源の係。占有者を機械の常駐が読む Lease に写し、占有に合わせて起こす・眠らせる |
| `ghcr.io/hage-works/occupancy-queue` | [occupancy-queue/](occupancy-queue/) | 占有のキュー（CRD）の順番係と入口の道具（仮の名前）。資源ごとの占有の申し込みを 1 本のキューに並べ、1 つの資源を持てるのは 1 人だけにする |
| `ghcr.io/hage-works/occupancy-gate` | [occupancy-gate/](occupancy-gate/) | Windows の機械の上の常駐。占有のキューの受け取り中の占有者を Lease から読み、人が使ってよい占有のときだけ画面の扉を開ける（コンテナイメージではなく、実行ファイル 1 つの OCI の成果物） |
| `ghcr.io/hage-works/slack-workflow-bot` | [slack-workflow-bot/](slack-workflow-bot/) | Slack の合図を受けて、決めた WorkflowTemplate から Argo Workflows の Workflow を出し、結果を返す bot（Socket Mode） |
| `ghcr.io/hage-works/workspace-typescript` | [workspace-typescript/](workspace-typescript/) | AI の Bot が TypeScript のリポジトリを直してテストする作業場。Node.js・pnpm・Redis |
| `ghcr.io/hage-works/workspace-homelab` | [workspace-homelab/](workspace-homelab/) | AI の Bot が Ansible・Go・Kubernetes の定義のリポジトリを直して確かめる作業場。Ansible・ansible-lint・Go・Node.js・kustomize |

## 決まり

- イメージに入れるのは道具だけ。使う側のシナリオ・設定・秘密・名前（名前空間・注記の接頭辞・機械の名前など）は入れず、引数で渡す。
- 使う側の勤務先などを特定できる名前は、ファイル・コミットのメッセージ・pull request に書かない。Actions の leak-check が確かめる（下の「漏えいの確かめ」）。
- 版はすべて固定する（基のイメージは digest、言語のパッケージはロックファイル）。
- 使う側は、タグではなく digest で指定する。digest は Actions の実行の概要（Summary）に出る。
- `main` への push で `sha-<短いハッシュ>` と `main` のタグ、`<イメージ>/v<版>` のタグの push で `<版>` のタグを付けて置く。pull request では作るだけで置かない。

## イメージを足すとき

1. `<イメージ名>/Dockerfile` を作る。
2. `.github/workflows/cucumber-ansible.yml` を写して、名前と `paths`・`context`・`IMAGE` を変える。
3. 初めて置かれたら、パッケージの設定で公開にする（下の「初回だけ」）。

## 作業場のイメージ（workspace-*）

[Du et Yourself](https://github.com/hage-works/du-et-yourself) などが、会話ごとに Kubernetes から借りる Pod のイメージ。[MDC](https://github.com/monolithic-dev-container/images) のベースに、SSH の入口（MDC の Feature `sshd`）と、その種類の仕事で使う道具だけを足す。

- **中にないもの**：鍵、リポジトリの中身、個人や組織の設定。鍵は、Pod の Secret から渡す。
- **Pod に要るもの**：環境変数 `UNAME=mdc`・`GNAME=mdc`・`MDC_REPO_ROOT=workspace`・`MDC_SSHD_PORT`・`PROCESS_COMPOSE_PORT`、ホスト鍵（`/etc/mdc-sshd-host-keys/ssh_host_ed25519_key`）、入ってよい公開鍵（`/etc/mdc-sshd/authorized_keys`）。コンテナは root で始め、利用者 `mdc`（UID 10000）で入る。`allowPrivilegeEscalation: false` で動く。
- **確かめ方**：`./test-workspace.sh <イメージ> workspace-<種類>/check.sh`。Pod と同じ条件で動かし、SSH で入って、その種類の仕事を 1 つ通す。
- **種類を足すとき**：`workspace-<種類>/` を写し、`workspaces.yml` の `kind` に足す。

## 初回だけ：パッケージを公開にする

GHCR に初めて置いたパッケージは非公開になる。GitHub の organization の Packages からパッケージを開き、Package settings の Danger Zone の Change visibility で Public にする。

## 漏えいの確かめ

[leak-check](.github/workflows/leak-check.yml) が、push と pull request のたびに、ファイル・コミットのメッセージ・pull request の題と本文に禁止の語が無いか確かめる。語はリポジトリに書かず、Actions の Secret `LEAK_CHECK_PATTERNS`（1 行に 1 つの拡張正規表現、大文字と小文字は区別しない）だけから渡す。当たったときも語や行の中身は出さず、ファイルと行の番号、コミットの短いハッシュだけを出す。Secret が無いと失敗する。

## ライセンス

[MIT](LICENSE)
