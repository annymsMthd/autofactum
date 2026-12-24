# Autofactum delivery plan
Review draft · 2026-12-23 · [Vocabulary](GLOSSARY.md) · [Baseline](GAP-ANALYSIS.md)
Git holds decisions and behavior. GitHub issues track execution; link each issue to its change, Run and PR. This plan proposes sequencing, not changes to live issues.

## Phase 0 — build with the Factory
Use [bootstrap #10](https://github.com/annymsMthd/autofactum/issues/10) and [#9](https://github.com/annymsMthd/autofactum/issues/9) to record a real issue-to-PR run. Start with a reviewed new-file task where necessary. Follow [intake and approval rules](DOGFOOD.md); never trigger an epic. Record unsupported work and use the minimum external help required. Required review is not failure.

## First three feature candidates
1. [#80](https://github.com/annymsMthd/autofactum/issues/80) — [patches and screenshots](../openspec/changes/patch-review-artifacts/proposal.md). Exit: a real UI PR with tested edits and linked evidence, no reconstruction.
2. Factory ownership — backfill existing records into a default Factory. Verify counts, references, rollback and refusal of ownerless new records on a database copy.
3. Factory access isolation — prove two Factories cannot read, schedule or mutate each other's data, including background jobs. Do not enable a second live Factory until this passes.

## Beyond the first review
- Phase 1: complete isolation, governance and budget boundaries.
- Phase 2: scoped Git discovery, distributed Workers, sandbox enforcement, plugins and LiteLLM.
- Phase 3: deliver [#37](https://github.com/annymsMthd/autofactum/issues/37) executable Stations, designer and line-owned deployment configuration. Avoid duplicate triggers during migration.
- Phase 4: demonstrate proposal-to-proof fan-out, nested lines and selective recovery.
- Phase 5: evaluate governed improvement and Catalog reuse. Propose by default.

## Operating rules
For substantive changes draft OpenSpec proposal, requirements with observable scenarios, design and tasks. Run strict validation and obtain explicit spec approval before implementation. Reapprove scope changes. Map scenarios to test evidence; independently review exact results before merge. Archive accepted changes into canonical specs and update roadmap links. Keep architecture decisions in ADRs.

After every three delivered features and each milestone, Frank records a [review](retrospectives/TEMPLATE.md) in a dated file. Count accepted features once, not PRs or retries. Review immediately on a governance failure or the same blocker twice. Update this plan, gap analysis and affected issue priorities with the approved decision before the next batch.
