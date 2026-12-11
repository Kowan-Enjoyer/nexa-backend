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

Some tests check generated PDFs with `qpdf` (`sudo apt install qpdf`, or point `QPDF_PATH` at a binary). The 20-photo benchmark is skipped by default: `cargo test --release --test image_to_pdf -- --ignored --nocapture`.

Tests in modules named `db` use `#[sqlx::test]`, which creates a fresh, migrated database per test, so they need Postgres running and `DATABASE_URL` set (as in `.env.example`). Without a database, run the rest with `cargo test -- --skip db::`.

SQL queries are checked at runtime, not at compile time, so building needs no database. The `db` tests cover every query.

## Database

New migration: `cargo sqlx migrate add --sequential <name>` (needs `cargo install sqlx-cli --no-default-features --features rustls,postgres --version 0.9.1`). Migrations never change once merged; add a new one instead.

Take a short link down (it then answers 410 Gone):

```sql
UPDATE links SET disabled_at = now() WHERE code = 'aB3xK9q';
```

## Docker image and deployment

`Dockerfile` builds the production image (`docker build -t nexa-backend .`). The `Image` workflow publishes it to `ghcr.io/kowan-enjoyer/nexa-backend` on every push to `main` (tag `main`) and `dev` (tag `dev`). `deploy/` holds the single-server setup (Docker Compose + Caddy for HTTPS, plus a systemd timer that deploys new `main` images automatically); see [deploy/README.md](deploy/README.md).

## Configuration

All settings come from environment variables; see `.env.example`. The server validates them at startup and lists every missing or invalid variable at once.

### File uploads

File tools share one pipeline (`upload.rs` + `jobs.rs`):

- Files arrive as `multipart/form-data`, every file in a field named `files`, in the order they should be processed.
- Each file is streamed to its own `nexa-*` directory under `TEMP_DIR` and deleted when the request ends, whatever the outcome. Leftovers from a crash are removed at startup.
- Limits are checked while bytes arrive: `MAX_FILES_PER_REQUEST` (413 `too_many_files`), `MAX_FILE_SIZE_MB` (413 `file_too_large`), `MAX_REQUEST_SIZE_MB` (413 `request_too_large`).
- The type comes from the file's first bytes (JPEG, PNG, or `%PDF-` within the first 1 KB), never from its name: a mismatch is 415 `unsupported_file_type`. Other errors: 400 `unexpected_field`, `no_files`, `not_enough_files`, `invalid_multipart`.
- Upload routes share one per-IP rate limit (`RATE_LIMIT_UPLOADS_*`), checked before any bytes are read.
- At most `MAX_CONCURRENT_JOBS` files are processed at once. Others wait up to `JOB_QUEUE_WAIT_SECS`, then get 503 `busy`; a job running longer than `JOB_TIMEOUT_SECS` gets 503 `processing_timeout`.

## Project layout

```
src/
├── main.rs       # startup: config → logging → database → temp-dir cleanup → serve
├── lib.rs        # build_app(): the router shared by main and the tests
├── config.rs     # typed configuration from env vars
├── error.rs      # AppError → { "error", "code" } JSON responses
├── state.rs      # AppState shared by handlers
├── upload.rs     # file uploads: stream multipart to a temp dir with limits and type checks
├── jobs.rs       # file processing: concurrency cap, timeouts, PDF responses, temp cleanup
├── db.rs         # Postgres pool and migrations
├── http.rs       # middleware: request IDs, logging, CORS, headers, body limit, rate limiting
├── telemetry.rs  # logging setup
└── tools/        # one module per tool, registered in tools/mod.rs
    ├── shortener/     # handlers, code generation, URL validation, queries, HTML error pages
    └── image_to_pdf/  # handler + convert.rs (pure function: images → PDF)
migrations/       # SQL migrations, applied at startup
tests/            # integration tests
```

## API

| Method | Path | Description |
|---|---|---|
| `GET` | `/health` | Liveness check: `200 {"status":"ok"}` |
| `POST` | `/api/links` | Body `{"url": "https://...", "alias": "optional-ending"}` → `201 {"code", "short_url", "url"}`. Without `alias`, a random 7-character code is generated. Rate-limited per IP |
| `GET` | `/{code}` | `302` to the link's target; HTML `404` (unknown) or `410` (disabled) |
| `POST` | `/api/pdf/from-images` | `multipart/form-data`, field `files` repeated in order, JPG/PNG, at least 1 → `200 application/pdf` (`nexa-images.pdf`). One page per image at A4 width, upright (EXIF), transparency on white. `422 image_unreadable` / `image_too_large` (over `MAX_IMAGE_PIXELS`). Upload rate limit |
| `GET` | `/` | `302` to the website (`FRONTEND_URL`) |

API errors are always JSON: `{ "error": "message", "code": "stable_code" }`. A `429` also carries `Retry-After` (seconds).

Links are refused (`400 invalid_url`) unless they are `http(s)`, at most 2048 characters, without a username or password, and point to a public host. That rules out `localhost`, private and link-local IPs, single-label names, and this service's own hosts.

A custom ending (`alias`) must be 3–32 characters from `A–Z a–z 0–9 - _`, start and end with a letter or digit, and not be a reserved word such as `api` or `health` (`400 invalid_alias`). Endings are case-sensitive and first come, first served: a taken one gets `409 alias_taken`.
