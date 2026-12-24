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
It accepts one patch and revalidates it against the approved Git context and
workflow schema before completing the producer on the same Run. The ordinary
node record holds only the validated artifact, schema digest and a provenance
digest bound to the direct route/request, not the credential or HTTP response.
A claim interrupted mid-flight stays running for operator investigation;
restarting does not resend. An observed failure records a sanitized node
failure. Do not reset or replay an uncertain claim.

## Remaining separate rehearsal

Use new disposable PostgreSQL/Docker infrastructure, an isolated LiteLLM
relay/key with restricted egress, mock GitHub, and the existing synthetic
certificate-bound reviewer; leave production off. Adapt the #87 fixture with
the pinned marked blueprint, the one-file grant, and a worker-only credential
mount. Verify the gateway's full completion envelope against the strict
client, then verify the **generated** edit is visible in the Docker-tested
screenshot on that same Run. Verify wrong/missing decision denial, exact
certificate-bound approval, mock-only PR writes, and private retrieval against
the same head. Remove the trial route, secret mount and disposable
infrastructure after capturing sanitized evidence. No real-gateway or
Docker-review evidence is implied by the loopback tests.
