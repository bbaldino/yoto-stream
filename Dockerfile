# yoto-stream image: the server plus Piper and ffmpeg. Build from the repo root:
#   docker build -t yoto-stream .

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p server \
    && cp target/release/yoto-stream /yoto-stream

# Python only because Piper ships as a Python package (piper-tts).
FROM python:3.13-slim-bookworm
RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && pip install --no-cache-dir piper-tts==1.9.0 \
    && python -m piper.download_voices en_US-lessac-medium --data-dir /models
COPY --from=build /yoto-stream /usr/local/bin/yoto-stream
COPY docker/config.toml /config/config.toml
ENV YOTO_STREAM_CONFIG=/config/config.toml \
    RUST_LOG=info
USER 65532:65532
EXPOSE 8790
HEALTHCHECK --interval=60s --timeout=5s --start-period=10s \
    CMD ["python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:8790/healthz', timeout=4)"]
ENTRYPOINT ["/usr/local/bin/yoto-stream"]
