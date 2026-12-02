use crate::{
    model::{Context as History, Session},
    storage::{hash, private_directory, private_file},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::{path::Path, time::Duration};

pub struct Sync(Connection);

#[derive(Debug, Serialize)]
pub struct Checkpoint {
    pub id: String,
    pub source: String,
    pub events: i64,
    pub parent: Option<String>,
    pub selected: bool,
}

#[derive(Debug, Serialize)]
pub struct Capture {
    pub checkpoint: String,
    pub created: bool,
    pub conflict: bool,
}

impl Sync {
    pub fn open(data: &Path) -> Result<Self> {
        private_directory(data)?;
        let path = data.join("sync.sqlite3");
        private_file(&path)?;
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;
             CREATE TABLE IF NOT EXISTS links(name TEXT PRIMARY KEY, selected TEXT);
             CREATE TABLE IF NOT EXISTS checkpoints(
                name TEXT NOT NULL REFERENCES links(name),
                id TEXT NOT NULL, parent TEXT, source TEXT NOT NULL,
                body BLOB NOT NULL, event_count INTEGER NOT NULL,
                PRIMARY KEY(name,id),
                FOREIGN KEY(name,parent) REFERENCES checkpoints(name,id)
             );",
        )?;
        Ok(Self(db))
    }

    fn name(name: &str) -> Result<()> {
        ensure!(
            !name.is_empty()
                && name.len() <= 80
                && name
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.')),
            "invalid sync link name"
        );
        Ok(())
    }

    pub fn capture(&mut self, name: &str, session: Session) -> Result<Capture> {
        Self::name(name)?;
        session.validate()?;
        let mut session = session;
        session.redact();
        let source = session.source.key();
        let hashes = event_hashes(&session)?;
        let id = hash(&serde_json::to_vec(&(&source, &hashes))?);
        let body = serde_json::to_vec(&session)?;
        ensure!(
            body.len() as u64 <= crate::model::MAX_SESSION_BYTES,
            "checkpoint exceeds size limit"
        );
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO links(name,selected) VALUES (?1,NULL)",
            [name],
        )?;
        let selected: Option<String> =
            tx.query_row("SELECT selected FROM links WHERE name=?1", [name], |row| {
                row.get(0)
            })?;
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM checkpoints WHERE name=?1 AND id=?2)",
            params![name, id],
            |row| row.get(0),
        )?;
        if existing {
            return Ok(Capture {
                conflict: selected.as_deref() != Some(&id),
                checkpoint: id,
                created: false,
            });
        }
        let parent = if let Some(current) = &selected {
            let previous: Vec<u8> = tx.query_row(
                "SELECT body FROM checkpoints WHERE name=?1 AND id=?2",
                params![name, current],
                |row| row.get(0),
            )?;
            let previous: Session =
                serde_json::from_slice(&previous).context("sync checkpoint is damaged")?;
            let previous = event_hashes(&previous)?;
            if hashes == previous {
                return Ok(Capture {
                    checkpoint: current.clone(),
                    created: false,
                    conflict: false,
                });
            }
            hashes.starts_with(&previous).then_some(current.as_str())
        } else {
            None
        };
        let conflict = selected.is_some() && parent.is_none();
        tx.execute("INSERT INTO checkpoints(name,id,parent,source,body,event_count) VALUES (?1,?2,?3,?4,?5,?6)",
            params![name, id, parent, source, body, i64::try_from(hashes.len())?])?;
        if !conflict {
            tx.execute(
                "UPDATE links SET selected=?1 WHERE name=?2",
                params![id, name],
            )?;
        }
        tx.commit()?;
        Ok(Capture {
            checkpoint: id,
            created: true,
            conflict,
        })
    }

    pub fn links(&self) -> Result<Vec<String>> {
        let mut stmt = self.0.prepare("SELECT name FROM links ORDER BY name")?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn status(&self, name: &str) -> Result<Vec<Checkpoint>> {
        Self::name(name)?;
        let mut stmt = self.0.prepare(
            "SELECT c.id,c.source,c.event_count,c.parent,l.selected=c.id FROM checkpoints c
            JOIN links l USING(name) WHERE c.name=?1 ORDER BY c.rowid",
        )?;
        Ok(stmt
            .query_map([name], |row| {
                Ok(Checkpoint {
                    id: row.get(0)?,
                    source: row.get(1)?,
                    events: row.get(2)?,
                    parent: row.get(3)?,
                    selected: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn select(&self, name: &str, id: &str) -> Result<()> {
        Self::name(name)?;
        let changed = self.0.execute("UPDATE links SET selected=?2 WHERE name=?1 AND EXISTS (SELECT 1 FROM checkpoints WHERE name=?1 AND id=?2)", params![name,id])?;
        ensure!(changed == 1, "sync checkpoint not found");
        Ok(())
    }

    pub fn get(&self, name: &str, id: Option<&str>) -> Result<Session> {
        Self::name(name)?;
        let body: Vec<u8> = self.0.query_row(
            "SELECT c.body FROM checkpoints c JOIN links l USING(name) WHERE c.name=?1 AND c.id=COALESCE(?2,l.selected)",
            params![name,id], |row| row.get(0),
        ).optional()?.context("sync checkpoint not found")?;
        let session: Session =
            serde_json::from_slice(&body).context("sync checkpoint is damaged")?;
        session.validate()?;
        Ok(session)
    }
}

fn event_hashes(session: &Session) -> Result<Vec<String>> {
    session
        .project(History::All)?
        .messages
        .iter()
        .map(|message| Ok(hash(&serde_json::to_vec(message)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Agent, Content, Event, Role, SCHEMA_VERSION, SessionRef};

    fn fixture(text: &[&str]) -> Session {
        Session {
            schema_version: SCHEMA_VERSION,
            source: SessionRef {
                agent: Agent::Claude,
                id: "fixture".into(),
                cwd: "/project".into(),
                title: None,
                version: None,
                parent_id: None,
                archived: false,
            },
            events: text
                .iter()
                .map(|text| Event {
                    content: Content::Message {
                        role: Role::User,
                        text: (*text).into(),
                    },
                    timestamp: None,
                    source_id: None,
                    parent_id: None,
                    active: true,
                })
                .collect(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn sync_preserves_conflict_and_idempotence() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut sync = Sync::open(&temp.path().join("data"))?;
        let a = sync.capture("test", fixture(&["a"]))?;
        assert!(a.created);
        assert!(!sync.capture("test", fixture(&["a"]))?.created);
        let main = sync.capture("test", fixture(&["a", "b"]))?;
        let fork = sync.capture("test", fixture(&["a", "c"]))?;
        assert!(!main.conflict);
        assert!(fork.conflict);
        assert_eq!(sync.get("test", None)?, fixture(&["a", "b"]));
        sync.select("test", &fork.checkpoint)?;
        assert_eq!(sync.get("test", None)?, fixture(&["a", "c"]));
        assert_eq!(
            sync.get("test", Some(&main.checkpoint))?,
            fixture(&["a", "b"])
        );
        Ok(())
    }
    #[test]
    fn sync_serializes_concurrent_divergence_without_losing_branches() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("bridge");
        let mut first = Sync::open(&data)?;
        first.capture("concurrent", fixture(&["base"]))?;
        let replies = std::thread::scope(|threads| {
            let a =
                threads.spawn(|| Sync::open(&data)?.capture("concurrent", fixture(&["base", "a"])));
            let b =
                threads.spawn(|| Sync::open(&data)?.capture("concurrent", fixture(&["base", "b"])));
            Ok::<_, anyhow::Error>([
                a.join()
                    .map_err(|_| anyhow::anyhow!("first test capture panicked"))??,
                b.join()
                    .map_err(|_| anyhow::anyhow!("second test capture panicked"))??,
            ])
        })?;
        assert_eq!(replies.iter().filter(|reply| reply.conflict).count(), 1);
        assert_eq!(first.status("concurrent")?.len(), 3);
        for reply in replies {
            assert_eq!(
                first
                    .get("concurrent", Some(&reply.checkpoint))?
                    .events
                    .len(),
                2
            );
        }
        Ok(())
    }
}
