## 1. Configuration
- [ ] 1.1 Add scoped subscription storage, API and Factory Floor controls with authorization and disabled defaults.
- [ ] 1.2 Verify revoked, disabled and cross-scope routes cannot deliver.
## 2. Delivery
- [ ] 2.1 Capture terminal failures across all executors in a transactional outbox; test duplicate transitions and restart.
- [ ] 2.2 Implement communication contract, Discord and fake adapter tests, safe payloads, trusted links and mention suppression.
- [ ] 2.3 Exercise independent retries, exhausted and uncertain delivery, receipts and disabled routes.
## 3. Dogfood
- [ ] 3.1 Document receiver setup and verify matching, forged, duplicate and stale events with read-only lookup.
- [ ] 3.2 Demonstrate a controlled failed Run reaches a test channel once, preserving Run state; attach redacted evidence to #85.
