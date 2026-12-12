"""Explicitly attributed local phrase corrections; no speaker inference."""

from contextlib import closing
import os
from pathlib import Path
import sqlite3


def correction_store(
    path: Path, profile: str, *, phrase: str | None = None, intent: str | None = None, forget: str | None = None,
) -> dict[str, str]:
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        if os.fstat(fd).st_mode & 0o077:
            raise ValueError("The correction store must be private to the operator.")
    finally:
        os.close(fd)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("CREATE TABLE IF NOT EXISTS corrections (profile TEXT, phrase TEXT, intent TEXT, count INTEGER, PRIMARY KEY (profile, phrase, intent))")
        if phrase and intent:
            db.execute("INSERT INTO corrections VALUES (?, ?, ?, 1) ON CONFLICT(profile, phrase, intent) DO UPDATE SET count = count + 1",
                       (profile, phrase, intent))
        if forget is not None:
            db.execute("DELETE FROM corrections WHERE profile = ? AND phrase = ?", (profile, forget))
        rows = db.execute(
            "SELECT phrase, intent, count FROM corrections WHERE profile = ? ORDER BY phrase, count DESC", (profile,),
        ).fetchall()
    result = {}
    for index, (phrase, intent, count) in enumerate(rows):
        if index and rows[index - 1][0] == phrase:
            continue
        if index + 1 < len(rows) and rows[index + 1][0] == phrase and rows[index + 1][2] == count:
            continue
        result[phrase] = intent
    return result
