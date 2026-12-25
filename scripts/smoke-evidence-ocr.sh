#!/usr/bin/env bash
# Opt-in, synthetic-only smoke test. Never starts the Worker or connects to services.
set -euo pipefail
cd "$(dirname "$0")/.."

messages=$(mktemp)
trap 'rm -f "$messages"' EXIT
cargo test --locked --offline -p autofactum-worker --lib \
    --no-run --message-format=json > "$messages"
binary=$(python3 - "$messages" <<'PY'
import json
import sys

with open(sys.argv[1]) as messages:
    artifacts = [json.loads(line) for line in messages]
[executable] = [
    a["executable"] for a in artifacts
    if a["reason"] == "compiler-artifact" and a["target"]["name"] == "autofactum_worker"
    and a["profile"]["test"] and a["executable"]
]
print(executable)
PY
)

# Bootstrap HTTPS from an existing Debian-based image with a distro CA bundle.
# The Docker build context is only this inline Dockerfile, not the checkout.
image=autofactum-issue80-ocr-smoke:local
docker build --tag "$image" - <<'DOCKERFILE'
FROM node:24.9.0-slim AS ca
FROM debian:bookworm-slim
COPY --from=ca /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN sed -i 's|http://deb.debian.org|https://deb.debian.org|g' /etc/apt/sources.list.d/debian.sources \
    && apt-get -o APT::Update::Error-Mode=any update \
    && apt-get install -y --no-install-recommends tesseract-ocr tesseract-ocr-eng python3-pil fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*
DOCKERFILE

docker run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges \
    --user 10001:10001 --tmpfs /tmp:rw,nosuid,nodev,mode=1777 \
    --mount "type=bind,source=$binary,target=/worker-tests,readonly" \
    --mount "type=bind,source=$PWD/scripts/generate-evidence-ocr-fixtures.py,target=/fixtures.py,readonly" \
    --env TMPDIR=/tmp \
    --env AUTOFACUM_EVIDENCE_TESSERACT=/usr/bin/tesseract \
    --env AUTOFACUM_EVIDENCE_TESSDATA=/usr/share/tesseract-ocr/5/tessdata \
    --env AUTOFACUM_OCR_FIXTURES=/tmp/ocr-fixtures \
    "$image" sh -eu -c '
        dpkg-query -W tesseract-ocr tesseract-ocr-eng
        python3 /fixtures.py "$AUTOFACUM_OCR_FIXTURES"
        test=review_evidence::tests::real_tesseract_scans_review_evidence
        /worker-tests --ignored --exact "$test" --list | grep -Fx "$test: test" > /dev/null
        exec /worker-tests --ignored --exact "$test"
    '
