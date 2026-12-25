# Private review ingress

1. Provision the TLS server certificate/key and a **dedicated private CA for
   reviewer client certificates**. Put only the client CA certificate
   (never its private key) at `/etc/private-review/client-ca.crt`; put the
   server cert/key at `/etc/private-review/server.crt` and
   `/etc/private-review/server.key`. Restrict key access to the ingress UID.
2. Put the application's `/decision/review.sock` (mode `0600`) in a
   private directory (mode `0700`), shared only with nginx. Run nginx as
   the same non-root UID as the socket owner, with the socket directory
   and TLS inputs mounted read-only for nginx and a private writable
   `/tmp`. Use this file as the standalone nginx config (`nginx -t -c
   /path/to/nginx.conf` to validate). Publish TLS port 8443 only on the
   intended private interface/network. Do not expose the upstream directly.
3. Deploy only with an upstream that authorizes the single
   `X-Review-Certificate` header as a reviewer serial within this CA's
   trust domain. nginx sets it from `$ssl_client_serial` after mTLS
   verification (uppercase hex, no colons). Use unique serials under this
   CA and enforce reviewer enrollment and revocation upstream or via
   managed client-certificate revocation at the ingress. The existing
   canary/rehearsal listener expects `X-Canary-Principal` and is not
   compatible with this ingress.

Only the canonical lowercase UUID routes are forwarded: `GET
/v1/runs/{uuid}/approvals/pr/review/{64 lowercase hex}` and `POST
/v1/runs/{uuid}/approvals/pr`, with no query strings or encoded aliases.

Run `scripts/private-review/smoke.sh` on Linux with Docker, bash, curl,
OpenSSL, Python 3, and a local `nginx:stable` image (or
`NGINX_IMAGE=<cached-tag-or-id>`). The test uses an ephemeral loopback
port, throwaway certificates and a local socket stub; it does not pull
images, mount production data, or send calls off-host. The exit trap
removes the container, stops the stub and deletes the temporary fixtures.
For deployment teardown, stop the ingress and unpublish its port before
removing its mounts and retiring its dedicated client credentials.

## Dedicated upstream (not enabled by default)

Build with `cargo build --locked -p autofactum-api --features private-review --bin autofactum-private-review`
without canary or rehearsal features. Set AUTOFACUM_PRIVATE_REVIEW=1,
AUTOFACUM_REVIEW_RUN to one non-nil Run UUID, and DATABASE_URL to the
isolated migrated database with review-only permissions. No publishing
secrets or Docker socket. Mount candidate and OCR evidence at /candidate
and /evidence read-only. Also mount only this Run’s isolated slot and
checkout read-only at the absolute paths recorded by the worker. Do not
mount a shared workspace or other Runs. Without these paths the listener
cannot revalidate the review bundle. Provide /usr/bin/tesseract with its
matching runtime libraries and English data under
/usr/share/tesseract-ocr/5/tessdata. Start with an empty private /decision
directory; use a fresh directory on restart.

Mount the enrollment directory read-only at /enrollment. Its reviewer.json
must be a regular 0600 file with exactly run (same UUID), serial (verified
uppercase hex), and actor (trusted reviewer identity). Revoke by removing
the file in its source directory. Do not bind mount the individual file.
Restart on rotation to invalidate all inspections; never reuse serials.
Decisions require the exact action digest and a single-use inspection ID
from the same authenticated reviewer within five minutes.

The stub smoke verifies ingress only. Before live activation verify the
complete private inspection and decision flow against disposable state.
