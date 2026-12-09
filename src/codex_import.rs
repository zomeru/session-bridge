use crate::{
    model::{ProjectedMessage, Role},
    storage::private_directory,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const STABLE_CODEX_VERSION: &str = "0.171.0";
const LINUX_CODEX_VERSION: &str = "0.174.0";
const WINDOWS_PACKAGED_CODEX_VERSION: &str = "0.173.0-alpha.4.1";
const MAX_IMPORT_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_MESSAGES: usize = 8192;
const MAX_REPLY_BYTES: u64 = 32 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(20);
const IMPORT_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const OPENING_MARKER: &str =
    "[Session Bridge import marker. The source history starts with an assistant message.]";
const IMPORT_MARKER: &str = "<EXTERNAL SESSION IMPORTED>";
const IMPORT_COMPLETED: &str = "externalAgentConfig/import/completed";

pub fn validate(messages: &[ProjectedMessage]) -> Result<()> {
    let first = messages
        .first()
        .context("there are no transferable messages")?;
    ensure!(
        first.role == Role::User,
        "Codex native import requires a user message before any assistant context. Use --add-opening-marker or --mode handoff."
    );
    ensure!(
        messages.len() <= MAX_MESSAGES
            && messages
                .iter()
                .try_fold(0usize, |total, message| total
                    .checked_add(message.text.len()))
                .is_some_and(|total| total <= MAX_IMPORT_TEXT_BYTES),
        "Codex native import exceeds the verified size limit. Use handoff for this projection."
    );
    for message in messages {
        let text = message.text.trim();
        let wrapped_user_query = message.role == Role::User
            && text
                .strip_prefix("<user_query>")
                .and_then(|inner| inner.strip_suffix("</user_query>"))
                .is_some_and(|inner| !inner.trim().is_empty());
        ensure!(
            !text.is_empty() && !wrapped_user_query,
            "Codex would change an imported message. Use handoff for this projection."
        );
    }
    Ok(())
}

/// Import into an explicitly selected local Codex profile. A caller must serialize
/// attempts sharing an operation and preserve its ID until the outcome is known.
pub fn import(
    exe: &Path,
    home: &Path,
    cwd: &Path,
    messages: &[ProjectedMessage],
    title: Option<&str>,
    operation: Uuid,
) -> Result<String> {
    validate(messages)?;
    let exe = exe.canonicalize().context("Resolve the Codex executable")?;
    let home = codex_home(home)?;
    let cwd = canonical_dir(cwd, "Codex project")?;
    let cwd_text = cwd
        .to_str()
        .context("Codex App Server requires a UTF-8 project path")?;
    let stage = private_stage()?;
    let home_stage = stage
        .path()
        .canonicalize()
        .context("Resolve Codex import staging directory")?;
    let filename = format!("{operation}.jsonl");
    let source_dir = home_stage
        .join(".claude")
        .join("projects")
        .join("session-bridge");
    private_directory(&source_dir).context("Create staging profile")?;
    let source = source_dir.join(&filename);
    let source_text = source
        .to_str()
        .context("Codex App Server requires a UTF-8 staging path")?;
    write_stage(&source, cwd_text, messages, title)?;

    let mut server = AppServer::start(&exe, &home, &stage)?;
    let previous = find_completed(&mut server, &filename)?;
    let create = previous.is_none();
    let id = if let Some(id) = previous {
        id
    } else {
        let detected = server.call(
            "externalAgentConfig/detect",
            json!({"includeHome": true, "migrationSource": "claude-code"}),
        )?;
        let entry = detected["items"]
            .as_array()
            .context("Codex returned no migration choices")?
            .iter()
            .filter(|item| item["itemType"] == "SESSIONS")
            .filter_map(|item| item["details"]["sessions"].as_array())
            .flatten()
            .find(|entry| {
                path_matches(&entry["path"], &source) && path_matches(&entry["cwd"], &cwd)
            })
            .context(
                "Codex did not detect the staged transcript with the requested working directory",
            )?;
        let migration_title = title.map_or_else(|| entry["title"].clone(), Value::from);
        let request = json!({
            "migrationSource": "claude-code",
            "source": "session-bridge",
            "migrationItems": [{
                "itemType": "SESSIONS",
                "description": "Import one Session Bridge transcript",
                "cwd": null,
                "details": {"sessions": [{
                    "path": source_text, "cwd": cwd_text, "title": migration_title
                }]}
            }]
        });
        server.submit_import(request, &source).with_context(|| {
            format!("Codex import outcome could be incomplete for operation {operation}. Check the target profile before retrying.")
        })?
    };
    drop(server);

    let mut cold = AppServer::start(&exe, &home, &stage)?;
    let actual_title = verify_target(&mut cold, &home, &id, &cwd, messages).with_context(|| {
        format!("Codex returned target {id}, but cold native history verification failed")
    })?;
    if create && let Some(title) = title {
        ensure!(
            actual_title.as_deref() == Some(title),
            "Codex did not preserve the imported title for thread {id}"
        );
    }
    Ok(id)
}

/// Reconcile a previously started operation. This only requests import receipts and
/// native history. The app-server may still initialize its local profile state.
pub fn recover(
    exe: &Path,
    home: &Path,
    cwd: &Path,
    messages: &[ProjectedMessage],
    operation: Uuid,
) -> Result<Option<String>> {
    validate(messages)?;
    let exe = exe.canonicalize().context("Resolve the Codex executable")?;
    let home = codex_home(home)?;
    let cwd = canonical_dir(cwd, "Codex project")?;
    let stage = private_stage()?;
    let mut server = AppServer::start(&exe, &home, &stage)?;
    let target = find_completed(&mut server, &format!("{operation}.jsonl"))?;
    if let Some(id) = target.as_deref() {
        verify_target(&mut server, &home, id, &cwd, messages)?;
    }
    Ok(target)
}

fn private_stage() -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("session-bridge-codex-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir()
        .context("Create private Codex staging directory")
}

fn codex_home(path: &Path) -> Result<PathBuf> {
    let home = canonical_dir(path, "Codex home")?;
    match fs::symlink_metadata(home.join("sessions")) {
        Ok(metadata) => ensure!(
            metadata.is_dir(),
            "Codex sessions directory must be a real directory"
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Inspect Codex sessions directory"),
    }
    Ok(home)
}

fn verify_target(
    server: &mut AppServer,
    home: &Path,
    id: &str,
    cwd: &Path,
    messages: &[ProjectedMessage],
) -> Result<Option<String>> {
    let result = server.call("thread/read", json!({"threadId": id, "includeTurns": true}))?;
    verify_readback(&result, id, cwd, messages)?;
    let thread_path = result["thread"]["path"]
        .as_str()
        .context("Codex did not report a persisted transcript")?;
    let sessions_dir = canonical_dir(&home.join("sessions"), "Codex sessions")?;
    let thread_path = Path::new(thread_path)
        .canonicalize()
        .context("Resolve the new Codex transcript")?;
    ensure!(
        sessions_dir.starts_with(home)
            && thread_path.starts_with(&sessions_dir)
            && thread_path.is_file(),
        "Codex returned a transcript outside the selected Codex sessions directory"
    );
    Ok(result["thread"]["name"].as_str().map(str::to_owned))
}

fn canonical_dir(path: &Path, label: &str) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("Resolve {label} directory"))?;
    ensure!(path.is_dir(), "{label} must be a directory");
    Ok(path)
}

