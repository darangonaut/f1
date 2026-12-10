//! f1gen — syncs F1 data from Jolpica into SQLite, regenerates the static site served by
//! nginx and then sends Telegram notifications for new race results. Run from cron; exits.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use chrono::Utc;

use f1gen::{config::Config, db, jolpica, render, site, sync, telegram};

const USAGE: &str = "usage: f1gen [--full] [--no-sync] [--no-notify] [--year YYYY] [--config FILE]
       f1gen --backup DIR [--config FILE]

  --full        rebuild every page into a fresh release and swap it in
  --no-sync     skip the Jolpica sync (render only)
  --no-notify   import results without sending Telegram messages
  --year YYYY   sync a specific season (default: current, falls back to previous)
  --config FILE env file with F1_ROOT, F1_DB, F1_PUBLIC, TELEGRAM_BOT_TOKEN, TELEGRAM_CHAT_ID
  --backup DIR  only copy the database to DIR/f1-YYYY-MM-DD.sqlite, keep the newest 14";

/// Daily backups kept by `--backup`.
const BACKUPS_KEPT: usize = 14;

struct Args {
    full: bool,
    sync: bool,
    notify: bool,
    year: Option<i32>,
    config: Option<PathBuf>,
    backup: Option<PathBuf>,
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        full: false,
        sync: true,
        notify: true,
        year: None,
        config: None,
        backup: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--full" => a.full = true,
            "--no-sync" => a.sync = false,
            "--no-notify" => a.notify = false,
            "--year" => a.year = Some(it.next().context("--year needs a value")?.parse()?),
            "--config" => a.config = Some(it.next().context("--config needs a value")?.into()),
            "--backup" => a.backup = Some(it.next().context("--backup needs a value")?.into()),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}\n{USAGE}"),
        }
    }
    Ok(a)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("[f1gen] error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = parse_args()?;
    let cfg = Config::load(args.config.as_deref())?;
    let started = Instant::now();
    let now = Utc::now();

    if let Some(dir) = &args.backup {
        let conn = db::open(&cfg.db)?;
        let local_day = now.with_timezone(&f1gen::util::LOCAL_TZ).date_naive();
        let path = db::backup(&conn, dir, local_day, BACKUPS_KEPT)?;
        println!("[backup] {} ({:.2}s)", path.display(), started.elapsed().as_secs_f64());
        return Ok(());
    }

    std::fs::create_dir_all(&cfg.root)?;
    let lock = std::fs::File::create(cfg.root.join(".f1gen.lock"))?;
    if lock.try_lock().is_err() {
        println!("[f1gen] another run is in progress, exiting");
        return Ok(());
    }

    if let Some(dir) = cfg.db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn = db::open(&cfg.db)?;

    let mut synced_year = None;
    let mut sync_error = None;
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("rustls provider already installed"))?;
    if args.sync {
        // A cron run must finish well before the next one; an explicit backfill may wait longer.
        let budget = if args.year.is_some() {
            jolpica::BACKFILL_BUDGET
        } else {
            jolpica::CRON_BUDGET
        };
        let mut api = jolpica::Jolpica::new(budget)?;
        match sync::run(&mut conn, &mut api, args.year, now) {
            Ok(outcome) => synced_year = Some(outcome.year as i64),
            // The pages are still re-rendered from what is stored (countdowns, "next" markers),
            // but the run fails so the outage shows up in the log and the exit code.
            Err(e) => sync_error = Some(e),
        }
        println!(
            "[sync] {} API requests, {:.1}s",
            api.requests,
            started.elapsed().as_secs_f64()
        );
    }

    generate(&cfg, &conn, args.full, synced_year)?;
    // Only now that the race page exists: a failed generate leaves the queue for the next run.
    let mut tg =
        telegram::Telegram::from_config(cfg.telegram_token.clone(), cfg.telegram_chat.clone())?;
    telegram::notify_pending(
        &conn,
        tg.as_mut().map(|t| t as &mut dyn telegram::Notifier),
        args.notify,
    )?;
    if let Some(e) = sync_error {
        return Err(e.context("sync failed, site re-rendered from stored data"));
    }
    println!("[f1gen] total {:.2}s", started.elapsed().as_secs_f64());
    Ok(())
}

fn generate(
    cfg: &Config,
    conn: &rusqlite::Connection,
    force_full: bool,
    synced_year: Option<i64>,
) -> Result<()> {
    let t = Instant::now();
    let now = Utc::now();
    let manifest_path = cfg.public.join("assets/.vite/manifest.json");
    let manifest = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("read {}", manifest_path.display()))?;
    let renderer = render::Renderer::new(render::asset_tags_from_manifest(&manifest)?)?;

    let layout = site::Layout {
        root: cfg.root.clone(),
    };
    let years = db::available_years(conn)?
        .iter()
        .map(|y| y.to_string())
        .collect::<Vec<_>>()
        .join(",");
    // Anything that changes every page: templates, binary version, asset hashes, set of seasons.
    let signature = format!(
        "{}|{:016x}|{}",
        env!("CARGO_PKG_VERSION"),
        f1gen::templates_hash(),
        renderer_assets_sig(&manifest)
    );

    let current = layout.current();
    let reason = if force_full {
        Some("--full")
    } else if current.is_none() {
        Some("no site yet")
    } else if db::get_state(conn, "years")?.as_deref() != Some(years.as_str()) {
        Some("season list changed")
    } else if db::get_state(conn, "signature")?.as_deref() != Some(signature.as_str()) {
        Some("templates/assets changed")
    } else {
        None
    };

    match (reason, current) {
        (None, Some(cur)) => {
            let year = match synced_year {
                Some(y) => y,
                None => db::latest_year(conn)?.unwrap_or(0),
            };
            let pages = site::plan_into(conn, Some(year), Some(&cur))?;
            let st = site::build(&renderer, conn, &cur, &pages, now)?;
            println!(
                "[gen] incremental (season {year}): {} pages rendered, {} written, {:.2}s",
                st.rendered,
                st.written,
                t.elapsed().as_secs_f64()
            );
        }
        (reason, _) => {
            let release = layout.new_release(now)?;
            let res = (|| -> Result<site::Stats> {
                site::copy_public(&cfg.public, &release)?;
                let pages = site::plan(conn, None)?;
                site::build(&renderer, conn, &release, &pages, now)
            })();
            let st = match res {
                Ok(st) => st,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&release);
                    return Err(e);
                }
            };
            layout.activate(&release, 2)?;
            println!(
                "[gen] full ({}): {} pages → {}, {:.2}s",
                reason.unwrap_or("first build"),
                st.rendered,
                display(&release),
                t.elapsed().as_secs_f64()
            );
        }
    }
    db::set_state(conn, "years", &years)?;
    db::set_state(conn, "signature", &signature)?;
    Ok(())
}

fn renderer_assets_sig(manifest: &str) -> String {
    render::asset_tags_from_manifest(manifest)
        .map(|t| format!("{:016x}", f1gen::fnv1a(t.as_bytes())))
        .unwrap_or_default()
}

fn display(p: &Path) -> String {
    p.display().to_string()
}
