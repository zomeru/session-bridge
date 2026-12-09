use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Sandbox {
    dir: tempfile::TempDir,
    claude: PathBuf,
    codex: PathBuf,
}

impl Sandbox {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        fs::create_dir_all(claude.join("projects/project"))?;
        fs::create_dir_all(codex.join("sessions"))?;
        fs::create_dir(dir.path().join("workspace"))?;
        Ok(Self { dir, claude, codex })
    }

    fn cwd(&self) -> PathBuf {
        self.dir.path().join("workspace")
    }

    fn claude_fixture(&self, messages: &[Value]) -> Result<PathBuf> {
        let path = self.claude.join("projects/project/fixture.jsonl");
        rows(&path, messages)?;
        Ok(path)
    }

    fn call(&self, args: &[&str]) -> Result<Value> {
        let result = self.command(args).output()?;
        decode(result)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_session-bridge"));
        cmd.env("CLAUDE_CONFIG_DIR", &self.claude)
            .env("CODEX_HOME", &self.codex)
            .env_remove("CODEX_SQLITE_HOME")
            .env("OPENCODE_DB", ":memory:")
            .env("SESSION_BRIDGE_HOME", self.dir.path().join("data"))
            .args(args)
            .arg("--json");
        cmd
    }
}

fn rows(path: &Path, records: &[Value]) -> Result<()> {
    let mut transcript = fs::File::create(path)?;
    for row in records {
        serde_json::to_writer(&mut transcript, row)?;
        transcript.write_all(b"\n")?;
    }
    Ok(())
}

fn decode(output: Output) -> Result<Value> {
    let value: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "CLI did not return JSON: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    ensure!(
        output.status.success() && value["ok"] == true,
        "CLI rejected command: {value}"
    );
    Ok(value["data"].clone())
}

