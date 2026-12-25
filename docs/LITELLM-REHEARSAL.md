# Direct LiteLLM producer (#92)

This route is disabled by default. It only replaces the implementation
producer of an explicitly authorized #87 Docker-review Run. The existing
`openclaw.a2a` machine in that blueprint identifies the producer slot; unmarked
blueprints continue to use A2A unchanged. The direct route does not use A2A,
A2A session state, a model listing, or the general OpenAI settings.

## Worker and Run authorization

- On the **worker only**, set `AUTOFACUM_LITELLM_ENDPOINT` to the fixed
  `https://HOST/v1/chat/completions` route,
  `AUTOFACUM_LITELLM_MODEL` to the fixed alias, and
  `AUTOFACUM_LITELLM_CREDENTIAL_FILE` to the absolute path of a private regular
  file (0400/0600, no symlink, in a trusted directory). Mount a scoped key
  read-only; do not mount OpenClaw/OAuth state, a gateway administration key,
  or the Docker socket. Set `AUTOFACUM_LITELLM_PRIVATE_HTTP=1` only for an
  isolated fixture/relay; plaintext also requires a literal loopback or
  private IP. This is not network isolation: enforce egress to the single
  approved route with deployment controls.
- Add `autofactum.dev/litellm-producer: v1` to the pinned Docker-review workflow
  annotations. The schema for the implementation slot must admit a
  `autofactum.dev/implementation-artifact/v1alpha1` patch.
- The operator's private grant for that Run must have `"allowLitellm": true`,
  exactly one existing regular UTF-8 source file in `textPaths`, and the
  ordinary Run input, blueprint, repository, exact inspected Git commit and
  Docker slot bindings. Inspect and approve the disclosure of that blob and
  issue title/body before granting. Use a trusted, fully populated, local Git
  object store and retain the existing secret-scan policy. Request data
  contains only the pinned prompt/schema, issue title/body, repository/base,
  and the single pinned blob with its SHA-256, not the working tree or
  arbitrary resolved inputs.

The provider submits once, with 128 KiB serialized request and 256 KiB response
caps and a 60-second HTTP deadline. It accepts one complete assistant text
choice; no tools, streaming, redirects, proxies, alternate routes or retries.
The completion, choice, message and nested metadata must be JSON objects,
not positional arrays. The optional usage object accepts only standard
prompt, completion and total token counts and allowlisted nullable token
details; audio and prediction counters must be zero when non-null. Separate
tool accounting, if present, must report complete zero image and search
counts. Unknown or duplicate keys, nonempty transformations, non-null
logprobs and non-null message extensions are rejected.
It accepts one patch and revalidates it against the approved Git context and
workflow schema before completing the producer on the same Run. The ordinary
node record holds only the validated artifact, schema digest and a provenance
digest bound to the direct route/request, not the credential or HTTP response.
A claim interrupted mid-flight stays running for operator investigation;
restarting does not resend. An observed failure records a sanitized node
failure. Do not reset or replay an uncertain claim.

## Explicit real gateway rehearsal

