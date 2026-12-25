# The launcher provides only the two normal binaries and the trusted local Git executable.
ARG API_RUNTIME
ARG WORKER_RUNTIME
FROM ${API_RUNTIME} AS api
RUN mkdir -m 0700 /evidence && chown 10001:10001 /evidence
COPY --chmod=0755 autofactum-api autofactum-migrate /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/autofactum-api"]

FROM ${WORKER_RUNTIME} AS worker
RUN mkdir -m 0700 /evidence && chown 10001:10001 /evidence
COPY --chmod=0755 autofactum-worker /usr/local/bin/
COPY --chmod=0755 git /usr/bin/git
RUN git --version && test -s /usr/share/tesseract-ocr/5/tessdata/eng.traineddata
ENTRYPOINT ["/usr/local/bin/autofactum-worker"]
