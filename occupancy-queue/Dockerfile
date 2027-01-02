# occupancy-queue（仮の名前）：占有のキューの順番係と入口の道具のイメージ。入れるのは道具だけ。使う側の名前空間・キューの名前は、
# 使う側が引数で渡す。
# 版はすべて固定する：作る段の基のイメージは digest（amd64 と arm64 を含む索引）、Rust の部品は Cargo.lock。
# 作る段は公式の Rust の Alpine の版（C の道具と musl を含む）を、作る先の機械の種類（TARGETPLATFORM）の上で動かす（arm64 は QEMU）。
# ring（TLS の暗号）が C を含むので、交差コンパイルの道具を足さずに、その機械の musl で静的にリンクする。
FROM rust:1.100.1-alpine3.23@sha256:3157e5819a3f58357087727fe303b55d8a135258d965fc99ad6060f33dd870c3 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo test --locked \
 && cargo build --locked --release \
 && mkdir /out && cp target/release/occupancy-queue target/release/occupancy /out/

# 動かす段は何も入っていないイメージに実行ファイルだけを置く（シェルも無い）。root ではない利用者で動かす。
FROM scratch
COPY --from=build /out/occupancy-queue /out/occupancy /usr/local/bin/
USER 65532:65532
