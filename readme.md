# f1.markuska.cz

Plaintext F1 stats — Formula 1 results, schedule and standings, in the spirit of [plaintextsports.com](https://plaintextsports.com/).

🌐 **Live:** https://f1.markuska.cz

## Stack

- **Rust** (`f1gen`, one binary, no running process) — syncs data, sends Telegram notifications, renders static HTML
- **MiniJinja** templates (`templates/`, ported 1:1 from the former Latte templates)
- **SQLite** (`rusqlite`, bundled) — data store and Telegram de-duplication state
- **Tailwind CSS v4** + Vite — utility-first styling, single CSS bundle (`assets/` → `www/assets/`)
- **nginx** serves the generated files; the footer "Posledná aktualizácia" is an SSI include
- **Jolpica-F1 API** — race data source (https://api.jolpi.ca/ergast/), the community successor to Ergast

The original Nette 3 + Latte + MariaDB app lives in [`legacy-php/`](legacy-php/) for reference.

## Project layout

```
f1/
├── src/
│   ├── main.rs          # CLI: sync → generate → notify
│   ├── jolpica.rs       # throttled API client + response parsing
│   ├── sync.rs          # Jolpica → SQLite (port of the old bin/sync-f1.php)
│   ├── telegram.rs      # race-result notifications (MarkdownV2)
│   ├── db.rs            # schema bootstrap + page queries (port of F1Repository)
│   ├── render.rs        # MiniJinja env + presenter logic
│   ├── site.rs          # page inventory, incremental/full builds, atomic writes
│   └── util.rs          # PHP-compatible date/number helpers, Europe/Bratislava
├── templates/           # base, home, race, standings, seasons, champions, driver, constructor, 404
├── tests/               # cargo tests + Jolpica fixtures
├── assets/              # Tailwind entry (main.css) + main.js → Vite → www/assets/
├── www/                 # static files copied into every release (favicon, icons, manifest)
├── db/schema.sql
├── deploy/              # nginx vhost, cron entry, env file template
├── bin/deploy.sh        # build locally, ship, regenerate
├── bin/migrate-mariadb.py  # one-off MariaDB → SQLite copy (done 2026-12)
└── legacy-php/          # former Nette app (not deployed anymore)
```

## How it works

```
cron */15 ─► f1gen ─► Jolpica-F1 API ─► SQLite
                                          │
                                          ▼
                          static/releases/<stamp>/**/index.html ◄─ nginx (try_files + SSI)
                                          │
                                          ▼
                                  Telegram (new race results only, after the build)
```

- **Incremental run** (every cron run): pages of the synced season + global pages
  (`/`, `/seasons`, `/standings`, `/champions`, 404) are re-rendered; only the current season is
  fetched from Jolpica, older seasons stay in SQLite as they are; a file is rewritten only when its
  bytes changed (temp file + rename, so a page is never half-written). Time-dependent
  pages (countdown, "live"/"next" markers) are therefore at most 15 min old; the home
  page countdown is additionally refreshed in the browser.
- **Full run** (`--full`, first run, new season in the DB, or changed templates/assets):
  everything (~4 400 pages) is rendered into a fresh `releases/<stamp>` directory and the
  `site` symlink is swapped atomically; the previous release is kept, older ones pruned.
- **Telegram de-duplication**: results of a session are imported only once; the first import
  of a main-race classification queues a notification (`pending_notifications`, same
  transaction). The queue is sent only after the site was generated, so a failed build keeps
  the message for the next run; a failed send is retried on up to 3 runs.

```bash
f1gen [--full] [--no-sync] [--no-notify] [--year YYYY] [--config FILE]
f1gen --backup DIR [--config FILE]     # copy the DB to DIR/f1-YYYY-MM-DD.sqlite, keep 14
```

Restore: stop cron (or wait for a run to finish), `cp backup/f1-<date>.sqlite f1.sqlite`
as user `f1`, remove stale `f1.sqlite-wal`/`-shm`, then `f1gen --no-sync --full`.

Configuration (env vars or `--config` env file): `F1_ROOT` (site root with `site` symlink
and `releases/`), `F1_DB`, `F1_PUBLIC` (static assets to copy), `TELEGRAM_BOT_TOKEN`,
`TELEGRAM_CHAT_ID`.

## Local dev

The toolchain is pinned in `rust-toolchain.toml` (rustup installs it on first use); CI
(`.github/workflows/ci.yml`) runs clippy (`-D warnings`) and the tests on every push to master.

```bash
npm ci && npm run build                     # www/assets + manifest
cargo test && cargo clippy --all-targets
F1_ROOT=/tmp/f1 F1_PUBLIC=www cargo run -- --full   # sync + build into /tmp/f1/site
python3 -m http.server -d /tmp/f1/site 8000          # (no SSI footer locally)
```

## Production (f1.markuska.cz)

| Path | What |
|---|---|
| `/var/www/f1/gen/f1gen` | binary (built on the Mac with `cargo zigbuild`, never on the server) |
| `/var/www/f1/gen/f1gen.env` | config incl. Telegram secrets (owner `f1`, `chmod 600`) |
| `/var/www/f1/gen/public/` | Vite build + favicon etc. |
| `/var/www/f1/data/f1.sqlite` | data |
| `/var/www/f1/static/site` → `releases/<stamp>` | nginx root |
| `/etc/cron.d/f1gen` | `*/15` run as user `f1`, log in `/var/log/f1-sync.log`; daily 03:40 backup (see `deploy/f1gen.cron`) |
| `/var/www/f1/data/backup/` | `f1gen --backup DIR`: `VACUUM INTO` copy `f1-YYYY-MM-DD.sqlite`, newest 14 kept (same disk — guards against a bad sync/migration, not disk loss) |
| `/etc/nginx/sites-available/f1.markuska.cz` | see `deploy/nginx-f1.markuska.cz.conf` |

The cron file is not installed by the deploy script: after changing `deploy/f1gen.cron`, run
`sudo install -m 644 deploy/f1gen.cron /etc/cron.d/f1gen` on the server.

Deploy: `bin/deploy.sh` (tests, cross-compiles for glibc 2.39, builds assets, rsyncs,
regenerates the site — template/asset changes trigger a full rebuild — and smoke-tests).

Migrated from Nette/MariaDB on 2026-12-02. On 2026-12-03 the MariaDB `f1` database (dump in
`/root/db-backup-20261203/f1.sql.gz`), the disabled PHP-FPM pool and cron and the old checkout in
`/var/www/f1/app` were deleted; the PHP code stays in [`legacy-php/`](legacy-php/).

## Routes

| URL | Page |
|---|---|
| `/` · `/season/<year>` | Home — season overview, next event + countdown, last winner / champion |
| `/seasons` | All seasons |
| `/champions` | World champions — every season's driver + constructor champion, title tallies (≥ 2) |
| `/race/<meetingKey>` | Race — all sessions of one meeting with results |
| `/standings` · `/standings/<year>` | Standings — driver + constructor championship |
| `/driver/<id>[/<year>]` | Driver — season stats + race-by-race results |
| `/constructor/<id>[/<year>]` | Constructor — drivers + per-round results |

## Jolpica-F1 caveats

- **Rate limit:** community API (~4 req/s burst, 500/h sustained for anon). f1gen throttles to 300 ms between calls, retries up to 6× and on HTTP 429 waits out `Retry-After` (5–600 s) — but only within the run's time budget: 3 min for a cron run (well under the 15-min interval; runs never overlap thanks to a `flock` on `$F1_ROOT/.f1gen.lock`), 1 h for an explicit `--year` backfill. A regular run makes ~3 requests.
- **Outages:** a failed schedule request fails the run (exit 1; the site is still re-rendered from SQLite). Only a *successful but empty* schedule of a season not yet in the DB (new year, calendar not published) falls back to the previous year. Failed result/standings requests count as "no data yet" and are retried on the next run.
- **Result lag:** classifications usually appear within ~1h of a session. The cron fills gaps on subsequent runs.
- **No telemetry:** Ergast-style data only (results/standings) — no live timing, weather or race-control feeds.
- **Synthetic keys:** Ergast has no numeric meeting/session keys, so the sync derives them: `meeting_key = year*100 + round`, `session_key = meeting_key*10 + offset` (Race 0, Qualifying 1, Sprint 2, Sprint Q 3, FP1–3 4–6). Sprint is stored as `session_type='Race'`, `session_name='Sprint'`; the driver/constructor tables add its points to the weekend (official standings come from Jolpica's standings endpoints, so in dropped-scores seasons before 1991 the per-race sum can exceed the total).
- **Endpoints used:**
  - `/{year}/races` — schedule + per-weekend session times
  - `/{year}/{round}/results` — race classification
  - `/{year}/{round}/sprint` — sprint classification
  - `/{year}/{round}/qualifying` — qualifying classification

## Roadmap / ideas

- [x] Driver detail page (`/driver/<number>`) — season stats, race-by-race results
- [x] Constructor detail page
- [x] Historical seasons selector
- [ ] Live timing widget during race weekends (auto-refresh while session is active)
- [x] Sprint points on driver/constructor pages — the per-race table shows the weekend total (race + sprint, breakdown in the cell's tooltip; sprint position as its own column on the driver page, a "Šprint:" line on the constructor page), so it adds up to the season total
- [ ] Fastest lap / pole position bonus tracking
- [ ] RSS feed of race results

## License

[MIT](LICENSE). Data © Formula 1, fetched via the Jolpica-F1 API (free, unaffiliated).
