use crate::model::{ProjectedMessage, Role};
use crate::platform::capture_command;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const VERIFIED_VERSION: &str = "opencode v2.2.6";
const MAX_MESSAGES: usize = 9362;
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_EXPORT_BYTES: u64 = 56 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

pub fn validate(messages: &[ProjectedMessage]) -> Result<()> {
    ensure!(
        !messages.is_empty(),
        "OpenCode import requires at least one message"
    );
    ensure!(
        messages.len() <= MAX_MESSAGES
            && messages
                .iter()
                .try_fold(0usize, |size, message| size.checked_add(message.text.len()))
                .is_some_and(|size| size <= MAX_TEXT_BYTES),
        "OpenCode import exceeds the size limit. Use a smaller projection or a handoff."
    );
    Ok(())
}

/// Import into a selected persistent OpenCode database via the official CLI.
/// An existing directory resolves to its standard opencode.db. Any other path
/// names the database itself, including a custom OPENCODE_DB path.
///
/// Each invocation gets a private home and XDG directories, with only the
/// selected database shared through its absolute OPENCODE_DB path.
pub fn import(
    exe: &Path,
    home_or_database: &Path,
    cwd: &Path,
    messages: &[ProjectedMessage],
    title: Option<&str>,
    operation: Uuid,
) -> Result<String> {
    validate(messages)?;
    let cwd = canonical_project(cwd)?;
    let cwd_text = cwd
        .to_str()
        .context("OpenCode requires a Unicode project path")?;
    let database = target_database(home_or_database, true)?;
    let (exe, scratch) = checked_client(exe, &database)?;
    let scratch_path = scratch.path();

    let id = format!("ses_{}", operation.simple());
    let create = !session_exists(&database, &id)?;
    let title = title.unwrap_or("Imported conversation");
    if create {
        let path = scratch_path.join("session.json");
        let mut output = BufWriter::new(File::create(&path)?);
        serde_json::to_writer(
            &mut output,
            &payload(&id, cwd_text, messages, title, operation)?,
        )
        .context("Encode OpenCode transfer")?;
        output.flush()?;
        drop(output);

        let mut command = client_command(&exe, scratch_path, &database);
        command
            .args(["session", "import"])
            .arg(&path)
            .arg("--directory")
            .arg(&cwd)
            .arg("--standalone");
        run(&mut command, "Import OpenCode session", 64 * 1024).with_context(|| {
            format!(
                "OpenCode import {id} may have been interrupted. Reuse the operation to reconcile."
            )
        })?;
    }

    let actual_title = cold_readback(
        &exe,
        scratch_path,
        &database,
        &cwd,
        &id,
        messages,
        operation,
    )?;
    ensure!(
        !create || actual_title.as_deref() == Some(title),
        "OpenCode did not preserve the imported title for session {id}"
    );
    Ok(id)
}

/// Reconcile an existing native import without submitting another import.
pub fn recover(
    exe: &Path,
    database: &Path,
    cwd: &Path,
    messages: &[ProjectedMessage],
    operation: Uuid,
) -> Result<Option<String>> {
    validate(messages)?;
    let database = target_database(database, false)?;
    let id = format!("ses_{}", operation.simple());
    if !session_exists(&database, &id)? {
        return Ok(None);
    }
    let cwd = canonical_project(cwd)?;
    let (exe, scratch) = checked_client(exe, &database)?;
    cold_readback(
        &exe,
        scratch.path(),
        &database,
        &cwd,
        &id,
        messages,
        operation,
    )?;
    Ok(Some(id))
}

fn canonical_project(cwd: &Path) -> Result<PathBuf> {
    let cwd = cwd.canonicalize().context("Resolve the OpenCode project")?;
    ensure!(cwd.is_dir(), "OpenCode project must be a directory");
    Ok(cwd)
}

