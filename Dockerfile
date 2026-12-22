# ビルド用。バイナリだけを次のステージに渡す。
# tools/toolbox/Dockerfile と同じタグにする。変えるときは両方。
FROM rust:1.98-bookworm AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

# 実行用。Rust のツールチェインは持ち込まない。
FROM debian:bookworm-slim

COPY --from=builder /src/target/release/sfn-local /usr/local/bin/sfn-local

# 書き込みは行わないので非 root で動かす。
USER nobody
EXPOSE 8083
# --start-interval は Docker 25 から（古いとビルドが失敗する）。実行だけが古い Docker では無視され、最初の確認は
# --interval の後になるので、--interval も既定の 30 秒より短くする。
# --timeout は、healthcheck が自分で諦めて理由を出す 3 秒より長くする。
HEALTHCHECK --interval=5s --timeout=5s --start-period=30s --start-interval=1s \
    CMD ["sfn-local", "healthcheck"]
ENTRYPOINT ["sfn-local"]
