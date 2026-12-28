//! SQLite storage compatible with existing CopyVault v1/v2 clipboard.db.

use crate::config;
use crate::dpapi;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipItem {
    pub id: i64,
    pub kind: String,
    pub content: String,
    pub preview: String,
    pub thumbnail_path: String,
    pub image_path: String,
    pub image_w: i64,
    pub image_h: i64,
    pub size_bytes: i64,
    pub source_app: String,
    pub timestamp: String,
    pub tags: String,
    pub pinned: bool,
    pub redacted: bool,
    pub encrypted: bool,
    pub paste_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DbStats {
    pub total: i64,
    pub pinned: i64,
    pub db_size_bytes: u64,
    pub counts: HashMap<String, i64>,
}

pub struct Database {
    conn: Connection,
    path: String,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
        let db = Self {
            conn,
            path: path.to_string_lossy().to_string(),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<(), String> {
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS items (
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
                CREATE INDEX IF NOT EXISTS idx_items_pinned ON items(pinned);",
            )
            .map_err(|e| e.to_string())?;

        // Non-destructive v3 column migrations
        let existing = self.table_columns("items")?;
        let migrations = [
            ("thumbnail_path", "TEXT DEFAULT ''"),
            ("encrypted", "INTEGER DEFAULT 0"),
            ("content_hash", "TEXT DEFAULT ''"),
            ("image_path", "TEXT DEFAULT ''"),
            ("image_w", "INTEGER DEFAULT 0"),
            ("image_h", "INTEGER DEFAULT 0"),
            ("size_bytes", "INTEGER DEFAULT 0"),
            ("paste_count", "INTEGER DEFAULT 0"),
        ];
        for (col, ty) in migrations {
            if !existing.iter().any(|c| c == col) {
                let sql = format!("ALTER TABLE items ADD COLUMN {col} {ty}");
                let _ = self.conn.execute(&sql, []);
            }
        }
        Ok(())
    }

    fn table_columns(&self, table: &str) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|e| e.to_string())?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();
        Ok(cols)
    }

    pub fn hash_content(kind: &str, data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(kind.as_bytes());
        h.update(b":");
        h.update(data);
        let d = h.finalize();
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn add_or_bump(
        &self,
        kind: &str,
        content: &str,
        preview: &str,
        thumbnail_path: &str,
        image_path: &str,
        image_w: i64,
        image_h: i64,
        size_bytes: i64,
        source_app: &str,
        tags: &str,
        redacted: bool,
        encrypt: bool,
        content_hash: &str,
    ) -> Result<i64, String> {
        let ts = iso_now_utc();

        // Deduplicate: bump existing unencrypted/matching item to top instead of spamming duplicates
        if !content_hash.is_empty() {
            let existing: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM items WHERE content_hash = ?1 ORDER BY timestamp DESC LIMIT 1",
                    params![content_hash],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some(id) = existing {
                self.conn
                    .execute(
                        "UPDATE items SET timestamp = ?1, source_app = ?2 WHERE id = ?3",
                        params![ts, source_app, id],
                    )
                    .map_err(|e| e.to_string())?;
                return Ok(id);
            }
        }

        let mut stored_content = content.to_string();
        let mut stored_preview = preview.to_string();
        let mut encrypted_flag = 0i64;
        if encrypt && !content.is_empty() {
            if let Some(enc) = dpapi::encrypt_string(content) {
                stored_content = enc;
                encrypted_flag = 1;
                if redacted {
                    stored_preview = "[Encrypted Secret]".to_string();
                }
            }
        }

        self.conn
            .execute(
                "INSERT INTO items (kind, content, preview, thumbnail_path, image_path, image_w, image_h, size_bytes, source_app, timestamp, tags, pinned, redacted, encrypted, content_hash, paste_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?13, ?14, 0)",
                params![
                    kind,
                    stored_content,
                    stored_preview,
                    thumbnail_path,
                    image_path,
                    image_w,
                    image_h,
                    size_bytes,
                    source_app,
                    ts,
                    tags,
                    if redacted { 1 } else { 0 },
                    encrypted_flag,
                    content_hash,
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_tag(&self, id: i64, tag: &str) {
        let _ = self.conn.execute("UPDATE items SET tags = ?1 WHERE id = ?2", params![tag, id]);
    }

    pub fn update_item(&self, id: i64, content: &str, tags: &str, encrypt: bool) -> Result<(), String> {
        let preview = make_preview(content);
        let size_bytes = content.len() as i64;
        let hash = Self::hash_content("text", content.as_bytes());
        let (stored, enc_flag) = if encrypt && !content.is_empty() {
            match dpapi::encrypt_string(content) {
                Some(e) => (e, 1i64),
                None => (content.to_string(), 0i64),
            }
        } else {
            (content.to_string(), 0i64)
        };
        self.conn
            .execute(
                "UPDATE items SET content = ?1, preview = ?2, tags = ?3, size_bytes = ?4, content_hash = ?5, encrypted = ?6 WHERE id = ?7",
                params![stored, preview, tags, size_bytes, hash, enc_flag, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_items(&self, search: &str, category: &str, limit: usize) -> Result<Vec<ClipItem>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, kind, content, preview, thumbnail_path, image_path, image_w, image_h, size_bytes, source_app, timestamp, tags, pinned, redacted, encrypted, paste_count
                 FROM items ORDER BY pinned DESC, timestamp DESC",
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map([], row_to_item)
            .map_err(|e| e.to_string())?;

        let q = search.trim().to_ascii_lowercase();
        let cat = category.trim().to_ascii_lowercase();
        let mut items = Vec::new();
        for item in rows.flatten() {
            if !matches_category(&item, &cat) {
                continue;
            }
            if !q.is_empty() && !fuzzy_match(&item, &q) {
                continue;
            }
            items.push(item);
            if items.len() >= limit {
                break;
            }
        }
        Ok(items)
    }

    pub fn get_items_by_ids(&self, ids: &[i64]) -> Vec<ClipItem> {
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            if let Ok(Some(item)) = self.get_item(id) {
                out.push(item);
            }
        }
        out
    }

    pub fn get_item(&self, id: i64) -> Result<Option<ClipItem>, String> {
        self.conn
            .query_row(
                "SELECT id, kind, content, preview, thumbnail_path, image_path, image_w, image_h, size_bytes, source_app, timestamp, tags, pinned, redacted, encrypted, paste_count
                 FROM items WHERE id = ?1",
                params![id],
                row_to_item,
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn toggle_pin(&self, id: i64) -> Result<bool, String> {
        let cur: i64 = self
            .conn
            .query_row("SELECT pinned FROM items WHERE id = ?1", params![id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        let next = if cur == 0 { 1 } else { 0 };
        self.conn
            .execute("UPDATE items SET pinned = ?1 WHERE id = ?2", params![next, id])
            .map_err(|e| e.to_string())?;
        Ok(next == 1)
    }

    pub fn record_paste(&self, id: i64) {
        let _ = self.conn.execute(
            "UPDATE items SET paste_count = paste_count + 1 WHERE id = ?1",
            params![id],
        );
    }

    pub fn delete_item(&self, id: i64) -> Result<(), String> {
        if let Ok(Some((thumb, img))) = self
            .conn
            .query_row(
                "SELECT COALESCE(thumbnail_path,''), COALESCE(image_path,'') FROM items WHERE id = ?1",
                params![id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        {
            remove_if_exists(&thumb);
            remove_if_exists(&img);
        }
        self.conn
            .execute("DELETE FROM items WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn clear_unpinned(&self) -> Result<usize, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT COALESCE(thumbnail_path,''), COALESCE(image_path,'') FROM items WHERE pinned = 0")
            .map_err(|e| e.to_string())?;
        let paths: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        for (t, i) in paths {
            remove_if_exists(&t);
            remove_if_exists(&i);
        }
        self.conn
            .execute("DELETE FROM items WHERE pinned = 0", [])
            .map_err(|e| e.to_string())
    }

    pub fn clear_all(&self) -> Result<usize, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT COALESCE(thumbnail_path,''), COALESCE(image_path,'') FROM items")
            .map_err(|e| e.to_string())?;
        let paths: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        for (t, i) in paths {
            remove_if_exists(&t);
            remove_if_exists(&i);
        }
        self.conn.execute("DELETE FROM items", []).map_err(|e| e.to_string())
    }

    pub fn cleanup(&self, max_history: usize) {
        let mut stmt = match self
            .conn
            .prepare("SELECT id, COALESCE(thumbnail_path,''), COALESCE(image_path,'') FROM items WHERE pinned = 0 ORDER BY timestamp DESC")
        {
            Ok(s) => s,
            Err(_) => return,
        };
        let rows: Vec<(i64, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        if rows.len() <= max_history {
            return;
        }
        for (id, thumb, img) in &rows[max_history..] {
            let _ = self.conn.execute("DELETE FROM items WHERE id = ?1", params![id]);
            remove_if_exists(thumb);
            remove_if_exists(img);
        }
    }

    pub fn stats(&self) -> DbStats {
        let mut counts = HashMap::new();
        let all = self.get_items("", "all", 5000).unwrap_or_default();
        let total = all.len() as i64;
        let pinned = all.iter().filter(|i| i.pinned).count() as i64;
        for cat in ["all", "pinned", "text", "code", "json", "links", "colors", "images", "files", "secrets"] {
            let c = all.iter().filter(|i| matches_category(i, cat)).count() as i64;
            counts.insert(cat.to_string(), c);
        }
        let db_size_bytes = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        DbStats {
            total,
            pinned,
            db_size_bytes,
            counts,
        }
    }

    pub fn export_json(&self) -> Result<String, String> {
        let items = self.get_items("", "all", 10_000)?;
        let out_path = config::app_dir().join(format!("export-{}.json", unix_secs()));
        let json = serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?;
        fs::write(&out_path, json).map_err(|e| e.to_string())?;
        Ok(out_path.to_string_lossy().to_string())
    }

    pub fn import_json(&self, path: &str, encrypt: bool) -> Result<usize, String> {
        let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let items: Vec<ClipItem> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let mut added = 0usize;
        for it in items {
            let hash = Self::hash_content(&it.kind, it.content.as_bytes());
            if self
                .add_or_bump(
                    &it.kind,
                    &it.content,
                    &it.preview,
                    &it.thumbnail_path,
                    &it.image_path,
                    it.image_w,
                    it.image_h,
                    it.size_bytes,
                    &it.source_app,
                    &it.tags,
                    it.redacted,
                    encrypt,
                    &hash,
                )
                .is_ok()
            {
                added += 1;
            }
        }
        Ok(added)
    }
}

fn row_to_item(row: &rusqlite::Row) -> rusqlite::Result<ClipItem> {
    let mut content: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
    let encrypted = row.get::<_, Option<i64>>(14)?.unwrap_or(0) != 0;
    if encrypted && content.starts_with("dpapi:") {
        if let Some(dec) = dpapi::decrypt_string(&content) {
            content = dec;
        }
    }
    let thumb: String = row.get::<_, Option<String>>(4)?.unwrap_or_default();
    let mut img: String = row.get::<_, Option<String>>(5)?.unwrap_or_default();
    if img.is_empty() && !thumb.is_empty() {
        img = thumb.clone();
    }
    Ok(ClipItem {
        id: row.get(0)?,
        kind: row.get::<_, Option<String>>(1)?.unwrap_or_else(|| "text".to_string()),
        content,
        preview: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        thumbnail_path: thumb,
        image_path: img,
        image_w: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
        image_h: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
        size_bytes: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
        source_app: row.get::<_, Option<String>>(9)?.unwrap_or_default(),
        timestamp: row.get::<_, Option<String>>(10)?.unwrap_or_default(),
        tags: row.get::<_, Option<String>>(11)?.unwrap_or_default(),
        pinned: row.get::<_, Option<i64>>(12)?.unwrap_or(0) != 0,
        redacted: row.get::<_, Option<i64>>(13)?.unwrap_or(0) != 0,
        encrypted,
        paste_count: row.get::<_, Option<i64>>(15)?.unwrap_or(0),
    })
}

pub fn matches_category(item: &ClipItem, cat: &str) -> bool {
    let tag = item.tags.to_ascii_lowercase();
    match cat {
        "" | "all" => true,
        "pinned" => item.pinned,
        "text" => item.kind == "text" && (tag.contains("plain") || tag.contains("email") || tag.is_empty()),
        "code" => tag.contains("code") || tag.contains("command"),
        "json" => tag.contains("json"),
        "links" => tag.contains("url"),
        "colors" => tag.contains("color"),
        "images" => item.kind == "image" || tag.contains("image"),
        "files" => item.kind == "files" || tag.contains("file"),
        "secrets" => (item.redacted && tag != "email") || tag.contains("secret") || tag.contains("password"),
        _ => true,
    }
}

fn fuzzy_match(item: &ClipItem, q: &str) -> bool {
    let haystack = format!(
        "{} {} {} {}",
        item.preview, item.content, item.tags, item.source_app
    )
    .to_ascii_lowercase();
    if haystack.contains(q) {
        return true;
    }
    // Multi-word AND match
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.len() > 1 && words.iter().all(|w| haystack.contains(w)) {
        return true;
    }
    // Subsequence fuzzy match on preview + tags + source_app
    let short_hay = format!("{} {} {}", item.preview, item.tags, item.source_app).to_ascii_lowercase();
    let mut chars = short_hay.chars();
    q.chars().all(|qc| chars.any(|hc| hc == qc))
}

pub fn make_preview(content: &str) -> String {
    let cleaned = content.replace('\r', "").replace('\n', " ");
    let trimmed = cleaned.trim();
    trimmed.chars().take(240).collect()
}

fn remove_if_exists(path: &str) {
    if !path.is_empty() && Path::new(path).exists() {
        let _ = fs::remove_file(path);
    }
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn iso_now_utc() -> String {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs() as i64;
    let micros = dur.subsec_micros();
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{micros:06}")
}
