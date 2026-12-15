# Deploy

Production deployment assets for Huuk. The public website is maintained in the separate `teenueng-site` repository.

| File | Purpose |
| --- | --- |
| `docker-compose.vm.yml` | Self-hosted Huuk stack: PostgreSQL, Rust API, Caddy/edge and Cloudflare Tunnel |
| `docker-compose.prod.yml` | Containerized production stack |
| `docker-compose.dev.yml` | Local PostgreSQL development database |
| `Dockerfile.app` | Huuk application image |
| `Caddyfile*` | Edge proxy examples |
| `init-env.sh` | Creates a local deployment env file |
| `.env.vm.example` | Environment template; copy to `.env.vm` and never commit it |

## Production

```bash
cp deploy/.env.vm.example deploy/.env.vm
# edit deploy/.env.vm
docker compose --env-file deploy/.env.vm -f deploy/docker-compose.vm.yml up -d --build
```

The server is designed to run behind Cloudflare Tunnel; application and database ports stay off the public internet.

## Media uploads (Cloudflare R2)

Brand images and fonts upload through the API with enforced limits (images:
4 MB + 32–500 px bounds, covers 640×360–1920×1920; fonts: 2 MB). TikTok
publishing pulls video from a public https URL (max 2000 chars, validated
server-side); no extension check, since signed URLs often carry none.

When all four `R2_*` variables are set (`R2_ACCOUNT_ID`, `R2_BUCKET`,
`R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, optional `R2_ENDPOINT`), uploads go
to the bucket instead of the `huuk-data` volume; otherwise the server keeps
using local storage and a partial R2 config logs a warning at boot (no crash).
Use a bucket-scoped R2 API token (R2 > Manage R2 API Tokens).

Production checklist:
- For TikTok `PULL_FROM_URL` and publicly rendered media, the bucket (or the
  fronting host) must serve the exact media URLs publicly — TikTok rejects
  unverified hosts with `403 url_ownership_unverified`.
- Uploads survive container rebuilds either way (R2 bucket or the `huuk-data`
  / `huuk-pgdata` volumes); verify by redeploying and re-rendering a
  previously uploaded image.

## Security

`deploy/.env.vm` contains secrets and is gitignored. Back it up securely, rotate credentials if it is exposed, and never add it to git.
