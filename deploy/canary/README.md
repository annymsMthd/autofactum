# Isolated read-only Docker canary (#87; #80/#90 prerequisites)

This is the **normal** Autofactum API and polling worker on an empty, disposable
PostgreSQL database. It is not the fixture-enabled Docker review rehearsal in
[`docs/DOGFOOD.md`](../../docs/DOGFOOD.md) and does not modify the default
deployment. It sets up the candidate and evidence filesystem boundaries,
English OCR, and an authenticated read-only HTTPS perimeter. It does not
authorize live intake, candidate dispatch, provider requests, or publication.

## Replay

On an approved trusted Linux amd64 operator host: local Docker Engine 28+
with Compose and cgroup v2, offline Rust dependencies for the checkout,
OpenSSL 3, Python 3, curl, and strip. Do not use a remote Docker daemon or
untrusted checkout/build cache. Check out the reviewed commit with this
directory and the expected API/worker sources. As a non-root operator with
access to the local Docker Unix socket, run from the checkout:

```sh
deploy/canary/canary.sh rehearse
```

The exact preloaded PostgreSQL 17, Nginx, Debian and OCR image references/IDs
are in `canary.sh`. The default OCR input is the cached
`autofactum-issue80-ocr-smoke:local` on the approved rehearsal host; it is
not a registry image. On another host, provision a trusted local
Debian-compatible runtime image/tag with Tesseract and English data first,
then pass `CANARY_WORKER_RUNTIME` and its independently verified full
`CANARY_WORKER_RUNTIME_ID=sha256:…`. Do not retag either base while building.
The launcher packages the trusted host `/usr/bin/git` (or absolute
`CANARY_GIT`) for local object operations and checks that it runs in the
OCR runtime. It does not install packages, pull images, copy Git config,
build the UI, or mount developer tooling. An optional
`CANARY_CARGO_TARGET_DIR` may name an operator-owned, **canary-only** target
directory for repeat runs; never use the shared checkout target or a
fixture build's target. The default target is disposable. Docker's normal
build cache may retain public image layers and compiled binaries, not the
runtime credentials or volume contents.

Expect a single PASS and confirmation that the named project and private
scratch were removed. The checks cover migration and normal-worker startup,
effective resource and privilege restrictions, Git and an actual English OCR
invocation, API/worker mount separation, direct host and worker API socket
denial, TLS trust, client certificate verification, and refusal of spoofed
approval **and** rejection including alternate path forms. Run, approval,
and evidence publication counts are checked before and after the requests.
No Run seeds or API mutation are used.

## Temporary reviewer endpoint

```sh
deploy/canary/canary.sh serve
```

Keep this terminal open. Use the printed address and reviewer directory
locally; do not post/share the client key or add the CA to system trust.
For example, with the printed values substituted:

```sh
curl -q --noproxy '*' --cacert "$reviewer/ca.crt" \
  --cert "$reviewer/reviewer.crt" --key "$reviewer/reviewer.key" \
  "$endpoint/v1/runs"
```

Only the throwaway CA's client certificate with serial 02 maps to
`canary-reviewer`. The CA signing key is unlinked immediately after the
one reviewer and one server certificate are issued; server and reviewer keys
are separated. They expire within one day. At ingress, only GET of
`/ready`, the Run list, an exact Run URL, and an exact private evidence
catalog/download URL is permitted. All writes are denied, even from that
reviewer. In particular the API's body-supplied `decided_by` is not trusted
or forwarded. No settings/setup routes, static files, or generic proxy
are exposed. The proxy does not cache or log requests; it only forwards the
review bearer on evidence URLs. mTLS does not itself grant an evidence ACL.
With no ACL, provider credentials or live head, evidence stays unavailable.

The API and Postgres share one isolated bridge; the worker and Postgres
share another, and only ingress can reach the API on the third. Docker's
isolated gateway mode removes host access to those bridge addresses. Only
ingress is attached to a dedicated edge bridge for the ephemeral
`127.0.0.1` published port. The edge disables masquerading; it is not a
general-purpose egress firewall. Ingress only has a fixed private API
upstream and no workload code, daemon socket, or provider credentials.
The database is not published. The worker has dedicated private named
volumes; the API sees only the published evidence volume, read-only.
Neither mounts a host repo, production data, provider secrets, a Docker
socket, or a runner. Database authorization is confined to this disposable
database; the initial database user is its local bootstrap superuser.
Docker operators remain trusted and can bypass container-level isolation.

