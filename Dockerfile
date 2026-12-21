FROM rust:1.85-bookworm AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends libsqlite3-dev pkg-config && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml ./
COPY crates ./crates
RUN cargo build --release --bin brmplayer

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates libsqlite3-0 ffmpeg python3 python3-pip curl unzip \
    && curl -L https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp -o /usr/local/bin/yt-dlp \
    && chmod +x /usr/local/bin/yt-dlp \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 1000 brm && mkdir -p /music /data && chown brm:brm /music /data
COPY --from=builder /app/target/release/brmplayer /usr/local/bin/brmplayer

USER brm
ENV BRM_MODE=server \
    BRM_HOST=0.0.0.0 \
    BRM_PORT=3010 \
    BRM_OUTPUT_DIR=/music \
    BRM_DATA_DIR=/data

VOLUME ["/music", "/data"]
EXPOSE 3010
ENTRYPOINT ["/usr/local/bin/brmplayer"]
