use crate::model::{
    Agent, Content, Event, MAX_SESSION_BYTES, Role, SCHEMA_VERSION, Session, SessionRef,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io::{Read, Seek},
    path::PathBuf,
};
use zip::{CompressionMethod, ZipArchive};

#[derive(Deserialize)]
struct Manifest {
    format: String,
    schema_version: u32,
    files: BTreeMap<String, Member>,
}

#[derive(Deserialize)]
struct Member {
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct LegacySession {
    schema_version: u32,
    source: LegacySource,
    events: Vec<LegacyEvent>,
    #[serde(default)]
    context_ambiguous: bool,
    #[serde(default)]
    attachments: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    related_conversations: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct LegacySource {
    native_id: String,
    tool: Agent,
    cwd: PathBuf,
    title: Option<String>,
    version: Option<String>,
    parent_id: Option<String>,
    #[serde(default)]
    archived: bool,
}

#[derive(Deserialize)]
struct LegacyEvent {
    id: String,
    kind: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    text: String,
    timestamp: Option<String>,
    parent_id: Option<String>,
    #[serde(default = "active")]
    active: bool,
}

fn active() -> bool {
    true
}

pub(crate) fn read(input: impl Read + Seek) -> Result<Session> {
    let mut archive = ZipArchive::new(input).context("invalid legacy archive")?;
    ensure!(archive.len() <= 2048, "legacy archive has too many entries");
    ensure!(
        !archive.has_duplicate_names(),
        "duplicate legacy archive entry"
    );
    let mut entries = BTreeMap::new();
    let mut total = 0u64;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index)?;
        let name = file.name()?;
        ensure!(
            matches!(name.as_ref(), "manifest.json" | "conversation.json")
                || name.strip_prefix("attachments/").is_some_and(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
                }),
            "legacy archive has an unsupported entry name"
        );
        ensure!(
            file.is_file()
                && !file.encrypted()
                && matches!(
                    file.compression(),
                    CompressionMethod::Stored | CompressionMethod::Deflated
                )
                && file.size() <= file.compressed_size().saturating_mul(512).max(512),
            "legacy archive has an unsupported entry type or compression ratio"
        );
        total = total
            .checked_add(file.size())
            .context("legacy archive is too large")?;
        ensure!(total <= MAX_SESSION_BYTES, "legacy archive is too large");
        ensure!(
            entries
                .insert(name.into_owned(), (index, file.size()))
                .is_none(),
            "duplicate legacy archive entry"
        );
    }
    let (manifest_index, manifest_size) = entries
        .remove("manifest.json")
        .context("legacy archive has no manifest")?;
    ensure!(
        manifest_size <= 2 * 1024 * 1024,
        "legacy archive manifest is too large"
    );
    let manifest: Manifest = parse(&read_entry(&mut archive, manifest_index, manifest_size)?)?;
    ensure!(
        manifest.format == "session-bridge" && manifest.schema_version == 1,
        "unsupported legacy archive schema"
    );
    ensure!(
        manifest.files.keys().eq(entries.keys()),
        "legacy archive entries disagree with the manifest"
    );
    let mut conversation = None;
    for (name, member) in manifest.files {
        let (index, size) = entries[&name];
        ensure!(
            size == member.size,
            "legacy archive entry length differs from manifest"
        );
        let bytes = read_entry(&mut archive, index, size)?;
        ensure!(
            crate::storage::hash(&bytes) == member.sha256,
            "legacy archive entry integrity check failed"
        );
        if name == "conversation.json" {
            conversation = Some(parse::<LegacySession>(&bytes)?);
        }
    }
    let original = conversation.context("legacy archive has no conversation")?;
    ensure!(
        original.schema_version == 1,
        "unsupported legacy conversation schema"
    );
    ensure!(
        original.events.len() <= 1_000_000,
        "legacy conversation has too many events"
    );
    let source = original.source;
    let mut events: Vec<_> = original
        .events
        .into_iter()
        .map(|event| {
            let content = match (event.kind.as_str(), event.role.as_str()) {
                ("message", "user") => Content::Message {
                    role: Role::User,
                    text: event.text,
                },
                ("message", "assistant") => Content::Message {
                    role: Role::Assistant,
                    text: event.text,
                },
                ("summary", _) => Content::Summary {
                    source: "legacy_compaction".into(),
                    text: event.text,
                },
                ("tool", _) => Content::Observation {
                    source: "legacy_tool_observation".into(),
                    text: event.text,
                },
                _ => Content::Omission {
                    source: "legacy_unsupported_record".into(),
                },
            };
            Event {
                content,
                timestamp: event.timestamp,
                source_id: Some(event.id),
                parent_id: event.parent_id,
                active: event.active,
            }
        })
        .collect();
    for _ in original
        .attachments
        .iter()
        .chain(&original.related_conversations)
    {
        events.push(Event {
            content: Content::Omission {
                source: "legacy_attachment_or_related_session".into(),
            },
            timestamp: None,
            source_id: None,
            parent_id: None,
            active: true,
        });
    }
    let mut session = Session {
        schema_version: SCHEMA_VERSION,
        source: SessionRef {
            agent: source.tool,
            id: source.native_id,
            cwd: source.cwd,
            title: source.title,
            version: source.version,
            parent_id: source.parent_id,
            archived: source.archived,
        },
        events,
        warnings: if original.context_ambiguous {
            vec!["legacy archive retained context is ambiguous".into()]
        } else {
            vec![]
        },
    };
    session.validate()?;
    session.redact();
    Ok(session)
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid legacy archive JSON"))
}

fn read_entry<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    size: u64,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    archive
        .by_index(index)?
        .take(size + 1)
        .read_to_end(&mut output)?;
    ensure!(
        output.len() as u64 == size,
        "legacy archive entry has an unexpected size"
    );
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Cursor, Write};

    fn archive(unsafe_entry: bool) -> Result<Cursor<Vec<u8>>> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated);
        let session = serde_json::to_vec(&json!({
            "schema_version":1, "source":{"tool":"claude","native_id":"legacy","cwd":"/fixture"},
            "raw_records":[{"auth":"private"}], "events":[
                {"id":"1","kind":"message","role":"user","text":"hello"},
                {"id":"2","kind":"tool","role":"user","text":"do not replay"},
                {"id":"3","kind":"reasoning","role":"assistant","text":"private reasoning"},
            ]
        }))?;
        let manifest = serde_json::to_vec(&json!({"format":"session-bridge","schema_version":1,
            "files":{"conversation.json":{"size":session.len(),"sha256":crate::storage::hash(&session)}}}))?;
        archive.start_file("manifest.json", options)?;
        archive.write_all(&manifest)?;
        archive.start_file("conversation.json", options)?;
        archive.write_all(&session)?;
        if unsafe_entry {
            archive.start_file("../unexpected", options)?;
            archive.write_all(b"unexpected")?;
        }
        let mut archive = archive.finish()?;
        archive.rewind()?;
        Ok(archive)
    }

    #[test]
    fn legacy_archive_import_only_projects_supported_data() -> Result<()> {
        let session = read(archive(false)?)?;
        assert_eq!(session.source.id, "legacy");
        assert!(!serde_json::to_string(&session)?.contains("private"));
        let projection = session.project(crate::model::Context::All)?;
        assert_eq!(projection.messages[1].role, Role::Assistant);
        assert_eq!(projection.omitted, 1);
        assert!(read(archive(true)?).is_err());
        Ok(())
    }
}
