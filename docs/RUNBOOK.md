# Huuk production runbook (#23)

How a new operator deploys, verifies, rolls back, and gets help. The deploy
itself is automated (CI Stage 4 on every push to `main`); this covers access,
manual verification, and recovery.

## 1. Access

- **Tailscale first**: the VM is reached over Tailscale (`100.97.80.100`).
  Public SSH/80/443 intermittently time out from some networks — always try
  Tailscale before assuming the VM is down.
- **SSH key**: the `teenueng_deploy` key (private key lives with the operator,
  never in the repo). `ssh -i ~/.ssh/teenueng_deploy teenueng@100.97.80.100`.
- **Firewall**: ports 22/80/443 are restricted to the operator ranges. If you
  opened them to the world for debugging, close them again afterwards.
- **App checkout on the VM**: `/home/teenueng/huuk-teenueng` (confirm on the
  box if it moved). Secrets live in `deploy/.env.vm` (gitignored) — never
  commit, never paste into chat.

## 2. Deploy (normal path — usually automatic)

CI Stage 4 runs on the VM after Stages 1–3 pass: fetch, `reset --hard
origin/main`, `docker compose build app`, one-off `--run-migrations-only`,
`up -d` with the `tunnel` profile.

Manual equivalent on the VM:

```bash
cd /home/teenueng/huuk-teenueng
git fetch --prune origin
git reset --hard origin/main
docker compose --env-file deploy/.env.vm \
  -f deploy/docker-compose.vm.yml build app
docker compose --env-file deploy/.env.vm \
  -f deploy/docker-compose.vm.yml run --rm app --run-migrations-only
docker compose --env-file deploy/.env.vm \
  -f deploy/docker-compose.vm.yml --profile tunnel up -d
```

## 3. Verify after every deploy

1. `docker compose -f deploy/docker-compose.vm.yml ps` — `huuk-app` healthy,
   `huuk-postgres` healthy, `huuk-migrate` completed.
2. `curl -fsS http://127.0.0.1:8787/api/health` — must return 200.
3. Log in on the public URL, plan a month, build a post, publish once per
   connected platform; check the post URL resolves. The full connect / sync /
   publish matrix lives in `docs/E2E_CONNECT_SYNC_PUBLISH.md`.
4. `docker compose -f deploy/docker-compose.vm.yml logs --tail 50 app` — no
   startup warnings (missing `COMPOSIO_MCP_API_KEY`, `uak_` REST key, and
   `ADMIN_*`/demo-mode warnings are all fail-visible at boot).

## 4. Rollback

Images are rebuilt from git, so rollback is a checkout + rebuild:

```bash
cd /home/teenueng/huuk-teenueng
git fetch --prune origin
git reset --hard <last-good-sha>
docker compose --env-file deploy/.env.vm \
  -f deploy/docker-compose.vm.yml up -d --build
```

Then re-run the verify steps above. Migrations are additive-only by
convention — a rollback never needs a down-migration; if a deploy added a
migration, the one-off runner applies it again harmlessly.

## 5. Backup

- **Postgres** (`huuk-pgdata` volume) is the durable snapshot: back it up
  before risky changes
  (`docker run --rm -v huuk-vm_huuk-pgdata:/data -v /srv/teenueng/backups:/b
  alpine tar czf /b/pgdata-$(date +%F).tgz -C /data .`).
- **`huuk-data`** (uploads + `store.json` fallback) rides the same backup.
- **`deploy/.env.vm`** is backed up separately, encrypted, off the VM.

## 6. xver escalation

When the xver web console itself is unreachable or its network drops (not the
Huuk app — the console): collect the failing URL, timestamp, and a traceroute,
then escalate through the xver support channel with those three items. Do not
reboot the VM for a console-side outage; the tunnel keeps serving traffic.
