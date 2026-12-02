use crate::model::{Agent, Content, Role, SCHEMA_VERSION, Session, SessionRef};
use crate::reader::{Located, Scan, add_event, blocks, string};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

fn path_at(home: &Path) -> PathBuf {
    if home.is_file() || home.extension().is_some_and(|ext| ext == "db") {
        home.into()
    } else {
        home.join("opencode.db")
    }
}

fn connect(path: &Path) -> Result<Connection> {
    super::reader::stamp(path)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .context("OpenCode database is unavailable")?;
    db.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(db)
}

fn table(db: &Connection, name: &str) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

pub fn discover(home: &Path) -> Scan {
    let path = path_at(home);
    let mut scan = Scan::default();
    if !path.exists() {
        return scan;
    }
    let result = (|| -> Result<_> {
        let db = connect(&path)?;
        let mut sessions = HashMap::new();
        for (name, sql) in [
            (
                "session",
                "SELECT id, directory, title, parent_id, time_archived FROM session",
            ),
            (
                "session_v2",
                "SELECT id, directory, title, parent_id, time_archived FROM session_v2",
            ),
        ] {
            if !table(&db, name)? {
                continue;
            }
            let mut query = db.prepare(sql)?;
            let rows = query.query_map([], |r| {
                Ok(SessionRef {
                    agent: Agent::Opencode,
                    id: r.get(0)?,
                    cwd: PathBuf::from(r.get::<_, String>(1)?),
                    title: r.get(2)?,
                    version: None,
                    parent_id: r.get(3)?,
                    archived: r.get::<_, Option<i64>>(4)?.is_some(),
                })
            })?;
            for row in rows {
                match row {
                    Ok(reference) => {
                        sessions.insert(
                            reference.id.clone(),
                            Located {
                                reference,
                                path: path.clone(),
                            },
                        );
                    }
                    Err(_) => scan.skipped += 1,
                }
            }
        }
        Ok(sessions.into_values().collect::<Vec<_>>())
    })();
    match result {
        Ok(sessions) => scan.sessions = sessions,
        Err(_) => scan.skipped += 1,
    }
    scan
}

pub fn read(source: &Located) -> Result<Session> {
    let mut db = connect(&source.path)?;
    let tx = db.transaction()?;
    ensure!(
        table(&tx, "session_message")?,
        "unsupported OpenCode history schema"
    );
    let mut stmt = tx.prepare(
        "SELECT id, type, data FROM session_message WHERE session_id=?1 ORDER BY seq,id",
    )?;
    let mut rows = stmt.query(params![source.reference.id])?;
    let mut session = Session {
        schema_version: SCHEMA_VERSION,
        source: source.reference.clone(),
        events: Vec::new(),
        warnings: Vec::new(),
    };
    let mut bytes = 0_u64;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let role: String = row.get(1)?;
        let raw = row.get_ref(2)?.as_bytes()?;
        bytes += raw.len() as u64;
        ensure!(
            bytes <= crate::model::MAX_SESSION_BYTES
                && (raw.len() as u64) <= crate::model::MAX_LINE_BYTES,
            "OpenCode session exceeds data limits"
        );
        let data: Value = serde_json::from_slice(raw)
            .map_err(|_| anyhow::anyhow!("invalid OpenCode history record"))?;
        let mut add = |content| add_event(&mut session, content, None, Some(&id), None);
        match role.as_str() {
            "user" => blocks(
                data.get("text").unwrap_or(&data["content"]),
                Role::User,
                &mut add,
            ),
            "assistant" => blocks(&data["content"], Role::Assistant, &mut add),
            "compaction" => {
                if let Some(text) = string(&data, "summary") {
                    add(Content::Summary {
                        source: "opencode_compaction".into(),
                        text: text.into(),
                    });
                }
            }
            _ => add(Content::Omission {
                source: "opencode_unsupported_record".into(),
            }),
        }
        ensure!(
            session.events.len() <= 1_000_000,
            "too many OpenCode events"
        );
    }
    session.validate()?;
    Ok(session)
}
