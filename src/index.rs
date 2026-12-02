use crate::{
    model::{Agent, SCHEMA_VERSION, SessionRef},
    reader::{self, Scan},
    storage::{private_directory, private_file},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

const METADATA_VERSION: u32 = 3;

pub struct Index(Connection);

impl Index {
    pub fn open(data: &Path) -> Result<Self> {
        private_directory(data)?;
        let path = data.join("index.sqlite3");
        private_file(&path)?;
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(4))?;
        conn.pragma_update(None, "trusted_schema", "OFF")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS files (
                path TEXT PRIMARY KEY, stamp TEXT NOT NULL,
                reference TEXT NOT NULL, scope TEXT NOT NULL, generation TEXT NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS search USING fts5(path UNINDEXED, title, cwd);
             PRAGMA temp_store=MEMORY;",
        )?;
        Ok(Self(conn))
    }

    pub fn update(&mut self, agent: Agent, root: &Path) -> Result<Scan> {
        if agent == Agent::Opencode {
            return Ok(reader::discover(agent, root));
        }
        let root = root.to_str().context("cannot cache a non-Unicode root")?;
        let scope = format!("{agent}:{root}");
        let generation = uuid::Uuid::new_v4().to_string();
        let tx = self.0.transaction()?;
        let mut fault = None;
        let scan = reader::discover_with(agent, Path::new(root), |agent, path, archived| {
            let Some(key) = path.to_str() else {
                return reader::metadata(agent, path, archived);
            };
            let stamp = reader::stamp(path)?;
            let updated = stamp
                .updated
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let stamp =
                format!("{SCHEMA_VERSION}:{METADATA_VERSION}:{updated}:{stamp:?}:{archived}");
            let cached: Option<String> = match tx
                .query_row(
                    "SELECT reference FROM files WHERE path=?1 AND stamp=?2 AND scope=?3",
                    params![key, stamp, scope],
                    |row| row.get(0),
                )
                .optional()
            {
                Ok(cached) => cached,
                Err(err) => {
                    fault = Some(err);
                    anyhow::bail!("session cache lookup failed");
                }
            };
            if let Some(reference) =
                cached.and_then(|value| serde_json::from_str::<SessionRef>(&value).ok())
            {
                if let Err(err) = tx.execute(
                    "UPDATE files SET generation=?1 WHERE path=?2",
                    params![generation, key],
                ) {
                    fault = Some(err);
                    anyhow::bail!("session cache update failed");
                }
                return Ok(reference);
            }
            let mut reference = reader::metadata(agent, path, archived)?;
            let mut redacted = crate::model::Session {
                schema_version: SCHEMA_VERSION,
                source: reference,
                events: Vec::new(),
                warnings: Vec::new(),
            };
            redacted.redact();
            reference = redacted.source;
            let encoded = serde_json::to_string(&reference)
                .map_err(|_| anyhow::anyhow!("session metadata cannot be cached"))?;
            let cached = (|| -> rusqlite::Result<()> {
                tx.execute("INSERT INTO files(path,stamp,reference,scope,generation) VALUES (?1,?2,?3,?4,?5)
                            ON CONFLICT(path) DO UPDATE SET stamp=excluded.stamp, reference=excluded.reference,
                            scope=excluded.scope, generation=excluded.generation",
                    params![key, stamp, encoded, scope, generation])?;
                tx.execute("DELETE FROM search WHERE path=?1", [key])?;
                tx.execute(
                    "INSERT INTO search(path,title,cwd) VALUES(?1,?2,?3)",
                    params![key, reference.title, reference.cwd.to_string_lossy()],
                )?;
                Ok(())
            })();
            if let Err(err) = cached {
                fault = Some(err);
                anyhow::bail!("session cache update failed");
            }
            Ok(reference)
        });
        if let Some(err) = fault {
            return Err(err).context("could not update session index");
        }
        tx.execute("DELETE FROM search WHERE path IN (SELECT path FROM files WHERE scope=?1 AND generation<>?2)", params![scope, generation])?;
        tx.execute(
            "DELETE FROM files WHERE scope=?1 AND generation<>?2",
            params![scope, generation],
        )?;
        tx.commit()?;
        Ok(scan)
    }

    pub fn search(&self, query: &str) -> Result<Vec<SessionRef>> {
        ensure!(
            !query.trim().is_empty() && query.len() <= 1024,
            "search requires 1–1024 bytes of text"
        );
        let phrase = format!("\"{}\"", query.trim().replace('"', "\"\""));
        let mut stmt = self.0.prepare(
            "SELECT files.reference FROM search JOIN files USING(path) WHERE search MATCH ?1 ORDER BY rank LIMIT 1000",
        )?;
        let rows = stmt.query_map([phrase], |row| row.get::<_, String>(0))?;
        rows.map(|row| {
            serde_json::from_str(&row?).context("invalid indexed metadata; rebuild the index")
        })
        .collect()
    }
}
