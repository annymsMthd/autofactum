## ADDED Requirements

### Requirement: Explicit provider selection
The Factory SHALL invoke LiteLLM only for explicitly authorized tasks using operator-controlled endpoint, credential and alias.
#### Scenario: Default workflow
- **WHEN** an existing A2A workflow runs without LiteLLM selection
- **THEN** provider behavior is unchanged
#### Scenario: Unauthorized overrides
- **WHEN** an input asks to switch endpoint, alias, source path, tools or credentials
- **THEN** it receives no such authority and no secrets enter the model context

### Requirement: Bounded generation
The producer SHALL cap request, response and duration, accept one complete text artifact without repair, and fail closed before candidate execution on invalid output.
#### Scenario: Valid edit
- **WHEN** the selected model returns a valid localized v1alpha1 patch
- **THEN** validate it against the approved repository, inspected base, source digest, path and workflow schema before staging
#### Scenario: Failure
- **WHEN** credentials are missing, a redirect or timeout occurs, output is oversized, truncated, malformed, stale, tool-bearing or out of scope
- **THEN** record a sanitized failure with no provider fallback, automatic replay of uncertain submissions, or publication

### Requirement: Same-Run proof
The integration SHALL preserve candidate identity, private evidence and manual approval through the existing Docker path.
#### Scenario: Real gateway canary
- **WHEN** the real gateway proposes a visible UI change for a disposable Run
- **THEN** verify that change in the tested Docker build and screenshot, require exact certificate-bound approval before simulated PR writes and verify private retrieval against the same head without manual reconstruction
