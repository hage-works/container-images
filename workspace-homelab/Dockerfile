# AI の Bot が、Ansible・Go・Kubernetes の定義が入ったリポジトリを直して確かめる作業場。MDC のベースに、仕事で使う道具だけを足す。SSH の入口は devcontainer.json の Feature。
# 道具は、それぞれの公式の配布物から digest かハッシュで決めて入れる。SSH で入ったときの PATH にそのまま入る /usr/local/bin に置く。
FROM node:24.24.0-bookworm-slim@sha256:57701ab7c5e907b8a28c043c4ae5dad66156fc2016bc05602f07d688cf2c0202 AS node
FROM golang:1.27.1-bookworm@sha256:8d48e12ec56735e9358640898b9d9b9fcca110612ed8a5567438c0a1baa24e66 AS go
FROM python:3.14-slim-bookworm@sha256:4d84f2ac464feeb211ba2fdc3e8766446938404b01ab71b16171404119d20b85 AS python
COPY requirements.txt /tmp/
RUN pip install --no-cache-dir --require-hashes --requirement /tmp/requirements.txt

FROM ghcr.io/monolithic-dev-container/base@sha256:9f9b36f3579056e0c5b57cd64f0e4b742829cc8a34706cf23aa7d9b27239ab42
USER root
COPY --from=python /usr/local /usr/local
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
COPY --from=go /usr/local/go /usr/local/go
ARG TARGETARCH
RUN ldconfig \
 && ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
 && ln -s ../go/bin/go ../go/bin/gofmt /usr/local/bin/ \
 && case "${TARGETARCH:-$(dpkg --print-architecture)}" in \
      amd64) arch=amd64 sum=cb9e31198d3f63b44848bd0afc4c8efc56e6cfef9c93a4a39a211940e6decd61 ;; \
      arm64) arch=arm64 sum=9867b76482cfc6d25b546abc1d2b5a32bd137505aba640649b4b378f64f6d68f ;; \
      *) exit 1 ;; \
    esac \
 && curl -fsSL --retry 3 -o /tmp/kustomize.tar.gz "https://github.com/kubernetes-sigs/kustomize/releases/download/kustomize%2Fv5.8.3/kustomize_v5.8.3_linux_${arch}.tar.gz" \
 && echo "${sum}  /tmp/kustomize.tar.gz" | sha256sum --check --quiet \
 && tar -xzf /tmp/kustomize.tar.gz -C /usr/local/bin kustomize \
 && rm /tmp/kustomize.tar.gz
# 作業フォルダー。Pod では、ここに空のボリュームを付ける
RUN install --directory --owner mdc --group mdc /workspace
