# Autofactum

**The governed autonomous software factory.**

Autofactum executes durable, auditable software-delivery workflows while keeping consequential actions behind explicit policy and approval gates.

## Status

This repository is at the foundation stage. The first milestone is a provider-neutral walking skeleton using deterministic fixture adapters.

## Development

Prerequisites: Rust 1.92+ and Docker Compose.

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
docker compose up -d postgres
export DATABASE_URL=postgres://autofactum:autofactum-development-only@127.0.0.1:5432/autofactum
cargo run -p autofactum-api
```

See [VISION.md](VISION.md), [ARCHITECTURE.md](ARCHITECTURE.md), and [THREAT-MODEL.md](THREAT-MODEL.md).

## Database migrations

The API embeds SQLx migrations from crates/storage/migrations. On every startup
it connects to PostgreSQL, takes SQLx's migration lock, applies pending
migrations in order, and only then binds the HTTP listener. A failed migration
fails the deployment instead of serving against a partially upgraded schema.

Migrations used during rolling deployments must remain compatible with both the
old and new application versions. Destructive follow-up changes use a later
expand/contract deployment.
