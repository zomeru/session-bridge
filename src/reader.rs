use crate::model::{
    Agent, Content, Event, MAX_LINE_BYTES, MAX_SESSION_BYTES, Role, SCHEMA_VERSION, Session,
    SessionRef,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, Metadata},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct Located {
    pub reference: SessionRef,
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub sessions: Vec<Located>,
    pub skipped: usize,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct Stamp {
    pub len: u64,
    pub updated: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    fn read(meta: &Metadata) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            updated: meta
                .modified()
                .context("session modification time unavailable")?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

pub(crate) fn stamp(path: &Path) -> Result<Stamp> {
    let metadata = fs::symlink_metadata(path).context("session file metadata unavailable")?;
    ensure!(metadata.is_file(), "expected a regular session file");
    Stamp::read(&metadata)
}

fn jsonl(path: &Path, parse: impl FnOnce(&mut dyn BufRead) -> Result<()>) -> Result<()> {
    let before = stamp(path)?;
    ensure!(
        before.len <= MAX_SESSION_BYTES,
        "session exceeds the read size limit"
    );
    let file = File::open(path).context("could not open session file")?;
    ensure!(
        Stamp::read(&file.metadata()?)? == before,
        "session file changed before read"
    );
    let input: Box<dyn Read> = if path.extension().is_some_and(|suffix| suffix == "zst") {
        let mut decoder =
            zstd::stream::read::Decoder::new(file).context("invalid compressed session")?;
        decoder.window_log_max(27)?;
        Box::new(decoder)
    } else {
        Box::new(file)
    };
    let mut counted = BufReader::new(input.take(MAX_SESSION_BYTES + 1));
    parse(&mut counted)?;
    ensure!(
        stamp(path)? == before,
        "session changed during read, retry after it is idle"
    );
    Ok(())
}

fn next_record(
    reader: &mut dyn BufRead,
    buffer: &mut Vec<u8>,
    total: &mut u64,
) -> Result<Option<Value>> {
    loop {
        buffer.clear();
        let length = reader.take(MAX_LINE_BYTES + 1).read_until(b'\n', buffer)?;
        if length == 0 {
            return Ok(None);
        }
        *total += length as u64;
        ensure!(
            length as u64 <= MAX_LINE_BYTES && *total <= MAX_SESSION_BYTES,
            "session exceeds decoding limits"
        );
        if buffer.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let value: Value = serde_json::from_slice(buffer)
            .map_err(|_| anyhow::anyhow!("malformed session record"))?;
        ensure!(value.is_object(), "unsupported session record");
        return Ok(Some(value));
    }
}

pub fn discover(agent: Agent, home: &Path) -> Scan {
    discover_with(agent, home, metadata)
}

pub fn apply_codex_titles(sessions: &mut [Located], home: &Path, sqlite_home: &Path, redact: bool) {
    if sessions.is_empty() {
        return;
    }
    let mut titles = HashMap::new();
    let _ = jsonl(&home.join("session_index.jsonl"), |reader| {
        let mut buffer = Vec::new();
        let mut total = 0;
        while let Some(row) = next_record(reader, &mut buffer, &mut total)? {
            if let (Some(id), Some(title)) = (string(&row, "id"), string(&row, "thread_name")) {
                titles.insert(id.to_owned(), title.to_owned());
            }
        }
        Ok(())
    });

    // Current Codex imports persist their title in the state database.
    let db_path = sqlite_home.join("state_5.sqlite");
    let db = (|| -> Result<Connection> {
        stamp(&db_path)?;
        let db = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::ZERO)?;
        db.pragma_update(None, "trusted_schema", "OFF")?;
        Ok(db)
    })()
    .ok();
    let mut query = db
        .as_ref()
        .and_then(|db| db.prepare("SELECT title FROM threads WHERE id = ?1").ok());
    for session in sessions {
        let id = &session.reference.id;
        let title = query
            .as_mut()
            .and_then(|query| query.query_row([id], |row| row.get::<_, String>(0)).ok())
            .filter(|title| !title.trim().is_empty())
            .or_else(|| titles.remove(id).filter(|title| !title.trim().is_empty()));
        if let Some(title) = title {
            session.reference.title = Some(if redact {
                crate::model::scrub(&title, &mut 0)
            } else {
                title
            });
        }
    }
}

pub(crate) fn discover_with(
    agent: Agent,
    home: &Path,
    mut load: impl FnMut(Agent, &Path, bool) -> Result<SessionRef>,
) -> Scan {
    if agent == Agent::Opencode {
        return crate::opencode::discover(home);
    }
    let roots = match agent {
        Agent::Claude => vec![(home.join("projects"), false, 2)],
        Agent::Codex => vec![
            (home.join("sessions"), false, 8),
            (home.join("archived_sessions"), true, 8),
        ],
        Agent::Opencode => unreachable!(),
    };
    let mut scan = Scan::default();
    for (root, archived, depth) in roots {
        if !root.exists() {
            continue;
        }
        for result in WalkDir::new(root)
            .max_depth(depth)
            .follow_root_links(false)
            .follow_links(false)
        {
            let entry = match result {
                Ok(entry) => entry,
                Err(_) => {
                    scan.skipped += 1;
                    continue;
                }
            };
            if !entry.file_type().is_file() || !is_transcript(entry.path(), agent) {
                continue;
            }
            let path = entry.into_path();
            match load(agent, &path, archived) {
                Ok(reference) => scan.sessions.push(Located { reference, path }),
                Err(_) => scan.skipped += 1,
            }
        }
    }
    scan
}

fn is_transcript(path: &Path, agent: Agent) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
        || (agent == Agent::Codex
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".jsonl.zst")))
}

