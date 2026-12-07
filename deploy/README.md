# Deployment

Runs NEXA on one Linux server with Docker:

- **Caddy** terminates HTTPS (automatic Let's Encrypt certificates) and routes by hostname.
- **frontend** (`ghcr.io/kowan-enjoyer/nexa-frontend`) serves the website.
- **backend** (`ghcr.io/kowan-enjoyer/nexa-backend`) serves the API and short links. It is not exposed directly.
- **PostgreSQL** is external (Amazon RDS); migrations run when the backend starts.

Images are built by each repo's `Image` workflow: pushes to `main` publish the `:main` tag, pushes to `dev` publish `:dev`.

## First setup on the server

```bash
mkdir -p ~/nexa && cd ~/nexa
base=https://raw.githubusercontent.com/Kowan-Enjoyer/nexa-backend/main/deploy
curl -fsSLO $base/compose.yaml -fsSLO $base/Caddyfile -fsSLo .env $base/nexa.env.example
nano .env                      # fill in APP_HOST, API_HOST, DATABASE_URL
docker compose up -d
```

## Deploy a new version

After a release reaches `main` and its `Image` workflows finish:

```bash
cd ~/nexa && docker compose pull && docker compose up -d
```

Roll back: set `NEXA_TAG=sha-<commit>` in `.env`, then run the same commands.

## Useful commands

```bash
docker compose ps                       # status
docker compose logs -f backend          # backend logs (JSON)
docker compose logs caddy               # certificate problems show up here
docker compose restart backend
```

Take a short link down:

```bash
docker run --rm -it postgres:18 psql "$(grep ^DATABASE_URL .env | cut -d= -f2-)" \
  -c "UPDATE links SET disabled_at = now() WHERE code = 'aB3xK9q';"
```
