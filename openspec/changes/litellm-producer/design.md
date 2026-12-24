## Context
Use the #87 candidate path. A standalone producer probe proved the private gateway can return a v1alpha1 patch, not that the Factory can execute it.

## Decisions
An explicitly authorized producer uses a single non-streaming OpenAI-compatible chat completion. The operator fixes the trusted endpoint, model alias and credential source. Reject redirects and ambient proxies; allow plaintext only for isolated private transport. Do not give the worker OAuth state, gateway admin access or a Docker socket. Prefer a scoped key or a narrow operator relay with fixed route and alias.

Supply only bounded, approved prompt data and inspected source from the pinned Git object, never arbitrary workspace files. Treat issue and source text as data. No tools, streaming, session inheritance, alternate providers or automatic resubmission on uncertain completion. Retain existing durable attempt and review gates. Record safe provenance, not raw model traffic or credentials.

## Rollout
Disabled by default. Rehearse with real LiteLLM, disposable PostgreSQL, Docker, synthetic authenticated review and mock GitHub only. Disconnect the trial route to roll back. Live rollout is separate.
