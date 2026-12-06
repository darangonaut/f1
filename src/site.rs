//! Static output: which pages exist, where they live on disk, and safe writing.
//!
//! Layout: `<root>/site` is a symlink to `<root>/releases/<stamp>`. A full build renders
//! into a fresh release directory and swaps the symlink atomically, so visitors see either
//! the old or the new site, never a half-written one. An incremental build rewrites only
//! pages whose bytes changed, each via temp file + rename (atomic per page).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use rusqlite::Connection;

use crate::db;
use crate::render::Renderer;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Page {
    Home,
    Season(i64),
    Seasons,
    Champions,
    Standings(Option<i64>),
    Race(i64),
    Driver(String, Option<i64>),
    Constructor(String, Option<i64>),
    NotFound,
}

impl Page {
    /// Path of the generated file relative to the site root.
    pub fn file(&self) -> String {
        match self {
            Page::Home => "index.html".into(),
            Page::Season(y) => format!("season/{y}/index.html"),
            Page::Seasons => "seasons/index.html".into(),
            Page::Champions => "champions/index.html".into(),
            Page::Standings(None) => "standings/index.html".into(),
            Page::Standings(Some(y)) => format!("standings/{y}/index.html"),
            Page::Race(k) => format!("race/{k}/index.html"),
            Page::Driver(id, None) => format!("driver/{id}/index.html"),
            Page::Driver(id, Some(y)) => format!("driver/{id}/{y}/index.html"),
            Page::Constructor(id, None) => format!("constructor/{id}/index.html"),
            Page::Constructor(id, Some(y)) => format!("constructor/{id}/{y}/index.html"),
            Page::NotFound => "404.html".into(),
        }
    }

    pub fn render(
        &self,
        r: &Renderer,
        conn: &Connection,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        Ok(match self {
            Page::Home => Some(r.home(conn, None, now)?),
            Page::Season(y) => Some(r.home(conn, Some(*y), now)?),
            Page::Seasons => Some(r.seasons(conn)?),
            Page::Champions => Some(r.champions(conn, now)?),
            Page::Standings(y) => Some(r.standings(conn, *y, now)?),
            Page::Race(k) => r.race(conn, *k, now)?,
            Page::Driver(id, y) => r.driver(conn, id, *y, now)?,
            Page::Constructor(id, y) => r.constructor(conn, id, *y, now)?,
            Page::NotFound => Some(r.not_found()?),
        })
    }
}

/// IDs become path segments: allow only Ergast-style slugs.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Pages to (re)generate. `year = None` → the whole site; `Some(y)` → pages that depend on
/// season `y` plus the global ones (home, seasons, standings, 404).
pub fn plan(conn: &Connection, year: Option<i64>) -> Result<Vec<Page>> {
    plan_into(conn, year, None)
}

/// `plan` for an incremental build into `out`: a driver or constructor whose page for the
/// season is not there yet is new to it, so their other season pages (which list the
/// seasons) are re-rendered too.
pub fn plan_into(conn: &Connection, year: Option<i64>, out: Option<&Path>) -> Result<Vec<Page>> {
    let latest = db::latest_year(conn)?;
    let mut pages = vec![
        Page::Home,
        Page::Seasons,
        Page::Champions,
        Page::Standings(None),
        Page::NotFound,
    ];
    let years = match year {
        None => db::available_years(conn)?,
        Some(y) => vec![y],
    };
    for y in &years {
        pages.push(Page::Season(*y));
        pages.push(Page::Standings(Some(*y)));
    }
    for k in db::meeting_keys(conn, year)? {
        pages.push(Page::Race(k));
    }
    for (id, y) in db::driver_years(conn, year)? {
        if !safe_id(&id) {
            continue;
        }
        // Every season page of a driver lists their seasons: a new one changes them all.
        if year.is_some() && out.is_some_and(|o| !o.join(Page::Driver(id.clone(), Some(y)).file()).exists()) {
            for other in db::driver_seasons(conn, &id)? {
                pages.push(Page::Driver(id.clone(), Some(other)));
            }
        }
        if Some(y) == latest {
            pages.push(Page::Driver(id.clone(), None));
        }
        pages.push(Page::Driver(id, Some(y)));
    }
    for (id, y) in db::constructor_years(conn, year)? {
        if !safe_id(&id) {
            continue;
        }
        if year.is_some() && out.is_some_and(|o| !o.join(Page::Constructor(id.clone(), Some(y)).file()).exists()) {
            for other in db::constructor_seasons(conn, &id)? {
                pages.push(Page::Constructor(id.clone(), Some(other)));
            }
        }
        if Some(y) == latest {
            pages.push(Page::Constructor(id.clone(), None));
        }
        pages.push(Page::Constructor(id, Some(y)));
    }
    pages.sort();
    pages.dedup();
    Ok(pages)
}

