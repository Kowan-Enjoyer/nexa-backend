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

Take a short link down:

```bash
docker run --rm -it postgres:18 psql "$(grep ^DATABASE_URL .env | cut -d= -f2-)" \
  -c "UPDATE links SET disabled_at = now() WHERE code = 'aB3xK9q';"
```
