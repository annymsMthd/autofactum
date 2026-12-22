# syntax=docker/dockerfile:1.7

FROM rust:1.92.0-bookworm AS builder
WORKDIR /app
COPY . .
RUN cargo build --locked --release \
    --package autofactum-api \
    --package autofactum-worker

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home autofactum
USER autofactum

FROM runtime AS api
COPY --from=builder /app/target/release/autofactum-api /usr/local/bin/autofactum-api
ENV BIND_ADDR=0.0.0.0:3000
EXPOSE 3000
ENTRYPOINT ["/usr/local/bin/autofactum-api"]

FROM runtime AS worker
COPY --from=builder /app/target/release/autofactum-worker /usr/local/bin/autofactum-worker
ENTRYPOINT ["/usr/local/bin/autofactum-worker"]
