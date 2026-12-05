# nexa-backend
Network of EXtensible Applications Backend Repository

Rust API for NEXA: short links, image to PDF, and PDF merging.
Stack: axum on tokio, PostgreSQL via sqlx.

## Prerequisites

- Rust via [rustup](https://rustup.rs). The exact version is pinned in `rust-toolchain.toml` and installed automatically.
- Docker (for the local Postgres). On WSL, enable Docker Desktop → Settings → Resources → WSL integration.

## Run locally

```bash
docker compose up -d          # Postgres 18 on localhost:5433
cp .env.example .env          # first time only
cargo run                     # http://localhost:8080
curl localhost:8080/health    # {"status":"ok"}
```

Migrations in `migrations/` run automatically at startup.

The local database listens on port **5433**, not 5432, so it can't clash with a Postgres already installed on your machine.

## Checks (same as CI)

```bash
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
```

## Configuration

All settings come from environment variables; see `.env.example`. The server validates them at startup and lists every missing or invalid variable at once.

## Project layout

```
src/
├── main.rs       # startup: config → logging → database → serve
├── lib.rs        # build_app(): the router shared by main and the tests
├── config.rs     # typed configuration from env vars
├── error.rs      # AppError → { "error", "code" } JSON responses
├── state.rs      # AppState shared by handlers
├── db.rs         # Postgres pool and migrations
├── http.rs       # middleware: request IDs, logging, CORS, headers, body limit
├── telemetry.rs  # logging setup
└── tools/        # one module per tool, registered in tools/mod.rs
tests/            # integration tests
```

## API

| Method | Path | Description |
|---|---|---|
| `GET` | `/health` | Liveness check: `200 {"status":"ok"}` |

Errors are always JSON: `{ "error": "message", "code": "stable_code" }`.
