FROM rust:1.100-slim-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    cargo build --release --locked -p sabbura-server && cp target/release/sabbura /sabbura

FROM debian:bookworm-slim
COPY --from=build /sabbura /usr/local/bin/sabbura
RUN useradd --uid 10001 --no-create-home sabbura && install -d -o sabbura /data
USER sabbura
ENV PORT=4029 STATE=/data
VOLUME /data
EXPOSE 4029
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s \
  CMD ["bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/$PORT && printf 'GET /api/health HTTP/1.0\\r\\n\\r\\n' >&3 && grep -q ' 200 ' <&3"]
CMD ["sabbura"]
