## Why
#92: the current OpenAI connection lists models but cannot generate an implementation. Support direct LiteLLM generation without requiring OpenClaw in the execution path.

## What Changes
Add opt-in tool-free implementation generation through a trusted gateway alias. Validate the raw proposed edit with the existing artifact contract. Keep A2A separate.

## Capabilities
### New Capabilities
- litellm-producer: bounded generation of implementation artifacts via LiteLLM.

## Impact
Model provider, worker, trusted workflow configuration, and #87 Docker rehearsal. No production switch, autonomous approvals or live PR creation.
