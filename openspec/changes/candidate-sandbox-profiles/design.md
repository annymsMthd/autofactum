## Context
Implement against #87. Separate virtual mappings from collective physical consumption. A profile is a fixed, versioned operator policy, not resource values supplied by a job.

## Decisions
Use a dedicated authenticated runner per profile with a fixed policy and isolated service budget. Match the trusted grant, request and local profile digest before launch. Bind profile, toolchain and command to the Run, candidate and test receipt; legacy grants only select Lightweight. Never reuse legacy receipts for expanded profiles.

For Build and Browser require effective finite cgroup CPU quota, aggregate memory and PID ceilings, zero swap, bounded concurrency, process address space, files, temporary storage, output and wall time. Check actual controls rather than trusting configuration. Kill descendants and discard scratch state on timeout. Pin numeric envelopes from measured isolated trials and commit fixtures before enabling either profile. No unbounded presets.

Keep source read-only; use a bounded disposable copy for writable build paths. Supply pinned offline dependencies. Browser consumes only verified output for the same candidate via sandbox-local transport. Retain browser sandboxing, no external egress or host credentials. Neither profile implies the other.

## Rollout
Validate profiles independently; disable expanded pools and revoke grants on rollback. Fail pending work rather than silently rerouting. Human-only approval and exact-tree publication remain unchanged.
