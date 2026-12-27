## Context
Use main 8081 only. The original #107 pin 63aacde has no direct producer annotation.
## Goals / Non-Goals
Generate one implementation artifact for #107 without sharing repository blobs. Do not change general automation, retry policy or GitHub roles.
## Decisions
Use a distinct create-pair version instead of broadening v1. Bind the exact two names to the inspected base and private grant. Verify both are absent, parents are ordinary Git trees and candidate validation supports new files. Use the existing bounded tool-free envelope and scanner, and durable claim before network I/O.
## Risks / Trade-offs
A missing gateway or unsupported bundle blocks generation rather than falling back. Require verified scoped HTTPS worker access, not a rehearsal relay or admin key.
## Migration Plan
Test with disposable fixtures, review both pins and verify idle state and issue-only intake before switching. Roll back by disabling intake, reconciling outstanding claims and restoring prior configuration without replay.