fn checked_client(exe: &Path, database: &Path) -> Result<(PathBuf, tempfile::TempDir)> {
    let exe = exe
        .canonicalize()
        .context("Resolve the OpenCode executable")?;
    ensure!(
        !has_managed_config(),
        "OpenCode managed configuration prevents an isolated operation"
    );
    let mut temporary = tempfile::Builder::new();
    temporary.prefix("session-bridge-opencode-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp_root = env::temp_dir()
        .canonicalize()
        .context("Resolve the temporary directory")?;
    let scratch = temporary
        .tempdir_in(temp_root)
        .context("Create private OpenCode staging directory")?;
    let mut version = client_command(&exe, scratch.path(), database);
    version.arg("--version");
    let version = run(&mut version, "Check OpenCode version", 4096)?;
    ensure!(
        std::str::from_utf8(&version)?.trim() == VERIFIED_VERSION,
        "OpenCode native import requires v2.2.6. Use handoff for other versions."
    );
    Ok((exe, scratch))
}

fn cold_readback(
    exe: &Path,
    scratch: &Path,
    database: &Path,
    cwd: &Path,
    id: &str,
    messages: &[ProjectedMessage],
    operation: Uuid,
) -> Result<Option<String>> {
    let mut command = client_command(exe, scratch, database);
    command.args(["session", "export", id, "--standalone"]);
    let output = run(
        &mut command,
        "Read back the OpenCode session",
        MAX_EXPORT_BYTES,
    )
    .with_context(|| format!("OpenCode could not verify the published session {id}"))?;
    let result: Value = serde_json::from_slice(&output)
        .map_err(|_| anyhow::anyhow!("OpenCode exported an invalid session"))?;
    verify(&result, id, cwd, messages, operation)?;
    Ok(result["info"]["title"].as_str().map(str::to_owned))
}

fn has_managed_config() -> bool {
    if cfg!(target_os = "windows") {
        return env::var_os("ProgramData")
            .is_some_and(|path| PathBuf::from(path).join("opencode").exists());
    }
    if cfg!(target_os = "macos") {
        return Path::new("/Library/Application Support/opencode").exists();
    }
    Path::new("/etc/opencode").exists()
}

fn target_database(path: &Path, create_parent: bool) -> Result<PathBuf> {
    ensure!(
        path.is_absolute(),
        "OpenCode database path must be absolute"
    );
    let mut path = if path.is_dir() {
        path.join("opencode.db")
    } else {
        path.to_owned()
    };
    let filename = path
        .file_name()
        .context("OpenCode database path is missing its filename")?;
    let parent = path
        .parent()
        .context("OpenCode database path is missing its parent")?;
    if create_parent {
        let mut directories = fs::DirBuilder::new();
        directories.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directories.mode(0o700);
        }
        directories
            .create(parent)
            .context("Create OpenCode database directory")?;
        let parent = parent
            .canonicalize()
            .context("Resolve OpenCode database directory")?;
        path = parent.join(filename);
    }
    ensure!(
        path.to_str().is_some(),
        "OpenCode requires a Unicode database path"
    );
    match fs::symlink_metadata(&path) {
        Ok(metadata) => ensure!(
            metadata.is_file(),
            "OpenCode database must be a regular file"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Inspect OpenCode database"),
    }
    Ok(path)
}

fn session_exists(database: &Path, id: &str) -> Result<bool> {
    if !database.try_exists()? {
        return Ok(false);
    }
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .context("Open the existing OpenCode database read-only")?;
    connection.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")?;
    connection.busy_timeout(Duration::from_secs(2))?;
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM session_v2 WHERE id = ?1)",
            [id],
            |row| row.get(0),
        )
        .context("OpenCode database is not a compatible v2 session store")
}

fn client_command(exe: &Path, scratch: &Path, database: &Path) -> Command {
    let mut command = Command::new(exe);
    command.env_clear().current_dir(scratch);
    for key in ["PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT"] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "OPENCODE_TEST_HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
    ] {
        command.env(key, scratch);
    }
    for (key, subdir) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "runtime"),
        ("OPENCODE_CONFIG_DIR", "config"),
    ] {
        command.env(key, scratch.join(subdir));
    }
    for key in [
        "OPENCODE_DISABLE_DEFAULT_PLUGINS",
        "OPENCODE_DISABLE_AUTOUPDATE",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
        "OPENCODE_DISABLE_MODELS_FETCH",
        "DISABLE_TELEMETRY",
        "DISABLE_ERROR_REPORTING",
    ] {
        command.env(key, "1");
    }
    command
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("OPENCODE_DB", database);
    command
}

fn run(command: &mut Command, operation: &str, max_bytes: u64) -> Result<Vec<u8>> {
    let (status, output) = capture_command(command, operation, COMMAND_TIMEOUT, max_bytes)?;
    ensure!(status.success(), "{operation} failed ({status})");
    Ok(output)
}

fn operation_marker(operation: Uuid) -> Value {
    json!({"session_bridge": {"operation_id": operation}})
}

fn payload(
    id: &str,
    cwd: &str,
    messages: &[ProjectedMessage],
    title: &str,
    operation: Uuid,
) -> Result<Value> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let operation_key = operation.simple();
    let messages: Vec<_> = messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let id = format!("msg_{operation_key}{index:04x}");
            let time = timestamp + index as u64;
            match message.role {
                Role::User => json!({
                    "id": id, "type": "user", "time": {"created": time},
                    "text": message.text
                }),
                Role::Assistant => json!({
                    "id": id, "type": "assistant", "time": {"created": time, "completed": time},
                    "agent": "build", "model": {"providerID": "imported", "id": "imported"},
                    "content": [{"type": "text", "text": message.text}], "finish": "stop"
                }),
            }
        })
        .collect();
    Ok(json!({
        "info": {
            "id": id, "projectID": "global", "location": {"directory": cwd},
            "title": title, "cost": 0,
            "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
            "time": {"created": timestamp, "updated": timestamp, "idle": timestamp + messages.len() as u64},
            "outcome": "succeeded", "metadata": operation_marker(operation)
        },
        "messages": messages
    }))
}

