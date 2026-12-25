# syntax=docker/dockerfile:1.7

FROM node:22-bookworm-slim AS frontend-builder
WORKDIR /app/frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

FROM rust:1.92.0-bookworm AS builder
WORKDIR /app
COPY . .
RUN cargo build --locked --release \
    --package autofactum-api \
    --package autofactum-worker \
    --package autofactum-script-runner

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home autofactum
USER autofactum

FROM runtime AS api
COPY --from=builder /app/target/release/autofactum-api /usr/local/bin/autofactum-api
COPY --from=builder /app/target/release/autofactum-migrate /usr/local/bin/autofactum-migrate
COPY --from=frontend-builder /app/frontend/dist /opt/autofactum/ui
ENV BIND_ADDR=0.0.0.0:3000
EXPOSE 3000
ENTRYPOINT ["/usr/local/bin/autofactum-api"]

FROM runtime AS worker
COPY --from=builder /app/target/release/autofactum-worker /usr/local/bin/autofactum-worker
ENTRYPOINT ["/usr/local/bin/autofactum-worker"]

FROM debian:bookworm-slim AS script-runner-runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends bash ca-certificates curl python3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10002 --create-home runner
USER runner

FROM script-runner-runtime AS script-runner
COPY --from=builder /app/target/release/autofactum-script-runner /usr/local/bin/autofactum-script-runner
ENV BIND_ADDR=0.0.0.0:4000
EXPOSE 4000
ENTRYPOINT ["/usr/local/bin/autofactum-script-runner"]