fn write_stage(
    path: &Path,
    cwd: &str,
    messages: &[ProjectedMessage],
    title: Option<&str>,
) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).context("Create staged transcript")?;
    let mut out = BufWriter::new(file);
    let timestamp = OffsetDateTime::now_utc().format(&Rfc3339)?;
    for message in messages {
        serde_json::to_writer(
            &mut out,
            &json!({
                "type": message.role.as_str(),
                "cwd": cwd,
                "timestamp": timestamp,
                "message": {"content": message.text}
            }),
        )?;
        writeln!(out)?;
    }
    if let Some(title) = title {
        serde_json::to_writer(
            &mut out,
            &json!({"type": "custom-title", "customTitle": title}),
        )?;
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}

fn path_matches(value: &Value, expected: &Path) -> bool {
    value.as_str().is_some_and(|actual| {
        let path = Path::new(actual);
        path == expected || path.canonicalize().is_ok_and(|p| p == expected)
    })
}

fn operation_target(target: &Value) -> Result<String> {
    let target = target
        .as_str()
        .context("Codex import did not identify a target thread")?;
    let id = Uuid::parse_str(target).context("Codex returned an unsupported target thread ID")?;
    ensure!(
        id.to_string() == target,
        "Codex returned a noncanonical thread ID"
    );
    Ok(target.to_owned())
}

