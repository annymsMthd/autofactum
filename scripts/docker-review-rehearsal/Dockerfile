FROM node:24.9.0-slim AS ca
FROM debian:bookworm-slim AS base
COPY --from=ca /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN sed -i 's|http://deb.debian.org|https://deb.debian.org|g' /etc/apt/sources.list.d/debian.sources \
    && apt-get -o APT::Update::Error-Mode=any update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
FROM base AS api
COPY autofactum-api /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/autofactum-api"]

FROM base AS worker
RUN apt-get -o APT::Update::Error-Mode=any update \
    && apt-get install -y --no-install-recommends git tesseract-ocr tesseract-ocr-eng \
    && rm -rf /var/lib/apt/lists/*
COPY autofactum-worker /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/autofactum-worker"]
