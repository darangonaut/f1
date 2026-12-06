#!/usr/bin/env python3
"""One-off import: qualifying classifications for archive seasons from F1DB.

Jolpica (Ergast) has qualifying only from 1994, the original import none before 2006.
F1DB (https://github.com/f1db/f1db, CC BY 4.0) has it for every race since 1950.

Usage: import-f1db-qualifying.py F1DB.db F1GEN.sqlite [--lock FILE] [--dry-run]

- Fills only rounds that have race results and no qualifying results yet.
- F1DB ids differ from Ergast ids (michael-schumacher vs michael_schumacher, lewis-hamilton
  vs hamilton): drivers and constructors are matched through the race classifications both
  sources have (same race, same finishing position), then by name.
- The qualifying date of old races is unknown: the session gets date_start = date_end
  (the day before the race, midnight UTC), which the templates read as "date unknown".
- Holds the f1gen lock (--lock) so a cron run cannot interleave. One transaction.
"""
import argparse
import collections
import datetime as dt
import fcntl
import sqlite3
import sys
import time
import unicodedata


def norm(name):
    s = unicodedata.normalize("NFKD", name or "").encode("ascii", "ignore").decode()
    return " ".join(s.lower().replace("-", " ").replace(".", " ").split())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("f1db")
    ap.add_argument("target")
    ap.add_argument("--lock")
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args()

    lock = None
    if a.lock:
        lock = open(a.lock, "a")
        for _ in range(120):
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                time.sleep(1)
        else:
            sys.exit("f1gen lock is busy")

    src = sqlite3.connect(f"file:{a.f1db}?mode=ro", uri=True)
    dst = sqlite3.connect(a.target)
    dst.execute("PRAGMA foreign_keys = ON")

    # Rounds to fill: race results present, qualifying results absent.
    todo = dst.execute(
        """SELECT m.meeting_key, m.year, r.session_key, r.date_start FROM meetings m
           JOIN sessions r ON r.meeting_key = m.meeting_key AND r.session_name = 'Race'
           WHERE EXISTS (SELECT 1 FROM session_results x WHERE x.session_key = r.session_key)
             AND NOT EXISTS (SELECT 1 FROM sessions q JOIN session_results qr ON qr.session_key = q.session_key
                             WHERE q.meeting_key = m.meeting_key AND q.session_name = 'Qualifying')
           ORDER BY m.meeting_key"""
    ).fetchall()
    print(f"rounds without qualifying: {len(todo)}")

    f1db_race = {
        (y, rnd): (rid, date)
        for rid, y, rnd, date in src.execute("SELECT id, year, round, date FROM race")
    }

    # --- id mapping through shared race classifications -------------------------------
    drv_votes = collections.defaultdict(collections.Counter)
    con_votes = collections.defaultdict(collections.Counter)
    ours_by_race = collections.defaultdict(dict)
    for mk, rsk in dst.execute(
        "SELECT s.meeting_key, s.session_key FROM sessions s WHERE s.session_name = 'Race'"
    ):
        for pos, did, cid in dst.execute(
            "SELECT position, driver_id, constructor_id FROM session_results WHERE session_key = ? AND position IS NOT NULL",
            (rsk,),
        ):
            ours_by_race[mk][pos] = (did, cid)
    for rid, y, rnd in src.execute("SELECT id, year, round FROM race"):
        ours = ours_by_race.get(y * 100 + rnd)
        if not ours:
            continue
        for pos, fdid, fcid in src.execute(
            "SELECT position_number, driver_id, constructor_id FROM race_data WHERE race_id = ? AND type = 'RACE_RESULT' AND position_number IS NOT NULL",
            (rid,),
        ):
            if pos in ours:
                drv_votes[fdid][ours[pos][0]] += 1
                if ours[pos][1]:
                    con_votes[fcid][ours[pos][1]] += 1
    drv_map = {k: v.most_common(1)[0][0] for k, v in drv_votes.items()}
    con_map = {k: v.most_common(1)[0][0] for k, v in con_votes.items()}

    f1db_drivers = {
        i: (full, first, last)
        for i, full, first, last in src.execute("SELECT id, full_name, first_name, last_name FROM driver")
    }
    f1db_cons = dict(src.execute("SELECT id, name FROM constructor"))
    ours_by_name = {}
    for did, full in dst.execute("SELECT DISTINCT driver_id, full_name FROM drivers WHERE full_name IS NOT NULL"):
        ours_by_name.setdefault(norm(full), did)
    known_ids = {r[0] for r in dst.execute("SELECT DISTINCT driver_id FROM drivers")}

    def map_driver(fdid):
        if fdid in drv_map:
            return drv_map[fdid], "race"
        full, first, last = f1db_drivers.get(fdid, (fdid, "", ""))
        for cand in (norm(f"{first} {last}"), norm(full)):
            if cand in ours_by_name:
                return ours_by_name[cand], "name"
        guess = fdid.replace("-", "_")
        return guess, ("id" if guess in known_ids else "new")

    stats = collections.Counter()
    now = dt.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    filled = collections.Counter()
    skipped = []
    for mk, year, race_sk, race_start in todo:
        rnd = mk % 100
        hit = f1db_race.get((year, rnd))
        if not hit:
            skipped.append((mk, "no F1DB race"))
            continue
        rid, fdate = hit
        if race_start[:10] != fdate:
            skipped.append((mk, f"date {race_start[:10]} vs F1DB {fdate}"))
            continue
        rows = src.execute(
            """SELECT position_number, driver_number, driver_id, constructor_id FROM race_data
               WHERE race_id = ? AND type = 'QUALIFYING_RESULT' ORDER BY position_display_order""",
            (rid,),
        ).fetchall()
        if not rows:
            skipped.append((mk, "no qualifying in F1DB"))
            continue
        day = dt.date.fromisoformat(race_start[:10]) - dt.timedelta(days=1)
        stamp = f"{day.isoformat()}T00:00:00+00:00"
        sk = mk * 10 + 1
        dst.execute(
            """INSERT INTO sessions (session_key, meeting_key, session_name, session_type, date_start, date_end, fetched_at)
               VALUES (?, ?, 'Qualifying', 'Qualifying', ?, ?, ?)
               ON CONFLICT(session_key) DO NOTHING""",
            (sk, mk, stamp, stamp, now),
        )
        seen = set()
        for pos, num, fdid, fcid in rows:
            did, how = map_driver(fdid)
            stats[how] += 1
            if did in seen:  # shared cars in the 1950s: one row per driver
                continue
            seen.add(did)
            cid = con_map.get(fcid, fcid.replace("-", "_") if fcid else None)
            dst.execute(
                """INSERT INTO session_results (session_key, driver_id, driver_number, constructor_id, position,
                       points, number_of_laps, duration, gap_to_leader, dnf, dns, dsq, fetched_at)
                   VALUES (?, ?, ?, ?, ?, NULL, NULL, NULL, NULL, 0, 0, 0, ?)
                   ON CONFLICT(session_key, driver_id) DO NOTHING""",
                (sk, did, int(num) if num and str(num).isdigit() else None, cid, pos, now),
            )
            # Entrants who never started a race have no driver row for the season yet.
            full, first, last = f1db_drivers.get(fdid, (fdid, "", ""))
            dst.execute(
                """INSERT INTO drivers (driver_id, year, driver_number, full_name, name_acronym, country_code,
                       constructor_id, team_name, team_colour, fetched_at)
                   VALUES (?, ?, NULL, ?, NULL, NULL, ?, ?, NULL, ?)
                   ON CONFLICT(driver_id, year) DO NOTHING""",
                (did, year, full or f"{first} {last}".strip(), cid, f1db_cons.get(fcid), now),
            )
        filled[year] += 1

    print("driver id matches:", dict(stats))
    print("rounds filled per year:", dict(sorted(filled.items())))
    if skipped:
        print(f"skipped {len(skipped)}:", skipped[:20])
    if a.dry_run:
        dst.rollback()
        print("dry run, rolled back")
    else:
        dst.commit()
        print(f"committed {sum(filled.values())} rounds")
    if lock:
        fcntl.flock(lock, fcntl.LOCK_UN)


if __name__ == "__main__":
    main()
