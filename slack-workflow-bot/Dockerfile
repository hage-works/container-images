# slack-workflow-bot のイメージ。Go の静的なバイナリを、シェルのない distroless（nonroot）に置く。
# 基のイメージは digest で固定する（multi-arch の index の digest。amd64 と arm64 の両方を指す）。
FROM --platform=$BUILDPLATFORM golang:1.27.5-bookworm@sha256:d545147393d9f53226bb60624f0f53a6173493c9d3eb456ec800e15b9152036e AS build
ARG TARGETOS
ARG TARGETARCH
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY *.go ./
RUN go test ./... \
 && CGO_ENABLED=0 GOOS=${TARGETOS} GOARCH=${TARGETARCH} go build -trimpath -ldflags="-s -w" -o /out/slack-workflow-bot .

FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab
COPY --from=build /out/slack-workflow-bot /slack-workflow-bot
USER nonroot:nonroot
ENTRYPOINT ["/slack-workflow-bot"]
