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

Deploys are automatic once the update timer is installed: every 5 minutes the server pulls the `backend` and `frontend` images for `NEXA_TAG` and restarts only the containers that changed. A release is live within about 5 minutes of its `Image` workflow finishing (or 2 minutes after the server starts).

**Release order matters:** merge the backend release, wait until its `Image` run on `main` is green, then merge the frontend release. Otherwise the server may briefly run a frontend that calls an endpoint the old backend doesn't have.

### Install the update timer (once)

```bash
base=https://raw.githubusercontent.com/Kowan-Enjoyer/nexa-backend/main/deploy
sudo curl -fsSL -o /etc/systemd/system/nexa-update.service $base/nexa-update.service
sudo curl -fsSL -o /etc/systemd/system/nexa-update.timer $base/nexa-update.timer
sudo systemctl daemon-reload
sudo systemctl enable --now nexa-update.timer
sudo systemctl start nexa-update.service    # run once now
```

The service assumes the files live in `/home/ec2-user/nexa` (the first-setup location).

```bash
systemctl list-timers nexa-update.timer     # when it runs next
journalctl -u nexa-update -n 50             # what the last runs did
sudo systemctl disable --now nexa-update.timer   # turn automatic deploys off
```

### Deploy by hand

Without the timer, or to deploy immediately:

```bash
cd ~/nexa && docker compose pull && docker compose up -d
```

### Roll back

Set `NEXA_TAG=sha-<commit>` in `.env` (tags are listed on the GHCR package page), then deploy by hand. The timer keeps that version until you set `NEXA_TAG=main` again.

### Update Caddy

The timer leaves Caddy alone. Now and then: `docker compose pull caddy && docker compose up -d`.

## Useful commands

```bash
docker compose ps                       # status
docker compose logs -f backend          # backend logs (JSON)
docker compose logs caddy               # certificate problems show up here
docker compose restart backend
```

## Runbook

All commands run in `~/nexa` on the server.

### A short link is reported as abuse (phishing, malware)

Reports arrive as GitHub issues on the website's repo (linked from the site's Privacy & terms page). Check the target, then disable the link; it answers `410 Gone` from then on, and the row stays for the record:

```bash
docker run --rm -it postgres:18 psql "$(grep ^DATABASE_URL .env | cut -d= -f2-)" \
  -c "UPDATE links SET disabled_at = now() WHERE code = 'aB3xK9q';"
```

Close the issue without repeating the harmful URL in it.

### Change the database password

1. AWS console → RDS → `nexa-db` → Modify → set a new master password (letters and digits only, or URL-encode it) → Apply immediately.
2. Put it into `DATABASE_URL` in `.env` (`nano .env`).
3. Restart the backend with the new value, then check it connected:

```bash
docker compose up -d backend
```

```bash
docker compose logs --since 2m backend
```

### Change upload limits, rate limits or job settings

The settings are listed in `nexa.env.example` (all optional). This needs the `compose.yaml` from 2026-12 or later; re-download it first if it has no `MAX_FILE_SIZE_MB` line (same `curl` as the first setup, **not** `.env`). Then set the value in `.env` and apply it:

```bash
docker compose up -d backend
```

Upload limits (files, file size, total size) are also checked by the website before uploading: change `UPLOAD_LIMITS` in `nexa-frontend/src/lib/files.ts` too and release the frontend, otherwise the site refuses files the server would accept (or the other way round).

### The backend doesn't start

```bash
docker compose logs --tail 50 backend
```

- "invalid configuration": every missing or invalid setting is listed; fix `.env`.
- "qpdf not found at QPDF_PATH": the image is broken (qpdf is part of it); roll back (above) and report it.
- "could not connect to Postgres": RDS is still starting (wait a few minutes after the lab starts; the container retries) or the password changed.

### The server runs out of disk

```bash
df -h /
```

```bash
docker image prune -af && docker system df
```

Uploads are deleted after every request, and leftovers from crashes are removed when the backend starts, so disk use comes from Docker images and logs (capped at 50 MB per container).
