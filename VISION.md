# Autofactum Vision

## Purpose

Autofactum is a governed autonomous software factory: it coordinates agents and tools through durable workflows, records why every action happened, and pauses before actions requiring human authority.

## Goals

- Express portable workflows independently of any tracker, SCM, chat, model, or sandbox provider.
- Resume work safely after process or infrastructure failure.
- Make every input, decision, tool call, artifact, approval, and outcome auditable.
- Apply least privilege and explicit approval gates to consequential actions.
- Improve workflows through reviewed changes rather than silent self-modification.

## Non-goals

- Replacing source-control, issue-tracking, or CI systems.
- Granting agents unrestricted credentials or ambient infrastructure access.
- Allowing running workflows to rewrite their own governing definitions.
- Claiming correctness solely because an agent produced an answer.
- Supporting every provider in the first milestone.

## Product language

- **Blueprint** — a versioned workflow definition.
- **Machine** — a reusable node implementation.
- **Factory Floor** — the operator web interface.
- **Inspection** — the audit view for a completed or suspended run.
- **Retooling** — a reviewed change to a blueprint or machine.
- **Stop the Line** — a policy action preventing new runs after a serious defect.

## First milestone

A manual proposal fans out over two fixture repositories, joins structured findings, produces a specification, pauses at a simulated pull-request approval gate, and exposes the full lineage for inspection.