pub(crate) fn metadata(agent: Agent, path: &Path, archived: bool) -> Result<SessionRef> {
    let mut reference: Option<SessionRef> = None;
    let mut claude_title = None;
    let mut claude_paste_seen = false;
    jsonl(path, |reader| {
        let mut buffer = Vec::new();
        let mut total = 0;
        for _ in 0..64 {
            let row = match next_record(reader, &mut buffer, &mut total) {
                Ok(Some(row)) => row,
                Ok(None) => break,
                // An in-progress tail does not invalidate metadata already found.
                Err(_) if agent == Agent::Claude && reference.is_some() => break,
                Err(error) => return Err(error),
            };
            match agent {
                Agent::Claude => {
                    let Some(id) = string(&row, "sessionId") else {
                        continue;
                    };
                    if row["isSidechain"] == true {
                        continue;
                    }
                    let kind = string(&row, "type");
                    if !matches!(kind, Some("user" | "assistant" | "custom-title")) {
                        continue;
                    }
                    ensure!(
                        path.file_stem().and_then(|stem| stem.to_str()) == Some(id),
                        "Claude transcript ID does not match file name"
                    );
                    if kind == Some("custom-title") {
                        if let Some(title) =
                            string(&row, "customTitle").filter(|t| !t.trim().is_empty())
                        {
                            claude_title = Some(title.to_owned());
                            if let Some(existing) = &mut reference {
                                existing.title = claude_title.take();
                                break;
                            }
                        }
                        continue;
                    }
                    let Some(cwd) = string(&row, "cwd") else {
                        continue;
                    };
                    let existing = reference.get_or_insert_with(|| SessionRef {
                        agent,
                        id: id.into(),
                        cwd: cwd.into(),
                        title: claude_title.take(),
                        version: string(&row, "version").map(str::to_owned),
                        parent_id: string(&row, "parentSessionId").map(str::to_owned),
                        archived,
                    });
                    if existing.title.is_none()
                        && kind == Some("user")
                        && row["isMeta"] != true
                        && row["isCompactSummary"] != true
                        && string(&row["message"], "role").is_none_or(|role| role == "user")
                    {
                        existing.title = text_parts(&row["message"]["content"])
                            .find_map(|text| {
                                if claude_pasted_text(text) {
                                    claude_paste_seen = true;
                                    None
                                } else {
                                    claude_title_text(text)
                                }
                            })
                            .map(title_from);
                    }
                    if existing.title.is_some() || total >= 512 * 1024 {
                        break;
                    }
                }
                Agent::Codex => {
                    if let Some(ref mut existing) = reference {
                        let payload = &row["payload"];
                        let text = if row["type"] == "response_item"
                            && payload["type"] == "message"
                            && payload["role"] == "user"
                        {
                            first_text(&payload["content"])
                        } else if row["type"] == "event_msg" && payload["type"] == "user_message" {
                            string(payload, "message")
                        } else {
                            None
                        };
                        if let Some(text) = text.filter(|text| !codex_injected_context(text)) {
                            existing.title = Some(title_from(text));
                            break;
                        }
                        continue;
                    }
                    ensure!(
                        row["type"] == "session_meta",
                        "unsupported Codex rollout header"
                    );
                    let meta = &row["payload"];
                    let id = string(meta, "id").context("Codex rollout has no ID")?;
                    let cwd = string(meta, "cwd").context("Codex rollout has no workspace")?;
                    reference = Some(SessionRef {
                        agent,
                        id: id.into(),
                        cwd: cwd.into(),
                        title: string(meta, "title")
                            .filter(|title| !title.trim().is_empty())
                            .map(str::to_owned),
                        version: string(meta, "cli_version").map(str::to_owned),
                        parent_id: string(meta, "forked_from_id").map(str::to_owned),
                        archived,
                    });
                    if reference
                        .as_ref()
                        .is_some_and(|reference| reference.title.is_some())
                    {
                        break;
                    }
                }
                Agent::Opencode => bail!("OpenCode uses a database"),
            }
        }
        Ok(())
    })?;
    let mut reference = reference.context("supported session metadata not found")?;
    if reference.title.is_none() && claude_paste_seen {
        reference.title = Some("Pasted content".into());
    }
    Ok(reference)
}