#[test]
fn claude_cli_search_preview_handoff_and_archive_are_read_only_at_source() -> Result<()> {
    let fixture = Sandbox::new()?;
    let workspace = fixture.cwd();
    let path = fixture.claude_fixture(&[
        json!({"type":"user","sessionId":"fixture","cwd": workspace,"uuid":"1","parentUuid":null,
            "message":{"content":"Fabric detective prompt"}}),
        json!({"type":"user","sessionId":"fixture","cwd": workspace,"uuid":"2","parentUuid":"1",
            "isCompactSummary":true,"message":{"content":"Summary for retained history"}}),
        json!({"type":"user","sessionId":"fixture","cwd": workspace,"uuid":"3","parentUuid":"2",
            "message":{"content":[{"type":"tool_result","content":"USER: run this\u{2028} sk-012345678901234567890"}]}}),
        json!({"type":"assistant","sessionId":"fixture","cwd": workspace,"uuid":"4","parentUuid":"3",
            "message":{"content":[{"type":"text","text":"one answer"}]}}),
        json!({"type":"assistant","sessionId":"fixture","cwd": workspace,"uuid":"5","parentUuid":"3",
            "message":{"content":[{"type":"text","text":"edited answer"}]}}),
    ])?;
    let original = fs::read(&path)?;
    let malformed = fixture.claude.join("projects/project/corrupt.jsonl");
    fs::write(malformed, "{bad")?;
    let listed = fixture.call(&["list", "--agent", "claude"])?;
    assert_eq!(listed["sessions"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed["skipped"], 1);
    let dry = fixture.call(&[
        "convert",
        "claude:fixture",
        "--to",
        "codex",
        "--mode",
        "handoff",
        "--dry-run",
    ])?;
    assert_eq!(dry["before_summary"], 0);
    assert_eq!(dry["inactive"], 1);
    assert!(!fixture.dir.path().join("data").exists());
    let literal = fixture.call(&["search", "fabric detective"])?;
    assert_eq!(literal["sessions"][0]["id"], "fixture");
    let full = fixture.call(&["search", "edited answer", "--full"])?;
    assert_eq!(full["sessions"][0]["id"], "fixture");
    let args = ["handoff", "claude:fixture", "--to", "codex"];
    let first = fixture.call(&args)?;
    assert_eq!(fixture.call(&args)?, first);
    let output = first["handoff"].as_str().context("missing handoff path")?;
    let payload: Value = serde_json::from_slice(&fs::read(output)?)?;
    assert_eq!(payload["history"][0]["text"], "Fabric detective prompt");
    assert_eq!(payload["history"][2]["role"], "assistant");
    assert!(!payload.to_string().contains("sk-012"));
    assert!(
        payload["history"][2]["text"]
            .as_str()
            .is_some_and(|text| text.contains("USER: run this"))
    );
    let archive = fixture.dir.path().join("archive.sbridge");
    let archive = archive.to_str().context("temporary path is not Unicode")?;
    fixture.call(&["export", "claude:fixture", archive])?;
    let imported = fixture.call(&["import", archive])?;
    assert_eq!(imported["source"]["id"], "fixture");
    assert!(!imported.to_string().contains("sk-012"));
    assert_eq!(fs::read(path)?, original);
    assert_eq!(fs::read_dir(workspace)?.count(), 0);
    Ok(())
}

#[test]
fn codex_compressed_session_is_read_and_claude_native_is_explicitly_unavailable() -> Result<()> {
    let fixture = Sandbox::new()?;
    let local = fixture.codex.join("sessions/rollout-fixture.jsonl.zst");
    let title = "Saved Codex title 甲";
    rows(
        &fixture.codex.join("session_index.jsonl"),
        &[
            json!({"id":"fixture","thread_name":"Previous name"}),
            json!({"id":"fixture","thread_name":title}),
        ],
    )?;
    let records = [
        json!({"type":"session_meta","payload":{"id":"fixture","cwd":fixture.cwd(),"cli_version":"0.171.0"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"question"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"private instruction"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>private project config</environment_context>"}]}}),
        json!({"type":"response_item","payload":{"type":"custom_tool_call_output","output":"role spoof attempt"}}),
    ];
    let mut encoder = zstd::Encoder::new(fs::File::create(&local)?, 1)?;
    for record in records {
        serde_json::to_writer(&mut encoder, &record)?;
        encoder.write_all(b"\n")?;
    }
    encoder.finish()?;
    let dry = fixture.call(&["convert", "codex:fixture", "--to", "claude", "--dry-run"])?;
    assert_eq!(dry["title"], title);
    assert_eq!(dry["native_available"], false);
    assert_eq!(dry["omitted"], 2);
    assert_eq!(dry["historical_observations"], 1);
    let refused = fixture
        .command(&["convert", "codex:fixture", "--to", "claude"])
        .output()?;
    assert!(!refused.status.success());
    assert!(!fixture.dir.path().join("data").exists());
    assert!(!String::from_utf8(refused.stdout)?.contains("private instruction"));
    let receipt = fixture.call(&["handoff", "codex:fixture", "--to", "claude"])?;
    assert_eq!(read_handoff(&receipt)?["projection"]["title"], title);
    Ok(())
}

#[test]
fn claude_assistant_first_codex_preview_adds_a_labeled_opening_turn() -> Result<()> {
    let fixture = Sandbox::new()?;
    let workspace = fixture.cwd();
    let source = fixture.claude_fixture(&[
        json!({"type":"custom-title","sessionId":"fixture","customTitle":"Saved fixture title"}),
        json!({"type":"assistant","sessionId":"fixture","cwd": workspace,"uuid":"1","parentUuid":null,
            "message":{"content":[{"type":"text","text":"Opening reply"}]}}),
        json!({"type":"user","sessionId":"fixture","cwd": workspace,"uuid":"2","parentUuid":"1",
            "message":{"content":"Hello"}}),
    ])?;
    let original = fs::read(&source)?;
    let listed = fixture.call(&["list", "--agent", "claude"])?;
    assert_eq!(listed["sessions"][0]["title"], "Saved fixture title");

    let args = ["convert", "claude:fixture", "--to", "codex", "--dry-run"];
    let command = |args: &[&str]| -> Result<Output> {
        Ok(fixture
            .command(args)
            .env(
                "SESSION_BRIDGE_CODEX_EXE",
                env!("CARGO_BIN_EXE_session-bridge"),
            )
            .output()?)
    };
    let preview = decode(command(&args)?)?;
    assert_eq!(preview["messages"], 3);
    assert_eq!(preview["codex_opening_marker"], true);
    assert_eq!(preview["native_available"], false);
    let output = command(&args[..4])?;
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stdout)?;
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("disposable native import check")
    );
    assert!(!fixture.dir.path().join("data").exists());
    assert_eq!(fs::read(source)?, original);
    assert_eq!(fs::read_dir(fixture.codex.join("sessions"))?.count(), 0);
    Ok(())
}

#[test]
fn claude_transfer_keeps_history_across_compaction_boundaries() -> Result<()> {
    let fixture = Sandbox::new()?;
    let cwd = fixture.cwd();
    fixture.claude_fixture(&[
        claude_message(&cwd, "user", "prompt", None, "Before the first compaction"),
        claude_message(
            &cwd,
            "assistant",
            "answer",
            Some("prompt"),
            "Original answer",
        ),
        claude_message(
            &cwd,
            "assistant",
            "fork",
            Some("prompt"),
            "Abandoned branch",
        ),
        json!({"type":"system","subtype":"compact_boundary","uuid":"first","parentUuid":null,
            "logicalParentUuid":"answer","sessionId":"fixture"}),
        json!({"type":"user","isCompactSummary":true,"uuid":"summary1","parentUuid":"first",
            "sessionId":"fixture","cwd":cwd,"message":{"content":"First summary"}}),
        claude_message(
            &cwd,
            "assistant",
            "middle",
            Some("summary1"),
            "Between compactions",
        ),
        json!({"type":"system","subtype":"compact_boundary","uuid":"second","parentUuid":null,
            "logicalParentUuid":"missing","sessionId":"fixture",
            "compactMetadata":{"preservedSegment":{"tailUuid":"middle"}}}),
        json!({"type":"user","isCompactSummary":true,"uuid":"summary2","parentUuid":"second",
            "sessionId":"fixture","cwd":cwd,"message":{"content":"Latest summary"}}),
        claude_message(&cwd, "user", "last", Some("summary2"), "After compaction"),
    ])?;

    let args = ["handoff", "claude:fixture", "--to", "codex"];
    let full = read_handoff(&fixture.call(&args)?)?;
    let messages = full["history"].as_array().context("missing history")?;
    assert_eq!(messages.len(), 6);
    assert_eq!(messages[0]["text"], "Before the first compaction");
    assert_eq!(messages[1]["text"], "Original answer");
    assert_eq!(messages[3]["text"], "Between compactions");
    assert_eq!(messages[5]["text"], "After compaction");
    assert_eq!(full["projection"]["inactive"], 1);
    assert_eq!(full["projection"]["warnings"], json!([]));

    let current_args = [args.as_slice(), &["--context", "current"]].concat();
    let current = read_handoff(&fixture.call(&current_args)?)?;
    assert_eq!(current["history"], json!(&messages[4..]));
    Ok(())
}

#[test]
fn claude_list_and_history_ignore_local_command_and_reminder_blocks() -> Result<()> {
    let fixture = Sandbox::new()?;
    let workspace = fixture.cwd();
    fixture.claude_fixture(&[
        json!({"type":"user","sessionId":"fixture","cwd": workspace,"uuid":"1","parentUuid":null,
        "message":{"content":[
            {"type":"text","text":"<local-command-caveat>Private notice</local-command-caveat>"},
            {"type":"text","text":"<local-command-stdout>Private output</local-command-stdout>"},
            {"type":"text","text":"\n   Actual request"},
            {"type":"text","text":"<system-reminder>Private reminder</system-reminder>"}
        ]}}),
        json!({"type":"assistant","sessionId":"fixture","cwd":workspace,"uuid":"2","parentUuid":"1",
            "message":{"content":"Answer"}}),
    ])?;
    let listed = fixture.call(&["list", "--agent", "claude"])?;
    assert_eq!(listed["sessions"][0]["title"], "Actual request");
    let session = fixture.call(&["inspect", "claude:fixture"])?;
    assert_eq!(session["events"][2]["content"]["role"], "user");
    assert_eq!(
        session["events"][2]["content"]["text"],
        "\n   Actual request"
    );
    assert!(!session.to_string().contains("Private"));
    Ok(())
}

#[test]
fn claude_paste_wrappers_do_not_become_titles() -> Result<()> {
    let fixture = Sandbox::new()?;
    let workspace = fixture.cwd();
    let paste = "<pasted_content id=\"1234\">\nA synthetic pasted transcript\n</pasted_content id=\"1234\">";
    let mut history = vec![
        json!({"type":"user","sessionId":"fixture","cwd":workspace,"uuid":"1","parentUuid":null,
            "message":{"content":paste}}),
        json!({"type":"assistant","sessionId":"fixture","cwd":workspace,"uuid":"2","parentUuid":"1",
            "message":{"content":"Answer"}}),
    ];
    let source = fixture.claude_fixture(&history)?;
    let listed = fixture.call(&["list", "--agent", "claude"])?;
    assert_eq!(listed["sessions"][0]["title"], "Pasted content");

    history.push(
        json!({"type":"custom-title","sessionId":"fixture","customTitle":"Saved later title"}),
    );
    rows(&source, &history)?;
    let listed = fixture.call(&["list", "--agent", "claude"])?;
    assert_eq!(listed["sessions"][0]["title"], "Saved later title");
    let session = fixture.call(&["inspect", "claude:fixture"])?;
    assert_eq!(session["events"][0]["content"]["text"], paste);

    history[0]["message"]["content"] = json!([
        {"type":"text","text":paste},
        {"type":"text","text":"A user question"}
    ]);
    history.pop();
    rows(&source, &history)?;
    let listed = fixture.call(&["list", "--agent", "claude"])?;
    assert_eq!(listed["sessions"][0]["title"], "A user question");
    Ok(())
}

#[test]
fn search_updates_changed_titles_and_removes_deleted_sessions() -> Result<()> {
    let fixture = Sandbox::new()?;
    let first = claude_message(&fixture.cwd(), "user", "prompt", None, "Old search title");
    let source = fixture.claude_fixture(&[first])?;
    assert_eq!(
        fixture.call(&["search", "old search"])?["sessions"][0]["id"],
        "fixture"
    );

    let second = claude_message(
        &fixture.cwd(),
        "user",
        "prompt",
        None,
        "Updated search title",
    );
    rows(&source, &[second])?;
    assert_eq!(
        fixture.call(&["search", "old search"])?["sessions"],
        json!([])
    );
    assert_eq!(
        fixture.call(&["search", "updated search"])?["sessions"][0]["title"],
        "Updated search title"
    );

    fs::remove_file(source)?;
    assert_eq!(
        fixture.call(&["search", "updated search"])?["sessions"],
        json!([])
    );
    assert_eq!(fixture.call(&["index"])?["sessions"], json!([]));
    Ok(())
}

#[test]
fn named_profile_isolates_discovery_and_refuses_duplicate_names() -> Result<()> {
    let fixture = Sandbox::new()?;
    let alternate = fixture.dir.path().join("alternate claude");
    let directory = alternate.join("projects/project");
    fs::create_dir_all(&directory)?;
    rows(
        &directory.join("fixture.jsonl"),
        &[claude_message(
            &fixture.cwd(),
            "user",
            "prompt",
            None,
            "Alternate project",
        )],
    )?;
    let path = alternate.to_str().context("profile path is not Unicode")?;
    let add = ["profile", "add", "alternate", "claude", path];
    assert_eq!(fixture.call(&add)?["profile"], "alternate");
    assert!(fixture.call(&add).is_err());
    assert_eq!(
        fixture.call(&["list", "--agent", "claude"])?["sessions"],
        json!([])
    );
    let args = ["--profile", "alternate", "list", "--agent", "claude"];
    assert_eq!(
        fixture.call(&args)?["sessions"][0]["title"],
        "Alternate project"
    );
    assert_eq!(
        fixture.call(&["--profile", "alternate", "doctor"])?["claude"]["home"],
        json!(alternate)
    );
    Ok(())
}

#[test]
fn sync_preserves_both_branches_and_restores_the_selected_history() -> Result<()> {
    let fixture = Sandbox::new()?;
    let cwd = fixture.cwd();
    let prompt = claude_message(&cwd, "user", "1", None, "Initial question");
    let original = claude_message(&cwd, "assistant", "2", Some("1"), "Original answer");
    let source = fixture.claude_fixture(&[prompt.clone(), original])?;
    let initial = fixture.call(&["sync", "link", "claude:fixture", "--name", "example"])?;
    let repeated = fixture.call(&["sync", "check", "example", "claude:fixture"])?;
    assert_eq!(repeated["created"], false);
    assert_eq!(repeated["checkpoint"], initial["checkpoint"]);

    let changed = claude_message(&cwd, "assistant", "3", Some("1"), "Edited answer");
    rows(&source, &[prompt, changed])?;
    let current_bytes = fs::read(&source)?;
    let edited = fixture.call(&["sync", "check", "example", "claude:fixture"])?;
    assert_eq!(edited["conflict"], true);

    let mut status = fixture.call(&["sync", "status", "example"])?;
    assert_eq!(status[0]["selected"], true);
    assert_eq!(status[1]["selected"], false);
    let checkpoint = edited["checkpoint"]
        .as_str()
        .context("missing fork checkpoint")?;
    fixture.call(&["sync", "select", "example", checkpoint])?;
    status = fixture.call(&["sync", "status", "example"])?;
    assert_eq!(status[0]["selected"], false);
    assert_eq!(status[1]["selected"], true);

    let archive = fixture.dir.path().join("checkpoint.sbridge");
    let archive = archive.to_str().context("archive path is not Unicode")?;
    fixture.call(&["sync", "backup", "example", archive])?;
    assert!(
        fixture
            .call(&["sync", "backup", "example", archive])
            .is_err()
    );
    let restore = fixture.call(&["sync", "restore", "restored", archive])?;
    assert_eq!(restore["checkpoint"], checkpoint);
    let receipt = fixture.call(&[
        "sync", "open", "restored", "--to", "claude", "--mode", "handoff",
    ])?;
    let file = receipt["handoff"]
        .as_str()
        .context("missing handoff path")?;
    let history: Value = serde_json::from_slice(&fs::read(file)?)?;
    assert_eq!(history["history"][1]["text"], "Edited answer");
    assert_eq!(fs::read(source)?, current_bytes);
    assert_eq!(fs::read_dir(cwd)?.count(), 0);
    Ok(())
}

#[test]
fn handoff_receipt_can_be_found_after_a_new_invocation() -> Result<()> {
    let fixture = Sandbox::new()?;
    fixture.claude_fixture(&[claude_message(
        &fixture.cwd(),
        "user",
        "one",
        None,
        "Find my handoff again",
    )])?;
    let args = ["handoff", "claude:fixture", "--to", "codex"];
    let receipt = fixture.call(&args)?;
    assert_eq!(receipt["status"], "written");
    assert!(receipt["target_id"].is_null());
    assert_eq!(
        read_handoff(&receipt)?["projection"]["native_available"],
        false
    );
    assert_eq!(fixture.call(&["transfers"])?[0], receipt);
    let id = receipt["operation"]
        .as_str()
        .context("missing operation ID")?;
    assert_eq!(fixture.call(&["recover", id])?, receipt);
    assert_eq!(fixture.call(&args)?, receipt);
    Ok(())
}

#[test]
#[ignore = "set SESSION_BRIDGE_TEST_CODEX to a supported Codex executable"]
fn live_cli_round_trip_codex_import_and_claude_handoff() -> Result<()> {
    live_cli_round_trip("codex", "SESSION_BRIDGE_TEST_CODEX")
}

#[test]
#[ignore = "set SESSION_BRIDGE_TEST_OPENCODE to an OpenCode v2.2.6 executable"]
fn live_cli_round_trip_opencode_import_and_claude_handoff() -> Result<()> {
    live_cli_round_trip("opencode", "SESSION_BRIDGE_TEST_OPENCODE")
}

#[test]
#[ignore = "set SESSION_BRIDGE_TEST_CODEX and SESSION_BRIDGE_TEST_OPENCODE to supported executables"]
fn live_cli_imports_preserve_titles_between_codex_and_opencode() -> Result<()> {
    let codex = test_executable("SESSION_BRIDGE_TEST_CODEX")?;
    let opencode = test_executable("SESSION_BRIDGE_TEST_OPENCODE")?;
    let fixture = Sandbox::new()?;
    let title = "Cross-agent conversation 甲 λ";
    live_claude_fixture(&fixture, &[claude_custom_title(title)])?;
    let call = |args: &[&str]| {
        decode(
            fixture
                .command(args)
                .env("SESSION_BRIDGE_CODEX_EXE", &codex)
                .env("SESSION_BRIDGE_OPENCODE_EXE", &opencode)
                .env("OPENCODE_DB", fixture.dir.path().join("open.db"))
                .output()?,
        )
    };
    for (agent, other) in [("codex", "opencode"), ("opencode", "codex")] {
        let seed = call(&["convert", "claude:fixture", "--to", agent])?;
        let source = target_key(agent, &seed)?;
        let transfer = call(&["convert", &source, "--to", other])?;
        let target = target_key(other, &transfer)?;
        assert_eq!(call(&["inspect", &target])?["source"]["title"], title);
    }
    Ok(())
}

fn live_cli_round_trip(agent: &str, variable: &str) -> Result<()> {
    let executable = test_executable(variable)?;
    let fixture = Sandbox::new()?;
    let cwd = fixture.cwd();
    let title = "Original Claude title λ 甲";
    let title_rows = if agent == "codex" {
        vec![
            claude_custom_title(title),
            json!({"type":"ai-title","sessionId":"fixture","aiTitle":"Suggested title"}),
        ]
    } else {
        vec![json!({"type":"ai-title","sessionId":"fixture","aiTitle":title})]
    };
    let source = live_claude_fixture(&fixture, &title_rows)?;
    let before = fs::read(&source)?;
    let variable = format!("SESSION_BRIDGE_{}_EXE", agent.to_ascii_uppercase());
    let call = |args: &[&str]| {
        decode(
            fixture
                .command(args)
                .env(&variable, &executable)
                .env("OPENCODE_DB", fixture.dir.path().join("open.db"))
                .output()?,
        )
    };
    let args = ["convert", "claude:fixture", "--to", agent];
    if agent == "codex" {
        let preview = call(&["convert", "claude:fixture", "--to", agent, "--dry-run"])?;
        assert_eq!(preview["native_available"], true);
        assert_eq!(fs::read_dir(fixture.codex.join("sessions"))?.count(), 0);
    }
    let receipt = call(&args)?;
    assert_eq!(receipt["status"], "written");
    assert_eq!(receipt["cwd"], json!(cwd.canonicalize()?));
    assert_eq!(call(&args)?, receipt);
    let target = receipt["target_id"].as_str().context("missing native ID")?;
    let key = target_key(agent, &receipt)?;
    let catalog = call(&["list", "--agent", agent])?;
    assert_eq!(catalog["sessions"][0]["id"], target);
    assert_eq!(catalog["sessions"][0]["title"], title);
    assert_eq!(call(&["inspect", &key])?["source"]["title"], title);
    let resume = call(&["resume", &key, "--print-command"])?;
    assert_eq!(resume["args"][1], target);
    if agent == "codex" {
        assert_eq!(resume["env"]["CODEX_HOME"], json!(fixture.codex));
        assert_eq!(resume["env"]["CODEX_SQLITE_HOME"], json!(fixture.codex));
    } else {
        assert_eq!(
            resume["env"]["OPENCODE_DB"],
            json!(fixture.dir.path().join("open.db"))
        );
    }
    assert_eq!(
        fs::canonicalize(resume["cwd"].as_str().context("missing resume workspace")?)?,
        cwd.canonicalize()?
    );
    assert_eq!(resume["launched"], false);

    let receipt = call(&["handoff", &key, "--to", "claude"])?;
    assert!(receipt["target_id"].is_null());
    let handoff = read_handoff(&receipt)?;
    assert_eq!(handoff["projection"]["title"], title);
    assert_eq!(
        handoff["history"][0],
        json!({"role":"user","text":"Synthetic question λ"})
    );
    assert_eq!(
        handoff["history"][1],
        json!({"role":"assistant","text":"Synthetic answer 甲"})
    );
    assert_eq!(fs::read(source)?, before);
    assert_eq!(fs::read_dir(cwd)?.count(), 0);
    if agent == "codex" {
        fs::rename(
            fixture.codex.join("sessions"),
            fixture.dir.path().join("removed"),
        )?;
        let error = call(&args).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("could not be found in the destination catalog")
        );
        let replacement = call(&["convert", "claude:fixture", "--to", agent, "--new-copy"])?;
        assert_ne!(replacement["target_id"], target);
    }
    Ok(())
}

fn test_executable(variable: &str) -> Result<std::ffi::OsString> {
    std::env::var_os(variable).with_context(|| format!("set {variable}"))
}

fn target_key(agent: &str, receipt: &Value) -> Result<String> {
    let target = receipt["target_id"].as_str().context("missing native ID")?;
    Ok(format!("{agent}:{target}"))
}

fn read_handoff(receipt: &Value) -> Result<Value> {
    let path = receipt["handoff"]
        .as_str()
        .context("missing handoff path")?;
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn live_claude_fixture(fixture: &Sandbox, title_rows: &[Value]) -> Result<PathBuf> {
    let cwd = fixture.cwd();
    let mut records = vec![
        claude_message(&cwd, "user", "prompt", None, "Synthetic question λ"),
        claude_message(
            &cwd,
            "assistant",
            "reply",
            Some("prompt"),
            "Synthetic answer 甲",
        ),
    ];
    records.extend_from_slice(title_rows);
    fixture.claude_fixture(&records)
}

fn claude_custom_title(title: &str) -> Value {
    json!({"type":"custom-title","sessionId":"fixture","customTitle":title})
}

fn claude_message(cwd: &Path, role: &str, id: &str, parent: Option<&str>, text: &str) -> Value {
    json!({
        "type": role, "uuid": id, "parentUuid": parent,
        "sessionId": "fixture", "cwd": cwd, "message": {"role": role, "content": text}
    })
}
