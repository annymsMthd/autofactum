# Read-only A2A producer contract canary (#80 / #90)

This is a producer-only contract check, not a Factory Run, grant, test
receipt, screenshot, deployment, or PR. It does not write a source tree
or run any generated code.

## Local reproduction

From this checkout, with the pinned commit object, repo Rust toolchain and
cached Cargo dependencies:

```sh
python3 scripts/canary-a2a/probe.py self-test
python3 scripts/canary-a2a/probe.py prompt
python3 scripts/canary-a2a/probe.py check < artifact.json
```

The self-test uses a labeled offline positive fixture and rejects wrong
versions, wrong pins, unknown fields, unapproved paths/content, and a
mismatched source digest. The checker links the locked repo
`autofactum-workflow-schema` crate and runs its real
`ImplementationArtifact::from_json` and `prepare_implementation_artifact`.
It reads the pinned Git tree, not the checkout or index; it authorizes only
the existing regular file `frontend/index.html`, with an exact UTF-8 title
patch and all other bytes unchanged. It denies evidence. Its exact-text
allowlist is not a general secret scanner. It never prints the input on
failure.

## Live transport (requires an already authorized no-tools peer)

Before sending anything, verify the effective routed agent denies all
tools, including workspace reads/listing, and does not allow delegation.
An instruction in the prompt is **not** a substitute for this check. Do
not run the repository provisioning script for this check: it changes
settings or connects a Factory. Do not use owner credentials.

1. Send the generated prompt as the sole user text part in a JSON-RPC
   `SendMessage` to the registered local peer's `/a2a/v1` using only that
   peer's existing bearer credential. Read it from its private source
   without logging or placing it in command arguments. Use a fresh message
   ID, no prior task/context, and a bounded transport.
2. Match the repo client (`crates/model-provider/src/openclaw_a2a.rs`):
   send `params: {"message":{"messageId":"<fresh ID>","role":"ROLE_USER",
   "parts":[{"text":"<generated prompt>"}]}}`. If the task is submitted or
   working, poll that same task with `GetTask` and
   `params: {"id":"<task ID>"}` to a bounded deadline. Do not resubmit.
3. Require a completed task. Join its artifact text parts in order with
   newlines, as the repo client does. Pass the resulting raw JSON to
   `check` without removing fences or repairing the JSON. Keep any local
   captures private. A malformed or unexpected proposal fails the canary.
