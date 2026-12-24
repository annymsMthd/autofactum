# Autofactum product glossary
First edition · 2026-12-23 · Target vocabulary, not a list of shipped features.
See [implementation gaps](GAP-ANALYSIS.md) for current behavior. Existing ADRs govern published contracts. Proposed details below need design review before implementation.

## Factory-first development

**Dogfooding** means using the deployed Factory to build Autofactum itself, starting now. Route suitable work through it by default. Record where outside help was needed and use those gaps to prioritize improvements. Required human review and approval are normal, not failures.

## How software moves through the Factory

A proposal issue enters a Production Line. A planning Station produces a typed collection of specifications. A Gate can require review of the whole set before issues are created. The line dispatches each ready specification to a reusable delivery line. Each child produces code, review and merge evidence. A Join collects results; a validation Station creates and runs end-to-end tests against the original proposal. A completion Gate checks that evidence. A rejected change goes back for automated rework, not into a human coding queue.

The proposal, tickets, patches and test reports are different things. **Lineage**, not a single object passed unchanged through every Station, connects them.

## Ownership

- **Installation** — One Autofactum instance hosting multiple independent Factories from day one.
- **Factory** — The boundary for manufacturing software. Owns its lines, access rules, integrations, budgets, execution records and stored data. Access to one grants nothing in another.
- **Factory Floor** — The operator interface, not the Factory or execution engine.
- **Catalog** — Installation-level collection of explicitly published, reusable definitions. Factories choose versions to import and bind their own resources. Publishing an update does not change consumers. Never export credentials or Run data as definitions.
- **Workflow discovery** — Finding Git-defined Workflows and revisions accessible to a Factory. Not the same as publishing to the shared Catalog.

## Two graph levels

- **Production Line** — Factory-owned orchestration graph stored in PostgreSQL. Describes what work happens and under what conditions. Prefer this term over “pipeline.”
- **Draft / Published Version** — Editable definition versus immutable validated snapshot. Publishing a new version does not rewrite running work.
- **Deployment** — Operational properties of a line: selected published version, target repositories, triggers, integration bindings and approval destinations. Not a separate Automation product. Distinct from deploying the software the line builds.
- **Trigger** — Event or request that starts a Run through a Deployment.
- **Node / Port / Mapping** — Graph element, its typed input or output, and the rule connecting an output to a downstream input.
- **Station** — Node that invokes a Git-defined Workflow. A moving Git selector is allowed; record the resolved commit for each attempt.
- **Workflow** — Independently executable, typed Git-defined graph describing how to accomplish a task. May combine multiple Agents and deterministic operations.
- **Step** — Unit inside a Workflow. Selects an Agent Profile when intelligence is needed; otherwise executes deterministically.
- **Gate** — Evaluates policy or requires approval before progression. A Gate does not implement software.
- **Invocation** — One Production Line calls another with typed inputs and outputs. Proposed execution convention: link child Runs to their parent and bound nesting.
- **Control Node** — Directs execution. Fan Out expands a collection at runtime; a Router selects paths; a Join waits for a defined completion condition. A Work Set tracks items and prerequisites. Version 1alpha1 keeps the top-level graph acyclic; bounded replanning is not an arbitrary back-edge.
- **Blueprint** — Existing runtime graph, not a synonym for either new graph. Retain this name when discussing legacy data.

## Execution and data

- **Run** — One execution of a published line version. A Station Run records one Station's work; an Attempt records one try, including exact inputs and revisions. Retries preserve history.
- **Work Item** — A unit of requested work, such as a proposal or ticket. A Run may create many more.
- **Artifact** — Typed, durable product of work with a schema and provenance. Inputs and outputs may carry values, Artifacts or collections. Validate compatibility; never silently turn a collection into one item.
- **Object / Object Store** — Large content and the service holding it. Proposed contract: pass a small Artifact with immutable object references, size and summary. Tags aid discovery, not identity. Provide scoped put, inspect, search, range-read and retrieval tools so an Agent need not load a whole log. Backend and automatic externalization remain open.
- **Lineage** — Links from outputs to producing attempts, input artifacts and parent work. Enables tracing a failed acceptance test back to a proposal.

## Intelligence, compute and isolation

- **Agent / Agent Profile** — Intelligent worker and its configurable model, reasoning level, capabilities and cost characteristics. Use the least expensive capable profile per Step.
- **Execution Context** — Fresh task-specific instructions, selected inputs, authorized tools and expected outputs. No inherited conversation by default.
- **Budget / Escalation Policy** — Resource ceilings and the conditions under which a Step may request a more capable profile. Escalation cannot lift a ceiling.
- **Worker / Worker Pool** — Registered compute resource and a schedulable group of resources. Workers may run on different machines. The Scheduler matches task requirements to eligible Workers.
- **Execution Environment** — Runtime, dependencies and tools needed to execute work.
- **Sandbox / Sandbox Profile** — Enforced isolation boundary and its required permissions, mounts, network and resource limits. A provider implements isolation. Deny by default; enforce outside the Agent and reject inadequate Workers. Strands Box is a candidate, not a selected dependency.
- **Workspace** — Files available to a task. Ephemeral for one Step or shared across explicitly authorized Steps within a Run. Sharing a checkout does not share credentials, permissions or Agent context.

## Extensibility

- **Plugin** — Versioned extension contributing providers, nodes, Steps, gates, triggers, tools, schemas or designer controls. Declare permissions and compatibility. Proposed lifecycle: install centrally, enable per Factory.
- **Capability / Provider** — Required operation versus its implementation. LiteLLM Gateway is an explicit model-provider target alongside direct providers.
- **Integration / Binding** — Factory-configured provider instance versus the assignment of that instance to a requirement. Portable definitions request capabilities, not another Factory's credentials.

## Governance, recovery and improvement

- **Review / Approval / Intervention** — Feedback, authorization of a specific action, or exceptional human repair after authorized recovery fails. No routine Human Task node. Changed review subjects require fresh approval.
- **Attestation** — Durable evidence binding actor, policy, action and exact subject. Approval of one PR head does not authorize another.
- **Supervisor** — Built-in service outside user lines that detects failures, stalls and unhealthy Auditors. An expected wait for approval is not itself a stall.
- **Incident / Remediation** — Abnormal condition requiring investigation and corrective action to restore flow. Recovery Policy bounds retries, repair authority and escalation.
- **Checkpoint / Resume / Replay** — Durable progress, continuation from that state, or selective re-execution as a new attempt. Reconcile uncertain external effects before retrying. A checkpoint is not necessarily a filesystem snapshot.
- **Auditor** — Investigates Incidents and evaluates process performance. A Finding records evidence; an Improvement Proposal describes a change. The Execution Engine, not the Auditor, applies authorized actions.
- **Telemetry / Baseline / Evaluation** — Measurements, reference performance and controlled comparison. Weighted Objectives rank acceptable alternatives; hard Constraints reject unacceptable ones regardless of score.
- **Improvement Policy** — Propose by default; Optimize only by explicit opt-in within authorized limits. Preserve evidence, version changes, evaluate and roll back regressions. Never expand authority or bypass mandatory review. Keep recovery authority separate from optimization.
