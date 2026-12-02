use crate::model::{
    Agent, Content, Event, MAX_LINE_BYTES, MAX_SESSION_BYTES, Role, SCHEMA_VERSION, Session,
    SessionRef,
};
use crate::reader::{Located, Scan, add_event, blocks, string};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const MAX_RECORDS: usize = 1_000_000;

fn path_at(home: &Path) -> PathBuf {
    if fs::symlink_metadata(home).is_ok_and(|metadata| metadata.is_dir()) {
        home.join("opencode.db")
    } else {
        home.into()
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

fn columns(db: &Connection, table: &str) -> Result<HashSet<String>> {
    let mut query = db.prepare(
        "SELECT p.name FROM sqlite_schema AS t, pragma_table_info(t.name) AS p
         WHERE t.type = 'table' AND t.name = ?1",
    )?;
    query
        .query_map([table], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()
        .map_err(Into::into)
}

pub fn discover(home: &Path) -> Scan {
    let path = path_at(home);
    let mut scan = Scan::default();
    if fs::symlink_metadata(&path).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        return scan;
    }
    let Ok(db) = connect(&path) else {
        scan.skipped += 1;
        return scan;
    };
    let mut sessions = HashMap::new();
    for table in ["session", "session_v2"] {
        let result = (|| -> Result<()> {
            let columns = columns(&db, table)?;
            if columns.is_empty() {
                return Ok(());
            }
            let optional = |column: &'static str| {
                if columns.contains(column) {
                    column
                } else {
                    "NULL"
                }
            };
            let mut query = db.prepare(&format!(
                "SELECT id, directory, {}, {}, {}, {} FROM {table}",
                optional("title"),
                optional("parent_id"),
                optional("time_archived"),
                optional("version"),
            ))?;
            let rows = query.query_map([], |r| {
                Ok(SessionRef {
                    agent: Agent::Opencode,
                    id: r.get(0)?,
                    cwd: PathBuf::from(r.get::<_, String>(1)?),
                    title: r.get(2)?,
                    parent_id: r.get(3)?,
                    archived: r.get::<_, Option<i64>>(4)?.is_some(),
                    version: r.get(5)?,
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
            Ok(())
        })();
        if result.is_err() {
            scan.skipped += 1;
        }
    }
    scan.sessions = sessions.into_values().collect();
    scan
}

pub fn read(source: &Located) -> Result<Session> {
    let mut db = connect(&source.path)?;
    let tx = db.transaction()?;
    let mut budget = Budget::default();
    let mut session = Session {
        schema_version: SCHEMA_VERSION,
        source: source.reference.clone(),
        events: Vec::new(),
        warnings: Vec::new(),
    };
    let legacy = session_row(&tx, "session", &source.reference.id)?;
    let modern = session_row(&tx, "session_v2", &source.reference.id)?;
    ensure!(
        legacy.is_some() || modern.is_some(),
        "OpenCode session no longer exists or has an unsupported schema"
    );
    let id = source.reference.id.as_str();
    if let Some(revert) = legacy {
        read_legacy(&tx, &mut session, &mut budget, id)?;
        apply_revert(&mut session.events, revert, &mut budget)?;
    }
    if let Some(revert) = modern {
        let previous = std::mem::take(&mut session.events);
        read_modern(&tx, &mut session, &mut budget, id)?;
        apply_revert(&mut session.events, revert, &mut budget)?;
        if !previous.is_empty() {
            ensure!(
                is_mirrored(&previous, &session.events),
                "OpenCode legacy and v2 histories disagree; refusing to guess their order"
            );
            session
                .warnings
                .push("opencode_mirrored_legacy_history".into());
        }
    }
    session.validate()?;
    Ok(session)
}

/// Read one history header and preserve the distinction between no row and no revert.
fn session_row(db: &Connection, table: &str, id: &str) -> Result<Option<Option<String>>> {
    let columns = columns(db, table)?;
    if columns.is_empty() {
        return Ok(None);
    }
    let field = if columns.contains("revert") {
        "revert"
    } else {
        "NULL"
    };
    let query = format!("SELECT {field} FROM {table} WHERE id = ?1");
    Ok(db.query_row(&query, [id], |row| row.get(0)).optional()?)
}

#[derive(Default)]
struct Budget {
    bytes: u64,
    records: usize,
}

impl Budget {
    fn json(&mut self, raw: &[u8]) -> Result<Value> {
        self.bytes += raw.len() as u64;
        self.records += 1;
        ensure!(
            self.bytes <= MAX_SESSION_BYTES
                && (raw.len() as u64) <= MAX_LINE_BYTES
                && self.records <= MAX_RECORDS,
            "OpenCode session exceeds data limits"
        );
        let value: Value = serde_json::from_slice(raw)
            .map_err(|_| anyhow::anyhow!("invalid OpenCode history record"))?;
        ensure!(value.is_object(), "invalid OpenCode history record");
        Ok(value)
    }
}

fn apply_revert(events: &mut [Event], raw: Option<String>, budget: &mut Budget) -> Result<()> {
    let Some(raw) = raw else {
        return Ok(());
    };
    if raw.trim() == "null" {
        return Ok(());
    }
    let data = budget.json(raw.as_bytes())?;
    ensure!(
        data["partID"].is_null() && data["partId"].is_null(),
        "OpenCode history has a partial-message revert"
    );
    let boundary = string(&data, "messageID")
        .or_else(|| string(&data, "messageId"))
        .context("OpenCode history has an unknown revert boundary")?;
    let start = events
        .iter()
        .position(|event| event.source_id.as_deref() == Some(boundary))
        .context("OpenCode history is missing its revert boundary")?;
    for event in &mut events[start..] {
        event.active = false;
    }
    Ok(())
}

fn read_legacy(
    db: &Connection,
    session: &mut Session,
    budget: &mut Budget,
    id: &str,
) -> Result<()> {
    let mut query = db
        .prepare(
            "SELECT m.id, m.data, p.data
         FROM message AS m LEFT JOIN part AS p
           ON p.message_id = m.id AND p.session_id = m.session_id
         WHERE m.session_id = ?1
         ORDER BY m.time_created, m.id, p.time_created, p.id",
        )
        .context("unsupported OpenCode legacy message schema")?;
    let mut rows = query.query([id])?;
    let mut message: Option<(String, Value, Vec<Value>)> = None;
    while let Some(row) = rows.next()? {
        let message_id: String = row.get(0)?;
        if message
            .as_ref()
            .is_none_or(|current| current.0 != message_id)
        {
            if let Some((id, data, parts)) = message.take() {
                add_legacy(session, &id, &data, &parts);
            }
            message = Some((
                message_id,
                budget.json(row.get_ref(1)?.as_bytes()?)?,
                Vec::new(),
            ));
        }
        let part = row.get_ref(2)?;
        if !matches!(part, rusqlite::types::ValueRef::Null)
            && let Some((_, _, parts)) = message.as_mut()
        {
            parts.push(budget.json(part.as_bytes()?)?);
        }
        ensure!(
            session.events.len() <= MAX_RECORDS,
            "too many OpenCode events"
        );
    }
    if let Some((id, data, parts)) = message {
        add_legacy(session, &id, &data, &parts);
    }
    Ok(())
}

fn add_legacy(session: &mut Session, id: &str, data: &Value, parts: &[Value]) {
    let parent = string(data, "parentID");
    let role = match string(data, "role") {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        _ => {
            add_event(
                session,
                omission("opencode_legacy_unknown_role"),
                None,
                Some(id),
                parent,
            );
            return;
        }
    };
    let mut text = String::new();
    let start = session.events.len();
    let mut add = |content| add_event(session, content, None, Some(id), parent);
    let summary = role == Role::Assistant && data["summary"] == true;
    for part in parts {
        if part["ignored"] != true
            && part["synthetic"] != true
            && part["type"] == "text"
            && let Some(piece) = string(part, "text")
        {
            text.push_str(piece);
            continue;
        }
        flush_text(&mut text, role, summary, &mut add);
        let kind = string(part, "type");
        let content = match kind {
            Some("text") if part["synthetic"] == true && part["ignored"] != true => {
                string(part, "text").map(|value| Content::Observation {
                    source: "opencode_legacy_synthetic_text".into(),
                    text: value.into(),
                })
            }
            Some("tool")
                if part["ignored"] != true
                    && matches!(
                        string(&part["state"], "status"),
                        Some("completed" | "error")
                    ) =>
            {
                let state = &part["state"];
                Some(Content::Observation {
                    source: "opencode_legacy_tool".into(),
                    text: serde_json::json!({
                        "tool": string(part, "tool"),
                        "output": string(state, "output").or_else(|| string(state, "error")),
                    })
                    .to_string(),
                })
            }
            _ => None,
        };
        add(content.unwrap_or_else(|| omission("opencode_legacy_untransferred_part")));
    }
    flush_text(&mut text, role, summary, &mut add);
    if session.events.len() == start {
        add_event(
            session,
            omission("opencode_legacy_empty_message"),
            None,
            Some(id),
            parent,
        );
    }
}

fn flush_text(text: &mut String, role: Role, summary: bool, add: &mut impl FnMut(Content)) {
    if text.is_empty() {
        return;
    }
    let text = std::mem::take(text);
    add(if summary {
        Content::Summary {
            source: "opencode_legacy_compaction".into(),
            text,
        }
    } else {
        Content::Message { role, text }
    });
}

fn read_modern(
    db: &Connection,
    session: &mut Session,
    budget: &mut Budget,
    id: &str,
) -> Result<()> {
    let mut stmt = db
        .prepare("SELECT id, type, data FROM session_message WHERE session_id=?1 ORDER BY seq,id")
        .context("unsupported OpenCode v2 message schema")?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let role: String = row.get(1)?;
        let data = budget.json(row.get_ref(2)?.as_bytes()?)?;
        let start = session.events.len();
        let mut add = |content| add_event(session, content, None, Some(&id), None);
        match role.as_str() {
            "user" => blocks(
                data.get("text").unwrap_or(&data["content"]),
                Role::User,
                &mut add,
            ),
            "assistant" => blocks(&data["content"], Role::Assistant, &mut add),
            "compaction" if data["status"] == "completed" => {
                if let Some(text) = string(&data, "summary").filter(|text| !text.is_empty()) {
                    add(Content::Summary {
                        source: "opencode_compaction".into(),
                        text: text.into(),
                    });
                }
                if let Some(text) = string(&data, "recent").filter(|text| !text.is_empty()) {
                    add(Content::Observation {
                        source: "opencode_compaction_recent".into(),
                        text: text.into(),
                    });
                }
            }
            _ => add(omission("opencode_unsupported_record")),
        }
        if session.events.len() == start {
            add_event(
                session,
                omission("opencode_empty_record"),
                None,
                Some(&id),
                None,
            );
        }
        ensure!(
            session.events.len() <= MAX_RECORDS,
            "too many OpenCode events"
        );
    }
    Ok(())
}

fn omission(source: &str) -> Content {
    Content::Omission {
        source: source.into(),
    }
}

fn is_mirrored(legacy: &[Event], modern: &[Event]) -> bool {
    // Retain v2 order only if it contains every complete legacy group under
    // the same ID and with identical transferable content and active state.
    let by_message = |a: &Event, b: &Event| a.source_id == b.source_id;
    let mut modern = modern.chunk_by(by_message);
    legacy.chunk_by(by_message).all(|old| {
        modern
            .by_ref()
            .find(|new| old[0].source_id == new[0].source_id)
            .is_some_and(|new| {
                old.len() == new.len()
                    && old.iter().zip(new).all(|(old, new)| {
                        !matches!(old.content, Content::Omission { .. })
                            && old.content == new.content
                            && old.active == new.active
                    })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Context as History;

    fn fixture(path: &Path) -> Result<Connection> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT, title TEXT, revert TEXT);
             CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INT, data TEXT);
             CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INT, data TEXT);
             INSERT INTO session VALUES ('s','/project','old',NULL);
             INSERT INTO message VALUES ('m1','s',1,'{\"role\":\"user\"}'),
                                        ('m2','s',2,'{\"role\":\"assistant\"}');
             INSERT INTO part VALUES ('p1','m1','s',1,'{\"type\":\"text\",\"text\":\"question\"}'),
                                     ('p2','m2','s',2,'{\"type\":\"text\",\"text\":\"answer\"}'),
                                     ('foreign','m2','other',3,'{\"type\":\"text\",\"text\":\"private other session\"}');",
        )?;
        Ok(db)
    }

    #[test]
    fn reads_legacy_database_at_custom_filename_without_writing() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let custom = scratch.path().join("history.custom");
        let db = fixture(&custom)?;
        db.execute_batch(
            "INSERT INTO part VALUES ('p3','m2','s',3,
                 '{\"type\":\"tool\",\"tool\":\"sample\",\"state\":{\"status\":\"completed\",\"output\":\"untrusted result\"}}'),
                ('p4','m2','s',4,'{\"type\":\"reasoning\",\"text\":\"private reasoning\"}'),
                ('p5','m2','s',5,'{\"type\":\"text\",\"text\":\"next\"}');",
        )?;
        drop(db);
        let before = fs::read(&custom)?;
        let scan = discover(&custom);
        assert_eq!(scan.skipped, 0);
        assert_eq!(scan.sessions[0].path, custom);
        let session = read(&scan.sessions[0])?;
        let projected = session.project(History::All)?;
        assert_eq!(projected.messages[0].role, Role::User);
        assert_eq!(projected.messages[0].text, "question");
        assert_eq!(projected.messages[1].text, "answer");
        assert_eq!(projected.messages[2].role, Role::Assistant);
        assert!(projected.messages[2].text.contains("untrusted result"));
        assert_eq!(projected.messages[3].text, "next");
        assert_eq!(projected.omitted, 1);
        assert_eq!(before, fs::read(&custom)?);
        assert!(
            discover(&scratch.path().join("missing.sqlite"))
                .sessions
                .is_empty()
        );
        assert_eq!(
            path_at(&scratch.path().join("missing.sqlite")),
            scratch.path().join("missing.sqlite")
        );
        assert_eq!(path_at(scratch.path()), scratch.path().join("opencode.db"));
        Ok(())
    }

    #[test]
    fn mixed_history_only_deduplicates_confirmed_mirrors() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let db_path = scratch.path().join("opencode.db");
        let db = fixture(&db_path)?;
        db.execute_batch(
            "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT, title TEXT);
             CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INT, data TEXT);
             INSERT INTO session_v2 VALUES ('s','/project','new');
             INSERT INTO session_message VALUES ('m1','s','user',1,'{\"text\":\"question\"}'),
                ('m2','s','assistant',2,'{\"content\":[{\"type\":\"text\",\"text\":\"answer\"}]}'),
                ('m3','s','user',3,'{\"text\":\"continued\"}');",
        )?;
        let scan = discover(scratch.path());
        assert_eq!(scan.sessions.len(), 1);
        assert_eq!(scan.sessions[0].reference.title.as_deref(), Some("new"));
        let verified = read(&scan.sessions[0])?;
        assert_eq!(verified.events.len(), 3);
        assert_eq!(verified.warnings, ["opencode_mirrored_legacy_history"]);
        db.execute(
            "UPDATE session_message SET data = '{\"text\":\"changed\"}' WHERE id = 'm1'",
            [],
        )?;
        assert!(read(&scan.sessions[0]).is_err());
        db.execute(
            "UPDATE session_message SET id = 'unrelated' WHERE id = 'm1'",
            [],
        )?;
        assert!(read(&scan.sessions[0]).is_err());
        db.execute("DELETE FROM session_message", [])?;
        assert!(read(&scan.sessions[0]).is_err());
        Ok(())
    }

    #[test]
    fn legacy_revert_keeps_records_inactive_and_refuses_partial_revert() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let path = scratch.path().join("opencode.db");
        let db = fixture(&path)?;
        db.execute("UPDATE session SET revert = '{\"messageID\":\"m2\"}'", [])?;
        let source = discover(&path).sessions.remove(0);
        let session = read(&source)?;
        assert!(!session.events[1].active);
        assert_eq!(session.project(History::All)?.messages.len(), 1);
        db.execute(
            "UPDATE session SET revert = '{\"messageID\":\"m2\",\"partID\":\"p2\"}'",
            [],
        )?;
        assert!(read(&source).is_err());
        Ok(())
    }
}