pub fn read(located: &Located) -> Result<Session> {
    if located.reference.agent == Agent::Opencode {
        return crate::opencode::read(located);
    }
    let mut session = Session {
        schema_version: SCHEMA_VERSION,
        source: located.reference.clone(),
        events: Vec::new(),
        warnings: Vec::new(),
    };
    jsonl(&located.path, |reader| {
        let mut buffer = Vec::new();
        let mut total = 0;
        let mut nodes = HashMap::new();
        let mut leaf = None;
        let mut custom_title = None;
        let mut generated_title = None;
        let mut codex_rollback = false;
        let mut first = true;
        while let Some(row) = next_record(reader, &mut buffer, &mut total)? {
            match located.reference.agent {
                Agent::Claude => {
                    if row["isSidechain"] == true {
                        continue;
                    }
                    if let Some(id) = string(&row, "sessionId") {
                        ensure!(
                            id == located.reference.id,
                            "Claude transcript contains another session ID"
                        );
                    }
                    if let Some(id) = string(&row, "uuid") {
                        let mut parent = string(&row, "parentUuid");
                        if parent.is_none()
                            && row["type"] == "system"
                            && row["subtype"] == "compact_boundary"
                        {
                            let logical = string(&row, "logicalParentUuid");
                            let tail =
                                string(&row["compactMetadata"]["preservedSegment"], "tailUuid");
                            // The runtime parent resets at compaction. The preserved
                            // tail can still link the transcript if the logical parent is absent.
                            parent = logical
                                .filter(|id| nodes.contains_key(*id))
                                .or_else(|| tail.filter(|id| nodes.contains_key(*id)))
                                .or(logical)
                                .or(tail);
                        }
                        ensure!(
                            nodes
                                .insert(id.to_owned(), parent.map(str::to_owned))
                                .is_none(),
                            "duplicate Claude message identifier"
                        );
                        if matches!(row["type"].as_str(), Some("user" | "assistant"))
                            && row["isMeta"] != true
                        {
                            leaf = Some(id.to_owned());
                        }
                    }
                    let title_field = match string(&row, "type") {
                        Some("custom-title") => Some((&mut custom_title, "customTitle")),
                        Some("ai-title") => Some((&mut generated_title, "aiTitle")),
                        _ => None,
                    };
                    if let Some((saved, field)) = title_field {
                        if let Some(title) = string(&row, field).filter(|t| !t.trim().is_empty()) {
                            *saved = Some(title.to_owned());
                        }
                    } else {
                        claude(&row, &mut session);
                    }
                }
                Agent::Codex => {
                    if first {
                        ensure!(
                            row["type"] == "session_meta"
                                && row["payload"]["id"] == located.reference.id,
                            "Codex rollout identity changed"
                        );
                        ensure!(
                            row["payload"]["cwd"]
                                .as_str()
                                .is_some_and(|cwd| Path::new(cwd) == located.reference.cwd),
                            "Codex rollout workspace changed"
                        );
                    } else if row["type"] == "session_meta" {
                        bail!("multiple Codex headers in one rollout");
                    }
                    if row["payload"]["type"] == "thread_rolled_back" {
                        codex_rollback = true;
                    }
                    codex(&row, &mut session);
                }
                Agent::Opencode => unreachable!(),
            }
            ensure!(
                session.events.len() <= 1_000_000 && nodes.len() <= 1_000_000,
                "too many session events"
            );
            first = false;
        }
        if !nodes.is_empty() {
            let mut active = HashSet::new();
            let mut current = leaf;
            while let Some(id) = current {
                ensure!(active.insert(id.clone()), "cycle in Claude session history");
                current = match nodes.get(&id) {
                    Some(parent) => parent.clone(),
                    None => {
                        session
                            .warnings
                            .push("Claude parent lineage is incomplete".into());
                        None
                    }
                };
            }
            for event in &mut session.events {
                if let Some(id) = &event.source_id {
                    event.active = active.contains(id);
                }
            }
        }
        if codex_rollback {
            session
                .warnings
                .push("Codex rollback detected. Retained history cannot be inferred safely".into());
        }
        if let Some(title) = custom_title.or(generated_title) {
            session.source.title = Some(title);
        }
        Ok(())
    })?;
    if session.source.title.is_none() {
        session.source.title = session
            .events
            .iter()
            .find_map(|event| match &event.content {
                Content::Message {
                    role: Role::User,
                    text,
                } if event.active => {
                    if located.reference.agent == Agent::Claude {
                        if claude_pasted_text(text) {
                            None
                        } else {
                            claude_title_text(text).map(title_from)
                        }
                    } else {
                        Some(title_from(text))
                    }
                }
                _ => None,
            });
    }
    session.validate()?;
    Ok(session)
}

