# syntax=docker/dockerfile:1

FROM rust:1.99-bookworm AS builder
WORKDIR /app

COPY Cargo.toml build.rs ./
COPY database ./database
COPY resources ./resources
COPY src ./src

RUN cargo build --release --bin discord-doc-bot

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=builder /app/target/release/discord-doc-bot /app/discord-doc-bot
COPY --from=builder /app/resources/views /app/resources/views
RUN mkdir -p /app/storage/app /app/storage/logs

ENV APP_ENV=production \
    APP_DEBUG=false \
    SERVER_HOST=0.0.0.0 \
    SERVER_PORT=8000

EXPOSE 8000

# Map Render/Koyeb PORT -> SERVER_PORT, run forward migrations + seed, then serve HTTP + Interactions
CMD ["sh", "-c", "export SERVER_PORT=${PORT:-${SERVER_PORT:-8000}} && ./discord-doc-bot migrate --force && ./discord-doc-bot bot:seed && exec ./discord-doc-bot"]
