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
```

For the complete local stack:

```bash
cp .env.example .env
# Replace the placeholder POSTGRES_PASSWORD in .env.
docker compose up -d --build --wait
curl --fail http://127.0.0.1:8081/ready
```

See [VISION.md](VISION.md), [ARCHITECTURE.md](ARCHITECTURE.md),
[THREAT-MODEL.md](THREAT-MODEL.md), and the
[self-hosted deployment guide](docs/DEPLOYMENT.md).

## Database migrations

The API embeds SQLx migrations from crates/storage/migrations. On every startup
it connects to PostgreSQL, takes SQLx's migration lock, applies pending
migrations in order, and only then binds the HTTP listener. A failed migration
fails the deployment instead of serving against a partially upgraded schema.

Migrations used during rolling deployments must remain compatible with both the
old and new application versions. Destructive follow-up changes use a later
expand/contract deployment.

## Factory Floor frontend

Factory Floor is a React and strict TypeScript single-page application built with Vite. Local frontend development requires Node.js 22 and npm in addition to the Rust prerequisites:

```bash
cd frontend
npm ci
npm run format:check
npm run lint
npm run typecheck
npm run test
npm run build
npm run dev
```

The Vite development server proxies `/v1`, `/health`, and `/ready` to the local API at `127.0.0.1:8081`; production does not enable cross-origin API access. Docker builds the frontend in a dedicated Node stage and copies only `frontend/dist` into the API image. Generated assets and dependency trees are not committed.
