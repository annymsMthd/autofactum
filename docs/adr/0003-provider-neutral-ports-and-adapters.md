# ADR 0003: Use provider-neutral ports and adapters

- Status: Accepted
- Date: 2026-12-22

Domain and workflow contracts name capabilities such as `scm.read_repository` and `tracker.update_work_item`, not vendors. Deployment configuration binds those ports to GitHub, Bitbucket, Jira, Slack, Discord, Strands, or fixture adapters.

Provider-specific semantics remain in adapters. The domain model exposes only the portable behavior Autofactum can govern consistently.
