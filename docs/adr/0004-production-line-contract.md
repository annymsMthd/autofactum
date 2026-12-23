# ADR 0004: Production Line contract and Epic Delivery reference line

- Status: Accepted
- Date: 2026-12-22

## Context

The existing `Blueprint` is the walking-skeleton graph consumed by the current API, storage, and fixture runtime. The Git-authored `Workflow` contract describes a typed executable unit. Future orchestration needs a separate Autofactum-owned contract for composing workflows, governed gates, dynamic work sets, and audits without coupling the definition to current persistence or scheduling.

## Decision

A **Workflow** is a Git-defined executable unit with typed inputs and outputs. A **Production Line** is an Autofactum-owned orchestration graph whose stations invoke workflows. A **line draft** is mutable authoring state. Publication validates the draft and creates an immutable, deterministically serialized **published line version** identified by a SHA-256 content digest. A **run** is one future execution of a published version.

Production Line v1alpha1 uses a stable node envelope. Every node records its type identifier, configuration schema version, typed ports, runtime executor identifier, designer metadata identifier, and validated configuration. The first registry contains workflow stations, exact-content review gates, dependency-aware work-set dispatchers, and completion gates. Later node types can be registered without changing the graph envelope.

Published topology and policy are immutable. A workflow station stores a repository, relative workflow path, and moving Git ref. Resolution of that selector and the exact commit SHA used by each attempt are runtime provenance and are deliberately absent from the line definition.

Top-level graphs are acyclic. Dynamic ticket dispatch and replanning are bounded behavior of the work-set dispatcher, not graph back-edges. Work sets identify items and their prerequisites and reject duplicate, missing, self, or cyclic dependencies.

A line supplies the default audit policy; stations inherit, disable, or replace it. Enabled audits are blocking or advisory, allow exactly one improvement cycle, and require replay after an improvement change merges. A station cannot invoke itself as its audit workflow in the same run. Audit execution and improvement pull requests remain future runtime work.

Human review binds to canonical SHA-256 content. Ticket review covers the complete ordered ticket set, so editing or reordering tickets changes the subject and requires review again. Completion review similarly binds the collected child-ticket, pull-request, check, audit, and acceptance evidence. These contracts define approval boundaries but do not grant approval or perform external actions.

The Epic Delivery reference line demonstrates epic intake, planning, review before issue creation, approved issue creation, dependency-aware delivery and bounded replanning, integration audit with corrective-ticket output, and final completion confirmation. It is a contract fixture, not an executable production deployment.

## Blueprint migration

`Blueprint` remains the current runtime and storage term. A future migration may map an immutable Blueprint version to a published Production Line version, while its machine nodes map to registered Production Line node types or referenced Workflows. This ADR does not rename tables, endpoints, domain identifiers, or current scheduler behavior.

## Consequences

Persistence, CRUD APIs, discovery, scheduling, audit execution, UI behavior, and real issue or epic actions are intentionally excluded. Consumers may rely on v1alpha1 serialization and digest semantics; incompatible changes require a new schema version rather than mutation of published v1alpha1 definitions.