Prepare the same trusted local Docker, Node, npm cache and OCR prerequisites as
the [#87 deployment rehearsal](DOGFOOD.md#disposable-docker-deployment-rehearsal-87).
Only with separate operator approval for real generation and disclosure, run
the same command with `scripts/rehearse-docker-review.sh --litellm-canary`.
Do not use production sources, real issues or real GitHub credentials.

The reviewed synthetic issue asks for a short description starting with
`LiteLLM Canary` on the Automation page of `fixture/repo`. The only
source sent is `frontend/src/components/AppShell.tsx` from fixture archive
`363cf792425939954cd24e9c0a50b1823045a430` (blob SHA-256
`07e38fff41d323ab39fecbc9d69ad4ec45a6c0fbf28fc945817fd1c70957e874`).
The relay authenticates with the existing private file
`~/.config/autofactum/litellm-canary/master` only after matching the
complete bounded request, including issue, exact fixture base, workflow
instruction, schema, path, source hash and source bytes. Its only upstream
is HTTP `127.0.0.1:4400/v1/chat/completions`, alias `factory-coding`.
It never forwards worker headers, uses no proxy, follows no redirects,
submits at most once, and passes the successful completion body unchanged
to the strict worker only after the bounded body is complete. A premature
EOF with bytes remaining under a declared Content-Length returns HTTP 502.
No master credential, provider body, or OAuth files are copied into the
rehearsal or logged by the relay.

The host relay has a private Unix socket, not a TCP listener. The opt-in
Compose overlay bridges this socket to worker loopback only; it mounts a
new read-only, short-lived relay token in the continuous worker only. The
worker retains its internal network with no default route. Neither candidate
Docker nor the API, browser, or CLI worker gets the relay socket or token.
There is no A2A socket, credential or fallback in the LiteLLM rehearsal.
The default #87 path still uses its original mocked A2A producer.

The test requires the unmodified gateway completion to pass the strict
client, one pinned patch to survive worker/DB validation, and the exact
generated phrase to appear in the Docker screenshot OCR before approval.
It checks the mock GitHub content against the generated edit, exercises
decision denials and exact certificate approval, restarts the worker after
mock PR acceptance without acknowledgement, checks no repeat generation or
Docker dispatch, and verifies private evidence against the same Run and
mock head. The trial removes its Compose project, temporary credential,
socket, and private files. If an upstream attempt fails or its submission
state is uncertain, report it; do not resend the Run or normalize the
gateway response. A disposable success does not enable production.

### Passing real gateway rehearsal — 2026-12-24

The opt-in rehearsal at commit `2e6ea9a` passed in 123.21 seconds on a
fresh disposable Run with real LiteLLM and simulated GitHub
([#94 rehearsal record](https://github.com/annymsMthd/autofactum/issues/94#issuecomment-8049080397)).
This was an end-to-end rehearsal of that revision, not a real GitHub
publication, production activation, or proof of gateway compatibility
with the #94 parser and relay changes. Those changes were tested offline
with synthetic responses, including a valid JSON body that was shorter
than its declared Content-Length.

### Earlier sanitized attempt record — 2026-12-24

- **Real gateway, one fresh disposable Run:** the continuous worker imported
  the synthetic mock issue and sent the approved request over its loopback
  bridge. The host relay recorded exactly
  `claimed → submitted → upstream-http-200 → completion-returned`.
  The implementation node settled without a validated artifact. Failure was
  between the relay's unmodified HTTP 200 response and durable acceptance
  of a patch by the worker. The attempt did not distinguish strict envelope
  rejection from artifact/schema rejection; neither the completion nor its
  headers were retained for diagnosis. The harness now reports its existing
  sanitized worker failure reason before deleting the temporary database.
- **Not proven for real generation:** Docker dispatch, generated screenshot
  OCR, certificate denials and approval, private retrieval against the mock
  head, and restart/no-repeat. All are asserted by the opt-in harness if
  it reaches those stages. The Run was not replayed and there was no
  A2A fixture peer, real GitHub publication, or production activation.
- **Offline checks:** the relay rejected wrong path, token and body, forwarded
  one exact payload to a stub with fake credentials, and rejected replay.
  Four strict-client tests and nine PostgreSQL-backed worker fixture tests
  passed. The ordinary mocked #87 path imported its issue and advanced to
  Docker dispatch, but its operator did not complete cleanly in this
  environment; it is not a fresh end-to-end pass.
- Both Compose projects verified removal of their containers, networks,
  volumes, trial images and private directories. No gateway configuration
  or credentials were modified. This earlier trial did not provide
  same-Run acceptance evidence; see the later passing rehearsal above.

### Offline follow-up

The default mocked #87 rehearsal passed end to end using a fresh disposable
Compose project, the pinned Node distribution and lockfile-scoped npm cache,
and a compatible local worker image with Git and English Tesseract. It
verified the automatic Docker dispatch, visible OCR marker, certificate-bound
approval, private artifact retrieval, one mock PR write sequence across
restart, and removal of disposable resources. The earlier post-dispatch
operator failure did not recur; its generic error does not identify a cause.
The launcher now checks the pinned Node distribution before starting Compose,
and the last HTTPS probe stops ingress and the API before SQLx database
teardown. The operator still independently rechecks the Node pin at dispatch.

The worker records fixed, sanitized failure reasons for transport/HTTP,
completion envelope, artifact format, candidate patch, and workflow schema.
Mocks assert distinct durable reasons with no peer text or token in the
events. The cached LiteLLM v1.115.0 proxy serializer's plain non-streaming
completion shape passed the strict client fixture without an allowlist
change. This does not identify the prior real response or prove compatibility
with provider-specific fields; no real request was made or replayed.

The same cached image was also tested offline with synthetic ChatGPT Responses
SSE, using `ChatGPTResponsesAPIConfig.transform_response_api_response`,
`LiteLLMResponsesTransformationHandler.transform_response`, and FastAPI's
serialization of the returned `ModelResponse`. A complete plain-text response
emits `message.provider_specific_fields: null`, which reproduced a rejection
in the original strict client. The client now accepts that field only when
absent or null. Non-null provider metadata (which can carry tool information),
reasoning items, tool calls, and incomplete or ambiguous completions remain
rejected; artifact validation is unchanged. This confirms a compatibility
mismatch in the synthetic path, not the cause of the unretained real response.

The canary reports the durable worker diagnostic, including a fixed code
after `LiteLLM producer completion envelope rejected:`. For example,
`message_unknown_field` identifies the message level without exposing the
key, `envelope_metadata_type` identifies invalid typed metadata, and
`provider_metadata_non_null` distinguishes forbidden metadata from accepted
nulls. Separate codes cover malformed JSON, envelope/choice/message schema,
choice count/index, finish, missing or invalid content, and forbidden
message fields. Only the first rejection is reported; no completion body,
provider values, or unknown field names are logged or retained for diagnosis.

### ChatGPT extension compatibility — offline verification only

Three authorized, isolated attempts at 8f3ee59 returned HTTP 200 but
stopped at envelope_unknown_field. The final structure-only diagnostic
identified additional top-level settings, penalties, an empty transformation
list and nested tool counters. It did not retain their values. The updated
client accepts the observed accounting structure only with complete zero
image and search counters. Settings are not instructions or permissions.
Unknown fields, nonempty transformations and non-null message extensions
remain forbidden. The fixtures use synthetic values and do not establish
what the earlier rejected responses contained. See the passing rehearsal
above for real gateway evidence at `2e6ea9a`.

### Combined #87 (88bd675) and #94 (6f0ece8) — offline diagnosis

The isolated PR-only rehearsal submitted once and returned HTTP 200, then
failed with envelope_unknown_field before candidate dispatch. The response
was not retained. Offline, the cached gateway's Responses usage converter
and FastAPI encoder reproduced that rejection with synthetic cached and
reasoning token counts. Both detail objects included null text_tokens,
image_tokens and video_tokens; prompt details also included null
initial_prompt_tokens. Only absent or null placeholders are accepted at
those locations, not even numeric zero. This reproduces a compatibility
issue but does not identify the discarded field or establish a live pass.

### Section diagnostics after ed66f1a

The PR-only trial at ed66f1a + 88bd675 returned HTTP 200 and again stopped
at envelope_unknown_field. The discarded response cannot be classified
retroactively. Future unknown-field failures use a fixed section prefix
plus _unknown_field: usage, prompt_details, completion_details, tool_usage,
web_search, image_gen, image_input_details, image_output_details,
image_settings or access_programs. Existing choice and message codes remain.
Envelope is the root or unclassified fallback. Only the first rejected
section is reported, never the unknown key, path, index or response values.
This changes diagnostics only, not acceptance or retry behavior.

### Prompt accounting — offline compatibility

The c6397fa + 88bd675 isolated run stopped at prompt_details_unknown_field
after one HTTP 200. No field name or value was retained. Offline synthetic
Responses inputs through the cached LiteLLM converter and FastAPI encoder
showed that cache_write_tokens=0 emits both cache_write_tokens and
cache_creation_tokens at zero. web_search_requests and
google_maps_grounding_requests can also be emitted individually at zero.
The parser accepts these four prompt-only counters only as integer zero
when present, and requires both cache aliases together. Null, positive,
partial cache pairs, duplicates and unknown fields remain rejected.
Synthetic reproduction does not establish which field the live run saw.

### Prompt field diagnostics after 998559e

The isolated 998559e + 88bd675 run again rejected an unknown prompt detail.
Its discarded key cannot be recovered. In offline synthetic Responses
conversion followed by model_dump_with_preserved_fields(exclude_unset=True),
the basic prompt details contained only cached_tokens. Separate inputs
preserved cached_tokens_details and cache_type respectively. Neither is
confirmed as the live cause.

For the nine remaining known PromptTokensDetailsWrapper fields, the worker
reports a fixed prompt_details_rejected_<schema field> code. Arbitrary
extensions still return prompt_details_unknown_field. No field value,
raw path, arbitrary key or body is logged. All nine fields remain rejected.
The PostgreSQL fixture checks the stored reason and redaction with a
synthetic nested cached_tokens_details object.

### Cache lifetime accounting after 25e3855

The isolated trial identified cache_creation_token_details as the first
rejected prompt field, not its value. Offline converter checks with
ttl_30m_tokens and ttl_12h_tokens at zero produced an object containing
ephemeral_30m_input_tokens and ephemeral_12h_input_tokens. Both are
required integer zero when the object is present. The proxy dump omits
ephemeral_5m_input_tokens and ephemeral_1h_input_tokens; FastAPI can keep
them as null. Only those null placeholders are permitted. Cache aliases
remain paired and zero when present. Malformed objects still report the
fixed rejection code. This is offline evidence only.

### Usage diagnostics after a14786f

The isolated run returned usage_unknown_field. This identifies the first
rejection's section only, not its name or whether the cache lifetime object
was present. The cached gateway's synthetic Responses conversion and model
dump forwarded cost, server_tool_use and additional provider extensions.
For 15 fixed direct usage keys the parser now emits usage_rejected_<name>.
Other extensions still emit usage_unknown_field. No extra fields are
accepted, and arbitrary names, values and paths are not logged. PostgreSQL
fixtures verify both the fixed server_tool_use code and the fallback.

### PR-only combined rehearsal — 684ab2f + 88bd675

The additional usage field was attribution. The parser accepts an optional
strict object with two distinct message IDs, one content-counter record
per message, at most one output-bearing message, and instructions counters.
Cache writes and instructions output must be zero. Only the validated
artifact is used downstream. 15 provider, 15 worker and 2 relay tests passed.

Three independent synthetic runs accepted one real response and stored a
pinned patch per run. The first was interrupted after acceptance; the exited
candidate ID matched the pending marker and cleanup was verified. The next
failed exact OCR. The last passed exact Docker OCR (PNG SHA-256
b790ccc25ac056a4d369fb651d159c7023acbdfa3663932026cd4ecdd0c7a61b)
but stopped at the pending private diff assertion inherited from 88bd675
(publication_fixture.rs:1594 there). It requires the mocked A2A phrase
even for a LiteLLM-generated description. Both the changed path and exact
producer-specific replacement should be checked. No combined approval,
restart recovery or simulated PR success is claimed.

### Combined private review pass — eb632d0

The private diff assertion now checks both file headers and the exact
removed and added lines for the selected producer. The mock rehearsal
passed in 118.48 s. One isolated PR-only LiteLLM run stopped at the exact
OCR check; a fresh isolated run passed unchanged in 124.17 s, including
one generation, pinned patch, Docker OCR, private inspection, certificate
denials and approval, one simulated PR write sequence and restart without
resubmission. Screenshot SHA-256:
5bd0638864cdf6fe691e1dc1f7cc2373415a78f34141120305a2154247074dda.
Disposable resources were removed. This is not live GitHub acceptance.

The eb632d0 pass used a temporary Compose override for PR-only mode.
The checked-in LiteLLM overlay now sets AUTOFACUM_ISOLATED_PR_ONLY=1
for the continuous worker. On both initial start and recreation, the driver
requires the exact PR-only readiness line from that specific container.
The default mock and offline CLI paths are unchanged.
