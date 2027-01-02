# 作業場の中で、bash が利用者 mdc として動かす。du-et-yourself を取り、いつものテストが全部通るまでを確かめる。
set -euo pipefail
node --version; pnpm --version; redis-server --version
cd /workspace
git clone --quiet --depth 1 https://github.com/hage-works/du-et-yourself
cd du-et-yourself
pnpm install --frozen-lockfile
pnpm run check
redis-server --port 6399 --daemonize yes --dir /tmp --appendonly yes
TEST_REDIS_URL=redis://127.0.0.1:6399 TEST_REDIS_SERVER=/usr/local/bin/redis-server pnpm --recursive run test
