## 1. Admission
- [x] 1.1 Define measured versioned profiles and pinned tools; preserve Lightweight limits.
- [x] 1.2 Bind grants, runner and receipts; test mismatch, forged inputs, unknown profiles, revocation and restart.
## 2. Enforcement
- [x] 2.1 Verify effective CPU, RAM, swap, PID, process, scratch, concurrency, output and timeout limits; test missing controllers and cleanup.
- [x] 2.2 Verify filesystem, credential and network isolation and browser sandbox retention.
## 3. Evidence
- [x] 3.1 Reproduce offline clean frontend CI and a rendered browser interaction against its exact build.
- [x] 3.2 Document numeric limits, provenance, rollback and remaining #80 canary requirements. Leave intake off.

  Verified offline on 2026-12-25 against Build source commit `363cf792425939954cd24e9c0a50b1823045a430`, frontend tree `ae85b944310098ebf7fc47397926c491c1ebe3d6`, lock `dd61ac7ff10851abd0cbdc4729b277c1f3eac78072a6c89cf3a3f443793c60c9`, and Browser manifest `68fb7ff02811de6eb7da2a282b0e665bc5c51560989590e52db4209be23f6f51`. Build remained bounded to 1 CPU, 768 MiB RAM, zero swap, 96 tasks, 8 GiB address space, 512 MiB work tmpfs, 16 MiB shared memory and the documented deadlines; the observed run used 574,615,552 bytes, 47 tasks and 19.5 seconds. Browser remained bounded to 1 GiB and 192 tasks; Chromium 145 used 212,992,000 bytes, 141 tasks and 0.7 seconds. The offline coordinator grant, denial, restart and real-dispatch fixtures passed with disposable PostgreSQL. Rollback is still revocation plus disabling the expanded pools; normal Build/Browser admission remains denied with no fallback. The separately authorized reviewed #80 live canary, deployment pool activation and production rollout remain outstanding. See `docs/DOGFOOD.md` for the runbook and threat boundaries.
