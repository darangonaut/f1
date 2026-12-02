#!/usr/bin/env python3
"""One-off copy of the production MariaDB `f1` database into SQLite for f1gen.

Run on the server (needs root socket auth to MariaDB):
    sudo python3 -I migrate-mariadb.py schema.sql /var/www/f1/data/f1.sqlite

Reads every table via `mariadb --xml` (NULL-safe), writes a fresh SQLite file next to the
target and renames it into place, so a half-finished copy never replaces a good database.
The session_results rows are also the Telegram de-duplication state (a session that already
has results is never notified again), so copying them prevents a flood of old notifications.
"""
import os
import sqlite3
import subprocess
import sys
import xml.etree.ElementTree as ET

TABLES = ["meetings", "sessions", "drivers", "session_results", "driver_standings", "constructor_standings"]
NIL = "{http://www.w3.org/2001/XMLSchema-instance}nil"


def fetch(table):
    xml = subprocess.run(
        ["mariadb", "--xml", "f1", "-e", f"SELECT * FROM `{table}`"],
        check=True, capture_output=True,
    ).stdout
    root = ET.fromstring(xml)
    for row in root.iter("row"):
        rec = {}
        for field in row.iter("field"):
            rec[field.get("name")] = None if field.get(NIL) == "true" else (field.text or "")
        yield rec


def main():
    schema_path, target = sys.argv[1], sys.argv[2]
    tmp = target + ".migrating"
    if os.path.exists(tmp):
        os.remove(tmp)
    db = sqlite3.connect(tmp)
    with open(schema_path) as f:
        db.executescript(f.read())
    for table in TABLES:
        rows = list(fetch(table))
        if rows:
            cols = list(rows[0].keys())
            sql = f"INSERT INTO {table} ({', '.join(cols)}) VALUES ({', '.join('?' for _ in cols)})"
            db.executemany(sql, [tuple(r[c] for c in cols) for r in rows])
        print(f"{table}: {len(rows)} rows")
    db.commit()
    # sanity: counts must match the source
    for table in TABLES:
        src = subprocess.run(["mariadb", "-N", "f1", "-e", f"SELECT COUNT(*) FROM `{table}`"],
                             check=True, capture_output=True, text=True).stdout.strip()
        dst = db.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
        if int(src) != dst:
            sys.exit(f"count mismatch in {table}: mariadb={src} sqlite={dst}")
    db.execute("VACUUM")
    db.close()
    os.replace(tmp, target)
    print(f"ok → {target}")


if __name__ == "__main__":
    main()