Stop with Ctrl-C; the launcher removes its own containers, networks, volumes,
image tags and private scratch, and checks for leftovers. Do not use
`docker system prune`. After a hard kill or host interruption, recover the
exact project name and scratch path from the launch output; inspect only its
label-scoped resources before removing them. For example:

```sh
label="com.docker.compose.project=$project"  # exact printed project
docker container ls -a --filter "label=$label"
docker network ls --filter "label=$label"
docker volume ls --filter "label=$label"
docker image ls -a --filter "label=$label"
```

Remove those verified project containers first, then their networks and
volumes, and its exact `$project-api:local` and `$project-worker:local`
tags. Check again before deleting the private scratch. Do not attach
another project or reuse this database for a later run.

## One-shot synthetic decision rehearsal

On the same trusted local host, run:

```sh
deploy/canary/canary.sh rehearse-decisions
```

Use Docker Compose with `!override`/ `!reset` support (Compose 2.24.4+).
Unlike `serve` and `rehearse`, this mode builds the API with
`canary-review-decisions`, does not build or start the worker, and needs no OCR
runtime. It opens a fresh disposable `canary` database, seeds two non-runnable
synthetic manual approvals, and selects a separate API router that doesn't
register intake, provider, evidence, settings, or publication routes. There
is no TCP API listener. Only Nginx and the API mount the private decision
socket volume after initialization. Nginx mounts it read-only and has no
database network. Docker operators and the ingress process are trusted.

The TLS CA issues one reviewer credential (serial 02) and one test credential
with the same CN but ungranted serial 03. Only the verified serial 02 maps to
`canary-reviewer`. Nginx authorizes the exact raw route and method, denies
identity spoofing headers, strips client headers except Content-Type, and
supplies its own actor assertion over the private socket. The backend
requires that assertion, refuses unknown JSON fields (including
`decided_by`), and independently checks the run, node and digest. Actual
PostgreSQL storage transactions record the decisions; this router never calls
the scheduler.

The only decision endpoints are POST to
`/v1/runs/00000000-0000-4000-8000-000000000087/approvals/synthetic-review` and
the equivalent Run ending in `088`. The fixture digests are SHA-256 of the
UTF-8 strings `canary-87 synthetic action A` and `canary-87 synthetic action B`
(with no newline), respectively. The rehearsal exercises absent/untrusted
and ungranted certificates, spoofed headers and body, wrong run/node,
alternate paths, stale digests and replay. It approves A and rejects B over
HTTPS and reads the actual decision rows and events from PostgreSQL, checking
the exact actor, digest, node, status, and absence of provider/evidence
side effects. An approved node is left in the normal storage transition
(`running`); nothing executes it.

The launcher automatically tears down the project, scratch and disposable
database using the cleanup procedure above. This is not a persistent write
endpoint: do not reuse or restart a seeded database, route real reviews here,
or copy the socket/ingress trust model to production without separate review.
The proof is for one dynamically issued synthetic principal and one-shot
manual decisions, not human identity enrollment, revocation, recovery,
real candidate review, or live publication.

## Remaining before a live canary

This stack proves the perimeter and runtime startup, not the complete #80/#90
pipeline. It does not stand up a GitHub installation, A2A peer, browser UI,
candidate executor, evidence ACL delivery or production approval mediator. A
separately authorized live canary still needs production identity-to-decision
mediation, a real exact-digest review, runnable candidate and coordinator agreement, complete
evidence/OCR acceptance fixtures (including rejection and revocation), exact
live-head validation and operational cleanup/retention decisions. Do not
turn on intake or forward the approval endpoint based on this rehearsal.

For an actual same-Run fixture with continuous worker polling and a simulated
PR, use the separate [Docker deployment rehearsal](../../docs/DOGFOOD.md#disposable-docker-deployment-rehearsal-87).
It uses the same certificate-principal convention but a distinct Compose
project and API mode. Neither rehearsal enables decisions on `serve` or
authorizes live review.

The continuous Docker fixture additionally requires [private exact inspection
before decision](../../docs/DOGFOOD.md#disposable-docker-deployment-rehearsal-87).
The one-shot synthetic decision fixture has no candidate, test or PNG and
does not implement that inspection route.