/// Write `bytes` to `root/rel` only when different; atomically via temp file + rename.
/// Returns true when the file was (re)written.
pub fn write_if_changed(root: &Path, rel: &str, bytes: &[u8]) -> Result<bool> {
    let path = root.join(rel);
    if let Ok(existing) = fs::read(&path)
        && existing == bytes
    {
        return Ok(false);
    }
    let dir = path.parent().context("no parent")?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("page")
    ));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
    }
    set_mode(&tmp, 0o644);
    fs::rename(&tmp, &path).with_context(|| format!("rename {}", path.display()))?;
    Ok(true)
}

#[cfg(unix)]
fn set_mode(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(mode));
}
#[cfg(not(unix))]
fn set_mode(_p: &Path, _mode: u32) {}

#[derive(Debug, Default)]
pub struct Stats {
    pub rendered: usize,
    pub written: usize,
    pub missing: usize,
}

/// Render `pages` into `out`, writing only changed files.
pub fn build(
    r: &Renderer,
    conn: &Connection,
    out: &Path,
    pages: &[Page],
    now: DateTime<Utc>,
) -> Result<Stats> {
    let mut st = Stats::default();
    for p in pages {
        match p.render(r, conn, now)? {
            Some(html) => {
                st.rendered += 1;
                if write_if_changed(out, &p.file(), html.as_bytes())? {
                    st.written += 1;
                }
            }
            None => st.missing += 1,
        }
    }
    let frag = r.sync_fragment(conn)?;
    if write_if_changed(out, "_sync.html", frag.as_bytes())? {
        st.written += 1;
    }
    Ok(st)
}

/// Recursively copy static assets (favicon, Vite build, …) into a release directory.
pub fn copy_public(src: &Path, dst: &Path) -> Result<()> {
    for entry in fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&to)?;
            copy_public(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

pub struct Layout {
    pub root: PathBuf,
}

impl Layout {
    pub fn site_link(&self) -> PathBuf {
        self.root.join("site")
    }
    pub fn releases(&self) -> PathBuf {
        self.root.join("releases")
    }

    /// Current release directory, if the site was ever built.
    pub fn current(&self) -> Option<PathBuf> {
        let link = self.site_link();
        let target = fs::read_link(&link).ok()?;
        let abs = if target.is_absolute() {
            target
        } else {
            self.root.join(target)
        };
        abs.is_dir().then_some(abs)
    }

    pub fn new_release(&self, now: DateTime<Utc>) -> Result<PathBuf> {
        let base = self.releases();
        fs::create_dir_all(&base)?;
        let stamp = now.format("%Y%m%d-%H%M%S").to_string();
        for n in 0..100 {
            let name = if n == 0 {
                stamp.clone()
            } else {
                format!("{stamp}-{n}")
            };
            let p = base.join(&name);
            if !p.exists() {
                fs::create_dir(&p)?;
                return Ok(p);
            }
        }
        bail!("cannot allocate release dir")
    }

    /// Point `site` at `release` atomically and drop all but the newest `keep` releases.
    pub fn activate(&self, release: &Path, keep: usize) -> Result<()> {
        let rel_target = Path::new("releases").join(release.file_name().context("release name")?);
        let tmp = self.root.join(".site.tmp");
        let _ = fs::remove_file(&tmp);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&rel_target, &tmp)?;
        #[cfg(not(unix))]
        bail!("symlinks need unix");
        fs::rename(&tmp, self.site_link())?;

        let mut all: Vec<PathBuf> = fs::read_dir(self.releases())?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        all.sort();
        let current = release.to_path_buf();
        let excess = all.len().saturating_sub(keep);
        for old in all.into_iter().take(excess) {
            if old != current {
                let _ = fs::remove_dir_all(&old);
            }
        }
        Ok(())
    }
}
