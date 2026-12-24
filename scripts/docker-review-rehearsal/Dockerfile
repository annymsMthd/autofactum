ARG WORKER_RUNTIME=autofactum-docker-review-runtime:local
FROM debian:bookworm-slim AS api
COPY autofactum-api /usr/local/bin/
COPY ui /opt/autofactum/ui
ENTRYPOINT ["/usr/local/bin/autofactum-api"]

# Trusted local image with /bin/sh, git, tesseract and English data;
# dependency preparation is deliberately outside the offline rehearsal.
FROM ${WORKER_RUNTIME} AS worker
COPY autofactum-worker /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/autofactum-worker"]