fn verify(
    result: &Value,
    id: &str,
    cwd: &Path,
    expected: &[ProjectedMessage],
    operation: Uuid,
) -> Result<()> {
    let info = &result["info"];
    let actual_cwd = info["location"]["directory"]
        .as_str()
        .context("OpenCode export omitted the project directory")?;
    ensure!(
        info["id"] == id
            && info["metadata"]["session_bridge"] == operation_marker(operation)["session_bridge"]
            && Path::new(actual_cwd)
                .canonicalize()
                .is_ok_and(|path| path == cwd),
        "OpenCode export returned a different ID, project, or import operation"
    );
    let messages = result["messages"]
        .as_array()
        .context("OpenCode export omitted its messages")?;
    ensure!(
        expected.len() == messages.len(),
        "OpenCode export changed the message count"
    );
    for (actual, wanted) in messages.iter().zip(expected) {
        let text = match wanted.role {
            Role::User => actual["text"].as_str(),
            Role::Assistant => actual["content"]
                .as_array()
                .filter(|content| content.len() == 1 && content[0]["type"] == "text")
                .and_then(|content| content[0]["text"].as_str()),
        };
        ensure!(
            actual["type"] == wanted.role.as_str() && text == Some(wanted.text.as_str()),
            "OpenCode export changed an imported message"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages() -> [ProjectedMessage; 3] {
        [
            ProjectedMessage {
                role: Role::User,
                text: " user λ\n".into(),
            },
            ProjectedMessage {
                role: Role::Assistant,
                text: "assistant\u{2028}text\n".into(),
            },
            ProjectedMessage {
                role: Role::User,
                text: "second turn".into(),
            },
        ]
    }

    #[test]
    fn opencode_payload_is_inert_and_readback_detects_loss() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let cwd = scratch.path().canonicalize()?;
        let operation = Uuid::new_v4();
        let id = format!("ses_{}", operation.simple());
        let expected = messages();
        let title = "OpenCode transfer title λ";
        let mut encoded = payload(&id, cwd.to_str().unwrap(), &expected, title, operation)?;
        assert_eq!(encoded["info"]["title"], title);
        assert_eq!(encoded["messages"][1]["content"][0]["type"], "text");
        assert!(encoded["messages"][1].get("native").is_none());
        verify(&encoded, &id, &cwd, &expected, operation)?;
        assert!(verify(&encoded, &id, &cwd, &expected, Uuid::new_v4()).is_err());
        encoded["messages"][1]["content"][0]["text"] = Value::String("changed".into());
        assert!(verify(&encoded, &id, &cwd, &expected, operation).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "set SESSION_BRIDGE_TEST_OPENCODE to an absolute v2.2.6 client path"]
    fn opencode_native_import_and_cold_export() -> Result<()> {
        let exe = env::var_os("SESSION_BRIDGE_TEST_OPENCODE")
            .map(PathBuf::from)
            .context("missing isolated test client executable")?;
        let scratch = tempfile::tempdir()?;
        let cwd = scratch.path().join("disposable-project");
        fs::create_dir(&cwd)?;
        let db = scratch
            .path()
            .join("custom-store")
            .join("persistent.sqlite");
        let operation = Uuid::new_v4();
        let expected = messages();
        assert_eq!(recover(&exe, &db, &cwd, &expected, operation)?, None);
        assert!(!db.parent().unwrap().exists());
        let id = import(&exe, &db, &cwd, &expected, None, operation)?;
        assert_eq!(
            recover(&exe, &db, &cwd, &expected, operation)?,
            Some(id.clone())
        );
        assert_eq!(id, import(&exe, &db, &cwd, &expected, None, operation)?);
        assert!(session_exists(&db, &id)?);
        let profile = tempfile::tempdir()?;
        let mut list = client_command(&exe, profile.path(), &db);
        list.current_dir(&cwd)
            .args(["session", "list", "--format", "json", "--standalone"]);
        let output = run(&mut list, "List OpenCode project history", 64 * 1024)?;
        let history: Vec<Value> = serde_json::from_slice(&output)?;
        assert!(history.iter().any(|session| session["id"] == id));
        assert_eq!(fs::read_dir(&cwd)?.count(), 0);
        let second = import(&exe, &db, &cwd, &expected, None, Uuid::new_v4())?;
        assert_ne!(second, id);
        assert!(session_exists(&db, &id)?);
        Ok(())
    }
}
