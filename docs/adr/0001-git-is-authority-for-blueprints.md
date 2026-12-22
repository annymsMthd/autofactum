# ADR 0001: Git is the authoring authority for blueprints

- Status: Accepted
- Date: 2026-12-22

Blueprints and machine definitions are reviewed and versioned in Git. Runs pin an immutable commit and content digest. The database may cache validated definitions but does not become an alternative authoring surface.

This makes governance, rollback, and review legible while preventing a running workflow from silently changing its own rules.
