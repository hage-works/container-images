# AI の Bot が TypeScript のリポジトリを直してテストする作業場。MDC のベースに、仕事で使う道具だけを足す。SSH の入口は devcontainer.json の Feature。
# 道具は、それぞれの公式のイメージから digest で決めて写す。SSH で入ったときの PATH にそのまま入る /usr/local/bin に置く。
FROM node:26.15.1-bookworm-slim@sha256:91800df00693b328158b9ed5ed77eb28d63afdba500fed37789eed57dc17e214 AS node
FROM redis:8.2.13-bookworm@sha256:af882a19a8c1a631440473ac3442aa399d0c3440a8f2634e74f3e8926d8038a8 AS redis

FROM ghcr.io/monolithic-dev-container/base@sha256:9f9b36f3579056e0c5b57cd64f0e4b742829cc8a34706cf23aa7d9b27239ab42
USER root
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
 && /usr/local/bin/node /usr/local/bin/npm install --global --no-audit --no-fund pnpm@12.31.0
COPY --from=redis /usr/local/bin/redis-server /usr/local/bin/redis-cli /usr/local/bin/
# 作業フォルダー。Pod では、ここに空のボリュームを付ける
RUN install --directory --owner mdc --group mdc /workspace
