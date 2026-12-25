# Isolated PR-only worker (#94)

The continuous worker has a disabled-by-default PR-only mode for a future
isolated issue-to-PR run (#95). This document does not activate that run.
The standard worker is unchanged when `AUTOFACUM_ISOLATED_PR_ONLY` is unset
or `0`. The only opt-in value is `1`; other values fail startup.

Before using this mode, provision a **dedicated, already migrated database**
and an explicit existing absolute `AUTOFACUM_STATE_DIR` private to the
isolated worker. Do not share either with the standard worker or mount
production secrets. Do not expose merge App onboarding, add merge
credentials, or point another worker at this database while it is in use.
The worker does not infer isolation from a database name, path, or hostname.
The existing offline reconciliation CLI commands are not the continuous
worker and are not changed by this setting.

Before starting any worker lanes, the isolated worker checks for:

- Merge App key material in `secrets/github-merge-app.*`, including staged
  and backup files and dangling links. It checks names, not file contents.
- Stored merge App connection/candidate records or unconsumed, unexpired
  merge App setup.
- Nonterminal merge execution receipts, including uncertain submissions,
  and nonterminal Runs whose pinned blueprint contains `github.merge`,
  even if the merge node is not yet ready.

Unsafe or unreadable state prevents startup. The startup check does not
migrate or modify the database, delete files, or reconcile a merge.
Investigate existing work in its original governed environment; do not
delete durable state to make this check pass. An isolated deployment should
start from a separately provisioned database, not a copy of an active queue.

The worker does not construct a merge API client or merge credential
provider and never polls the merge execution or reconciliation lane. Its
ordinary workflow intake rejects a workflow containing `github.merge`
before creating the blueprint or acknowledging an issue; Harness also
checks the pinned workflow before dispatch. PR publication, existing
approval checks, and ordinary PR credentials are not bypassed. The
deployment must separately restrict the publishing identity and its egress;
this setting is not a GitHub permissions change or a network sandbox.
The filesystem and database checks are startup checks, not protection
against external writers changing shared state after startup.

For #95, still verify the dedicated mounts, database, network, publishing
permissions, and exact approved workflow against disposable fixtures before
authorizing any live intake. This change does not update deployment
configuration, install credentials, or prove a live provider path.