fn find_completed(server: &mut AppServer, filename: &str) -> Result<Option<String>> {
    let history = server.call("externalAgentConfig/import/readHistories", json!({}))?;
    let imports = history["data"]
        .as_array()
        .context("Codex returned an invalid import history")?;
    let mut found = None;
    for entry in imports {
        let successes = entry["successes"]
            .as_array()
            .context("Codex returned invalid import receipts")?;
        for receipt in successes {
            if receipt["itemType"] != "SESSIONS" {
                continue;
            }
            let Some(source) = receipt["source"].as_str() else {
                continue;
            };
            if !Path::new(source).ends_with(
                Path::new(".claude")
                    .join("projects")
                    .join("session-bridge")
                    .join(filename),
            ) {
                continue;
            }
            let id = operation_target(&receipt["target"])?;
            ensure!(
                found.as_ref().is_none_or(|previous| previous == &id),
                "Codex has multiple targets for this import operation"
            );
            found = Some(id);
        }
    }
    Ok(found)
}

fn verify_readback(
    result: &Value,
    id: &str,
    cwd: &Path,
    messages: &[ProjectedMessage],
) -> Result<()> {
    let thread = &result["thread"];
    ensure!(
        thread["id"] == id && path_matches(&thread["cwd"], cwd),
        "Codex returned a different thread or working directory"
    );
    let turns = thread["turns"]
        .as_array()
        .context("Codex did not return native turns")?;
    let mut items = Vec::new();
    for turn in turns {
        ensure!(
            turn["status"] == "completed",
            "Codex returned an unsettled imported turn"
        );
        let turn_items = turn["items"]
            .as_array()
            .context("Codex did not return the turn's native history")?;
        for item in turn_items {
            let (role, text) = match item["type"].as_str() {
                Some("userMessage") => {
                    let blocks = item["content"]
                        .as_array()
                        .context("Codex did not return user message content")?;
                    ensure!(
                        blocks.len() == 1 && blocks[0]["type"] == "text",
                        "Codex returned unexpected user message content"
                    );
                    (Role::User, blocks[0]["text"].as_str())
                }
                Some("agentMessage") => (Role::Assistant, item["text"].as_str()),
                _ => bail!("Codex returned an unexpected native history item"),
            };
            items.push((
                role,
                text.context("Codex returned a native message without text")?,
            ));
        }
    }
    if items.last() == Some(&(Role::Assistant, IMPORT_MARKER)) && items.len() == messages.len() + 1
    {
        items.pop();
    }
    ensure!(
        items.len() == messages.len()
            && items.iter().zip(messages).all(|((role, text), expected)| {
                *role == expected.role && *text == expected.text
            }),
        "The persisted conversation does not match the requested role and text sequence"
    );
    Ok(())
}

struct AppServer {
    child: Child,
    requests: SyncSender<Option<Value>>,
    replies: Receiver<io::Result<Value>>,
    id: u64,
}