fn claude(row: &Value, session: &mut Session) {
    let timestamp = string(row, "timestamp");
    let id = string(row, "uuid");
    let parent = string(row, "parentUuid");
    let Some(kind) = string(row, "type") else {
        return;
    };
    let mut add = |content| add_event(session, content, timestamp, id, parent);
    match kind {
        "user" | "assistant" if row["isMeta"] != true => {
            if string(&row["message"], "role").is_some_and(|role| role != kind) {
                add(Content::Omission {
                    source: "claude_inconsistent_message_role".into(),
                });
                return;
            }
            let role = if kind == "user" {
                Role::User
            } else {
                Role::Assistant
            };
            if row["isCompactSummary"] == true {
                if let Some(text) = first_text(&row["message"]["content"]) {
                    add(Content::Summary {
                        source: "claude_compaction".into(),
                        text: text.into(),
                    });
                }
            } else if role == Role::User {
                blocks_with_context(
                    &row["message"]["content"],
                    role,
                    claude_user_context,
                    &mut add,
                );
            } else {
                blocks(&row["message"]["content"], role, &mut add);
            }
        }
        "summary" => {
            if let Some(text) = string(row, "summary") {
                add(Content::Observation {
                    source: "claude_session_summary".into(),
                    text: text.into(),
                });
            }
        }
        "attachment" => add(Content::Omission {
            source: "claude_attachment".into(),
        }),
        _ => {}
    }
}

fn codex(row: &Value, session: &mut Session) {
    let Some(kind) = string(row, "type") else {
        return;
    };
    let payload = &row["payload"];
    let mut add = |content| {
        add_event(
            session,
            content,
            string(row, "timestamp"),
            string(payload, "id"),
            None,
        )
    };
    match kind {
        "response_item" => match string(payload, "type") {
            Some("message") => match string(payload, "role") {
                Some("user")
                    if first_text(&payload["content"]).is_some_and(codex_injected_context) =>
                {
                    add(Content::Omission {
                        source: "codex_injected_context".into(),
                    });
                }
                Some("user") => blocks(&payload["content"], Role::User, &mut add),
                Some("assistant") => blocks(&payload["content"], Role::Assistant, &mut add),
                _ => add(Content::Omission {
                    source: "codex_nonconversation_role".into(),
                }),
            },
            Some("function_call" | "custom_tool_call") => add(Content::Observation {
                source: "codex_tool_call".into(),
                text: format!(
                    "Historical tool: {}",
                    string(payload, "name").unwrap_or("unspecified")
                ),
            }),
            Some("function_call_output" | "custom_tool_call_output") => add(Content::Observation {
                source: "codex_tool_result".into(),
                text: observed_text(&payload["output"]),
            }),
            Some(_) => add(Content::Omission {
                source: "codex_unsupported_response".into(),
            }),
            None => {}
        },
        "compacted" => {
            if let Some(text) = string(payload, "message").filter(|text| !text.is_empty()) {
                add(Content::Summary {
                    source: "codex_compaction".into(),
                    text: text.into(),
                });
            } else if let Some(history) = payload["replacement_history"].as_array() {
                if let Some(text) = history
                    .iter()
                    .rev()
                    .find_map(|item| first_text(&item["content"]))
                {
                    add(Content::Summary {
                        source: "codex_replacement_history".into(),
                        text: text.into(),
                    });
                }
                session.warnings.push(
                    "Codex replacement history contains additional context that was not projected"
                        .into(),
                );
            }
        }
        _ => {}
    }
}

