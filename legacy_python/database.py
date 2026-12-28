"""SQLite storage for clipboard history items with optional DPAPI encryption."""

import os
import sqlite3
from datetime import datetime, timezone

import config


SCHEMA = """
CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    content TEXT,
    preview TEXT,
    thumbnail_path TEXT,
    source_app TEXT,
    timestamp TEXT NOT NULL,
    tags TEXT,
    pinned INTEGER DEFAULT 0,
    redacted INTEGER DEFAULT 0,
    encrypted INTEGER DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_items_timestamp ON items(timestamp);
CREATE INDEX IF NOT EXISTS idx_items_pinned ON items(pinned);
"""


class Database:
    def __init__(self, db_path=config.DB_PATH):
        self.db_path = str(db_path)
        parent = os.path.dirname(self.db_path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        self.conn = sqlite3.connect(self.db_path, check_same_thread=False)
        self.conn.row_factory = sqlite3.Row
        self._init_schema()

    def _init_schema(self):
        self.conn.executescript(SCHEMA)
        self._migrate_columns()
        self.conn.commit()

    def _migrate_columns(self):
        """Add new columns to existing databases (v1 -> v2 migration)."""
        existing = {row["name"] for row in self.conn.execute("PRAGMA table_info(items)")}
        migrations = {
            "thumbnail_path": "TEXT",
            "encrypted": "INTEGER DEFAULT 0",
        }
        for col, coltype in migrations.items():
            if col not in existing:
                self.conn.execute(f"ALTER TABLE items ADD COLUMN {col} {coltype}")

    # ---------------------------------------------------------------- write

    def add_item(self, kind, content="", preview="", thumbnail_path="",
                 source_app="", tags="", redacted=0, encrypt=False):
        ts = datetime.now(timezone.utc).replace(tzinfo=None).isoformat()
        content_to_store = content
        encrypted_flag = 0
        if encrypt and content:
            blob = config.encrypt_data(content)
            if blob is not None:
                content_to_store = blob.decode("latin-1")
                encrypted_flag = 1
        cur = self.conn.execute(
            "INSERT INTO items (kind, content, preview, thumbnail_path, source_app, "
            "timestamp, tags, pinned, redacted, encrypted) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
            (kind, content_to_store, preview, thumbnail_path, source_app,
             ts, tags, 1 if redacted else 0, encrypted_flag),
        )
        self.conn.commit()
        return cur.lastrowid

    def cleanup(self, max_history):
        rows = self.conn.execute(
            "SELECT id, thumbnail_path FROM items WHERE pinned = 0 ORDER BY timestamp DESC"
        ).fetchall()
        to_delete = rows[max_history:]
        for row in to_delete:
            self.conn.execute("DELETE FROM items WHERE id = ?", (row["id"],))
            thumb = row["thumbnail_path"]
            if thumb and os.path.exists(thumb):
                try:
                    os.remove(thumb)
                except Exception:
                    pass
        if to_delete:
            self.conn.commit()

    # ---------------------------------------------------------------- read

    def get_items(self, search="", limit=200, include_redacted=True):
        query = "SELECT * FROM items"
        params = []
        conditions = []
        if not include_redacted:
            conditions.append("redacted = 0")
        if search:
            conditions.append(
                "(content LIKE ? OR preview LIKE ? OR source_app LIKE ? OR tags LIKE ?)"
            )
            like = f"%{search}%"
            params.extend([like, like, like, like])
        if conditions:
            query += " WHERE " + " AND ".join(conditions)
        query += " ORDER BY pinned DESC, timestamp DESC LIMIT ?"
        params.append(limit)
        rows = self.conn.execute(query, params).fetchall()
        return [self._row_to_dict(row) for row in rows]

    def get_item(self, item_id):
        row = self.conn.execute(
            "SELECT * FROM items WHERE id = ?", (item_id,)
        ).fetchone()
        return self._row_to_dict(row) if row else None

    def _row_to_dict(self, row):
        d = dict(row)
        if d.get("encrypted") and d.get("content"):
            decrypted = config.decrypt_data(d["content"].encode("latin-1"))
            if decrypted is not None:
                d["content"] = decrypted
        return d

    def set_pinned(self, item_id, pinned):
        self.conn.execute(
            "UPDATE items SET pinned = ? WHERE id = ?",
            (1 if pinned else 0, item_id),
        )
        self.conn.commit()

    def delete_item(self, item_id):
        row = self.conn.execute(
            "SELECT thumbnail_path FROM items WHERE id = ?", (item_id,)
        ).fetchone()
        if row and row["thumbnail_path"] and os.path.exists(row["thumbnail_path"]):
            try:
                os.remove(row["thumbnail_path"])
            except Exception:
                pass
        self.conn.execute("DELETE FROM items WHERE id = ?", (item_id,))
        self.conn.commit()

    def mark_redacted(self, item_id, redacted):
        self.conn.execute(
            "UPDATE items SET redacted = ? WHERE id = ?",
            (1 if redacted else 0, item_id),
        )
        self.conn.commit()