impl AppServer {
    fn start(exe: &Path, home: &Path, stage: &TempDir) -> Result<Self> {
        let mut command = Command::new(exe);
        command
            .args([
                "app-server",
                "--listen",
                "stdio://",
                "-c",
                "analytics.enabled=false",
                "-c",
                "feedback.enabled=false",
                "--disable",
                "hooks",
                "--disable",
                "plugins",
            ])
            .env_clear()
            .current_dir(stage.path())
            .env("HOME", stage.path())
            .env("USERPROFILE", stage.path())
            .env("CODEX_HOME", home)
            .env("CODEX_SQLITE_HOME", home)
            .env("XDG_CONFIG_HOME", stage.path().join("config"))
            .env("XDG_DATA_HOME", stage.path().join("data"))
            .env("XDG_CACHE_HOME", stage.path().join("cache"))
            .env("APPDATA", stage.path().join("appdata"))
            .env("LOCALAPPDATA", stage.path().join("localappdata"))
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in ["PATH", "LANG", "SystemRoot", "SystemDrive", "WINDIR"] {
            if let Some(value) = env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command
            .spawn()
            .context("Launch the selected Codex App Server")?;
        let stdin = child
            .stdin
            .take()
            .context("Codex App Server stdin is unavailable")?;
        let stdout = child
            .stdout
            .take()
            .context("Codex App Server stdout is unavailable")?;
        let (requests, outgoing) = mpsc::sync_channel::<Option<Value>>(2);
        let (incoming, replies) = mpsc::sync_channel(2);
        let errors = incoming.clone();
        thread::spawn(move || {
            let mut out = BufWriter::new(stdin);
            while let Ok(Some(request)) = outgoing.recv() {
                let result = serde_json::to_writer(&mut out, &request)
                    .map_err(io::Error::other)
                    .and_then(|()| writeln!(out))
                    .and_then(|()| out.flush());
                if let Err(error) = result {
                    let _ = errors.send(Err(error));
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_reply(&mut reader) {
                    Ok(Some(value)) => {
                        if incoming.send(Ok(value)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = incoming.send(Err(error));
                        break;
                    }
                }
            }
        });
        let mut server = Self {
            child,
            requests,
            replies,
            id: 0,
        };
        let init = server.call("initialize", json!({
            "clientInfo": {"name": "session_bridge", "title": "Session Bridge", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        }))?;
        let version = init["userAgent"]
            .as_str()
            .and_then(|agent| agent.split_whitespace().next())
            .and_then(|agent| agent.rsplit_once('/').map(|(_, version)| version));
        ensure!(
            supported_protocol_version(version, init["platformOs"].as_str()),
            "Codex native import supports Codex {STABLE_CODEX_VERSION}, Codex {LINUX_CODEX_VERSION} on Linux, and Windows packaged Codex {WINDOWS_PACKAGED_CODEX_VERSION}. Use handoff with other versions."
        );
        ensure!(
            path_matches(&init["codexHome"], home),
            "Codex resolved a different home directory"
        );
        server.send(json!({"method": "initialized"}))?;
        Ok(server)
    }

    fn send(&self, value: Value) -> Result<()> {
        self.requests
            .try_send(Some(value))
            .map_err(|_| anyhow!("Codex App Server is not accepting requests"))
    }

    fn receive(&self, deadline: Instant) -> Result<Value> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "Codex App Server timed out");
        self.replies
            .recv_timeout(remaining)
            .context("Codex App Server stopped or timed out")?
            .map_err(|_| anyhow!("Codex App Server returned an unreadable or oversized reply"))
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let (response, _) = self.exchange(method, params, None)?;
        Ok(response)
    }

    fn exchange(
        &mut self,
        method: &str,
        params: Value,
        completion: Option<&str>,
    ) -> Result<(Value, Option<Value>)> {
        self.id += 1;
        let id = self.id;
        self.send(json!({"id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        let mut early = None;
        loop {
            let response = self.receive(deadline)?;
            if response["method"]
                .as_str()
                .is_some_and(|name| Some(name) == completion)
            {
                ensure!(
                    early.is_none(),
                    "Codex sent multiple unexpected completion notifications"
                );
                early = Some(response);
            } else if response["id"].as_u64() == Some(id) && response.get("method").is_none() {
                if let Some(code) = response["error"]["code"].as_i64() {
                    bail!("Codex App Server rejected {method} (code {code})");
                }
                return Ok((
                    response
                        .get("result")
                        .cloned()
                        .context("Codex returned an invalid RPC response")?,
                    early,
                ));
            } else if response.get("id").is_some() && response.get("method").is_some() {
                bail!("Codex App Server requested an action during a session-only operation");
            }
        }
    }

    fn submit_import(&mut self, params: Value, source: &Path) -> Result<String> {
        let (ack, early) =
            self.exchange("externalAgentConfig/import", params, Some(IMPORT_COMPLETED))?;
        let id = ack["importId"]
            .as_str()
            .context("Codex did not return an import ID")?;
        let deadline = Instant::now() + IMPORT_TIMEOUT;
        let mut message = early;
        loop {
            let value = match message.take() {
                Some(value) => value,
                None => self.receive(deadline)?,
            };
            if value["method"] == IMPORT_COMPLETED && value["params"]["importId"] == id {
                let results = value["params"]["itemTypeResults"]
                    .as_array()
                    .context("Codex returned an invalid import completion")?;
                ensure!(
                    results.len() == 1 && results[0]["itemType"] == "SESSIONS",
                    "Codex returned an unexpected migration result"
                );
                let result = &results[0];
                let successes = result["successes"]
                    .as_array()
                    .context("Codex did not return import receipts")?;
                let failures = result["failures"]
                    .as_array()
                    .context("Codex did not return import status")?;
                ensure!(
                    failures.is_empty() && successes.len() == 1,
                    "Codex did not successfully persist exactly one imported session"
                );
                ensure!(
                    successes[0]["itemType"] == "SESSIONS"
                        && path_matches(&successes[0]["source"], source),
                    "Codex imported an unexpected session"
                );
                return operation_target(&successes[0]["target"]);
            }
            if value.get("id").is_some() && value.get("method").is_some() {
                bail!("Codex App Server requested an action during a session-only operation");
            }
        }
    }
}

fn supported_protocol_version(version: Option<&str>, platform: Option<&str>) -> bool {
    version == Some(STABLE_CODEX_VERSION)
        || (platform == Some("linux") && version == Some(LINUX_CODEX_VERSION))
        || (platform == Some("windows") && version == Some(WINDOWS_PACKAGED_CODEX_VERSION))
}

fn read_reply(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut line = Vec::new();
    let len = reader
        .take(MAX_REPLY_BYTES + 1)
        .read_until(b'\n', &mut line)?;
    if len == 0 {
        return Ok(None);
    }
    if len as u64 > MAX_REPLY_BYTES || !line.ends_with(b"\n") {
        return Err(io::Error::other(
            "Codex reply exceeded its frame limit or was incomplete",
        ));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(io::Error::other)
}

impl Drop for AppServer {
    fn drop(&mut self) {
        // EOF lets the app-server flush and exit. Bound this wait before terminating
        // only the process we own. No agent daemons or desktop clients are touched.
        let _ = self.requests.try_send(None);
        let grace = Instant::now() + Duration::from_secs(2);
        while Instant::now() < grace {
            if self.child.try_wait().is_ok_and(|status| status.is_some()) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: Role, text: &str) -> ProjectedMessage {
        ProjectedMessage {
            role,
            text: text.to_owned(),
        }
    }

    #[test]
    fn rejects_codex_projection_changes() {
        assert!(validate(&[message(Role::Assistant, "leading summary")]).is_err());
        assert!(validate(&[message(Role::User, " \n")]).is_err());
        assert!(validate(&[message(Role::User, "<user_query>wrapped</user_query>")]).is_err());
        assert!(validate(&[message(Role::User, "  résumé 甲\n")]).is_ok());
    }

    #[test]
    fn rejects_cold_readback_with_changed_roles_or_extra_items() {
        let cwd = Path::new("project");
        let source = [
            message(Role::User, "prompt"),
            message(Role::Assistant, "answer"),
        ];
        let mut value = json!({
            "thread": {"id": "target", "cwd": cwd, "turns": [{
                "status": "completed",
                "items": [
                    {"type": "userMessage", "content": [{"type": "text", "text": "prompt"}]},
                    {"type": "agentMessage", "text": "answer"},
                    {"type": "agentMessage", "text": IMPORT_MARKER}
                ]
            }]}
        });
        assert!(verify_readback(&value, "target", cwd, &source).is_ok());
        assert!(verify_readback(&value, "other", cwd, &source).is_err());
        value["thread"]["turns"][0]["items"][1]["type"] = json!("commandExecution");
        assert!(verify_readback(&value, "target", cwd, &source).is_err());
    }

    #[test]
    fn protocol_version_gate_recognizes_verified_clients() {
        assert!(supported_protocol_version(Some("0.171.0"), Some("linux")));
        assert!(supported_protocol_version(Some("0.174.0"), Some("linux")));
        assert!(!supported_protocol_version(
            Some("0.174.0"),
            Some("windows")
        ));
        assert!(supported_protocol_version(
            Some("0.173.0-alpha.4.1"),
            Some("windows")
        ));
        assert!(!supported_protocol_version(
            Some("0.173.0-alpha.4.1"),
            Some("linux")
        ));
        assert!(!supported_protocol_version(
            Some("0.173.0"),
            Some("windows")
        ));
    }

    #[test]
    fn read_reply_rejects_trailing_partial_frame() {
        let mut partial = BufReader::new(&b"{\"partial\": true}"[..]);
        assert!(read_reply(&mut partial).is_err());
        let mut complete = BufReader::new(&b"{\"complete\": true}\n"[..]);
        assert_eq!(
            read_reply(&mut complete).unwrap(),
            Some(json!({"complete": true}))
        );
    }

    #[test]
    #[ignore = "requires a supported Codex executable and uses a disposable destination"]
    fn codex_native_import_persists_and_reconciles_disposable_session() {
        let exe =
            env::var_os("SESSION_BRIDGE_TEST_CODEX").expect("set path to the Codex executable");
        let scope = tempfile::tempdir().unwrap();
        let home = scope.path().join("codex");
        let cwd = scope.path().join("unicode workspace 甲");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&cwd).unwrap();
        let source = [
            message(Role::User, "  first prompt résumé 甲\n"),
            message(Role::Assistant, "first response 乙"),
            message(Role::Assistant, "additional observation 丙"),
            message(Role::User, "continued"),
        ];
        let operation = Uuid::new_v4();
        let exe = Path::new(&exe);
        let title = Some("Original conversation title 甲");
        let created = import(exe, &home, &cwd, &source, title, operation).unwrap();
        let recovered = recover(exe, &home, &cwd, &source, operation).unwrap();
        assert_eq!(Some(created.clone()), recovered);
        let absent = recover(exe, &home, &cwd, &source, Uuid::new_v4()).unwrap();
        assert_eq!(None, absent);
        let reconciled = import(exe, &home, &cwd, &source, title, operation).unwrap();
        assert_eq!(created, reconciled);
        assert!(import(exe, &home, &cwd, &source[..2], title, operation).is_err());
        let stage = private_stage().unwrap();
        let mut server = AppServer::start(exe, &home.canonicalize().unwrap(), &stage).unwrap();
        let listing = server.call("thread/list", json!({"limit": 10})).unwrap();
        assert!(
            listing["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|thread| { thread["id"] == created && thread["name"].as_str() == title })
        );
        assert_eq!(cwd.read_dir().unwrap().count(), 0);
    }
}