fn codex_injected_context(text: &str) -> bool {
    let start = text.trim_start();
    start == crate::codex_import::OPENING_MARKER
        || start.starts_with("# AGENTS.md instructions for ")
        || [
            "environment_context",
            "user_instructions",
            "developer_instructions",
            "permissions instructions",
        ]
        .iter()
        .any(|name| {
            start
                .strip_prefix('<')
                .and_then(|text| text.strip_prefix(name))
                .is_some_and(|body| body.starts_with(['>', ' ', '\t', '\n']))
        })
}

fn claude_internal_text(text: &str) -> bool {
    let text = text.trim();
    [
        "<local-command-caveat>",
        "<local-command-stdout>",
        "<local-command-stderr>",
        "<command-name>",
        "<command-message>",
        "<command-args>",
        "<system-reminder>",
    ]
    .iter()
    .any(|tag| text.starts_with(tag))
        || matches!(
            text,
            "[Request interrupted by user]" | "[Request interrupted by user for tool use]"
        )
}

fn claude_summary_text(text: &str) -> bool {
    text.trim_start().starts_with(
        "This session is being continued from a previous conversation that ran out of context.",
    )
}

fn claude_pasted_text(text: &str) -> bool {
    text.trim_start()
        .strip_prefix("<pasted_content")
        .is_some_and(|rest| rest.starts_with([' ', '\t', '>']))
}

fn claude_title_text(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty() && !claude_internal_text(text) && !claude_summary_text(text)).then_some(text)
}

fn claude_user_context(text: &str) -> Option<Content> {
    if claude_internal_text(text) {
        Some(Content::Omission {
            source: "claude_internal_notice".into(),
        })
    } else if claude_summary_text(text) {
        Some(Content::Summary {
            source: "claude_continuation_summary".into(),
            text: text.into(),
        })
    } else {
        None
    }
}

pub(crate) fn blocks(value: &Value, role: Role, add: &mut impl FnMut(Content)) {
    blocks_with_context(value, role, |_| None, add);
}

fn blocks_with_context(
    value: &Value,
    role: Role,
    classify: impl Fn(&str) -> Option<Content>,
    add: &mut impl FnMut(Content),
) {
    if let Some(text) = value.as_str() {
        add(classify(text).unwrap_or_else(|| Content::Message {
            role,
            text: text.into(),
        }));
    } else if let Some(blocks) = value.as_array() {
        let mut text = String::new();
        for block in blocks {
            let kind = string(block, "type").unwrap_or("unknown");
            if matches!(kind, "text" | "input_text" | "output_text") {
                if let Some(piece) = string(block, "text") {
                    if let Some(context) = classify(piece) {
                        if !text.is_empty() {
                            add(Content::Message {
                                role,
                                text: std::mem::take(&mut text),
                            });
                        }
                        add(context);
                    } else {
                        text.push_str(piece);
                    }
                }
                continue;
            }
            if !text.is_empty() {
                add(Content::Message {
                    role,
                    text: std::mem::take(&mut text),
                });
            }
            match kind {
                "tool_result" => add(Content::Observation {
                    source: "tool_result".into(),
                    text: observed_text(&block["content"]),
                }),
                "tool_use" | "tool" => add(Content::Observation {
                    source: "tool_call".into(),
                    text: format!(
                        "Historical tool: {}",
                        string(block, "name")
                            .or_else(|| string(block, "tool"))
                            .unwrap_or("unspecified")
                    ),
                }),
                _ => add(Content::Omission {
                    source: "untransferred_content_block".into(),
                }),
            }
        }
        if !text.is_empty() {
            add(Content::Message { role, text });
        }
    } else {
        add(Content::Omission {
            source: "unsupported_content".into(),
        });
    }
}

pub(crate) fn add_event(
    session: &mut Session,
    content: Content,
    timestamp: Option<&str>,
    id: Option<&str>,
    parent: Option<&str>,
) {
    session.events.push(Event {
        content,
        timestamp: timestamp.map(str::to_owned),
        source_id: id.map(str::to_owned),
        parent_id: parent.map(str::to_owned),
        active: true,
    });
}

pub(crate) fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn first_text(value: &Value) -> Option<&str> {
    text_parts(value).next()
}

fn text_parts(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_str()
        .into_iter()
        .chain(value.as_array().into_iter().flatten().filter_map(|part| {
            matches!(
                string(part, "type"),
                Some("text" | "input_text" | "output_text")
            )
            .then(|| string(part, "text"))
            .flatten()
        }))
}

fn observed_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    if let Some(blocks) = value.as_array() {
        return blocks
            .iter()
            .filter_map(|block| {
                (block["type"] == "text")
                    .then(|| string(block, "text"))
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    first_text(&value["content"])
        .unwrap_or("[non-text tool output omitted]")
        .into()
}

fn title_from(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
}
