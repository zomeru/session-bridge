use anyhow::{Context, Result, bail, ensure};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};
use uuid::Uuid;
use zomeru_session_bridge::{
    index::Index,
    model::{Agent, Content, Context as History, Session, SessionRef},
    platform::{self, Roots},
    reader::{self, Located, Scan},
    storage,
    sync::Sync,
    transfer::{self, Mode},
};

#[derive(Parser)]
#[command(
    name = "session-bridge",
    version,
    about = "Find, transfer, and preserve local coding sessions"
)]
struct Cli {
    /// Print a versioned JSON response.
    #[arg(long, global = true)]
    json: bool,
    /// Use an alternate private bridge data directory.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Use a named store registered with profile add.
    #[arg(long, global = true)]
    profile: Option<String>,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// List session metadata.
    List {
        #[arg(long)]
        agent: Option<Agent>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        archived: bool,
        #[arg(long)]
        include_children: bool,
    },
    /// Search session metadata, or include transcript text with --full.
    Search {
        query: String,
        #[arg(long)]
        full: bool,
    },
    /// Show normalized history without invoking the agent.
    #[command(alias = "show")]
    Inspect { session: String },
    /// Preview or create a fresh target session.
    Convert {
        session: String,
        #[command(flatten)]
        options: ConvertOptions,
    },
    /// Export a private context file for use in a new session.
    Handoff {
        session: String,
        #[arg(long)]
        to: Agent,
        #[arg(long, default_value = "current")]
        context: History,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Start the local CLI and resume the selected ID.
    Resume {
        session: String,
        #[arg(long)]
        print_command: bool,
    },
    /// Create a private portable archive.
    Export { session: String, output: PathBuf },
    /// Read a portable archive, with optional transfer to another client.
    Import {
        archive: PathBuf,
        #[arg(long)]
        to: Option<Agent>,
        #[arg(long, value_enum, default_value_t = TransferMode::Native)]
        mode: TransferMode,
        #[arg(long, default_value = "current")]
        context: History,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, requires = "to")]
        new_copy: bool,
        #[arg(long, requires = "to", hide = true)]
        add_opening_marker: bool,
    },
    /// List transfer receipts.
    Transfers,
    /// Inspect an interrupted operation without repeating writes.
    Recover { operation: Uuid },
    /// Build or refresh the local metadata index.
    Index,
    /// Store and restore explicit conversation checkpoints.
    Sync {
        #[command(subcommand)]
        action: SyncAction,
    },
    /// Locate platform stores and CLI executables.
    Doctor,
    /// Manage custom agent store profiles.
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Check WSL distributions and map workspace paths.
    Wsl {
        #[command(subcommand)]
        action: WslAction,
    },
    /// Generate shell completions.
    Completion { shell: clap_complete::Shell },
    /// Choose a session from the local catalog.
    Pick {
        #[arg(long)]
        query: Option<String>,
    },
}

#[derive(clap::Args)]
struct ConvertOptions {
    #[arg(long)]
    to: Agent,
    #[arg(long, value_enum, default_value_t = TransferMode::Native)]
    mode: TransferMode,
    #[arg(long, default_value = "current")]
    context: History,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    new_copy: bool,
    #[arg(long, hide = true)]
    add_opening_marker: bool,
    #[arg(long, conflicts_with_all = ["dry_run"])]
    resume: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum TransferMode {
    Native,
    Handoff,
}

impl From<TransferMode> for Mode {
    fn from(mode: TransferMode) -> Self {
        match mode {
            TransferMode::Native => Mode::Native,
            TransferMode::Handoff => Mode::Handoff,
        }
    }
}

#[derive(Subcommand)]
enum SyncAction {
    /// Create the link and store an initial checkpoint.
    Link {
        session: String,
        #[arg(long)]
        name: String,
    },
    /// Capture another revision of a linked conversation.
    Check { name: String, session: String },
    /// List all links.
    List,
    /// List all checkpoints for a link.
    Status { name: String },
    /// Select a checkpoint while preserving the other branches.
    Select { name: String, checkpoint: String },
    /// Project the selected checkpoint into a fresh session or handoff.
    Open {
        name: String,
        #[command(flatten)]
        options: ConvertOptions,
    },
    /// Save a backup of the selected or requested checkpoint.
    #[command(alias = "export")]
    Backup {
        name: String,
        output: PathBuf,
        #[arg(long)]
        checkpoint: Option<String>,
    },
    /// Restore a checkpoint from an archive.
    Restore { name: String, archive: PathBuf },
}

#[derive(Subcommand)]
enum ProfileAction {
    List,
    Add {
        name: String,
        agent: Agent,
        path: PathBuf,
    },
}

#[derive(Subcommand)]
enum WslAction {
    Status,
    Identity {
        distribution: String,
    },
    Inventory {
        distribution: String,
        #[arg(long)]
        companion: Option<PathBuf>,
        #[arg(long)]
        doctor: bool,
    },
    Path {
        path: PathBuf,
        #[arg(long)]
        distro: Option<String>,
        #[arg(long)]
        to_windows: bool,
    },
}

#[derive(Deserialize, Serialize)]
struct Profile {
    name: String,
    agent: Agent,
    path: PathBuf,
}

#[derive(Serialize)]
struct Listing {
    sessions: Vec<SessionRef>,
    skipped: usize,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(Some(value)) => {
            if render(value, cli.json).is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            if cli.json {
                let value =
                    json!({"schema_version":1, "ok":false, "error":{"message":format!("{err:#}")}});
                let _ = writeln!(io::stdout().lock(), "{value}");
            } else {
                eprintln!("session-bridge: {}", terminal_text(&format!("{err:#}")));
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<Option<Value>> {
    if let Some(Action::Completion { shell }) = cli.command.as_ref() {
        clap_complete::generate(
            *shell,
            &mut Cli::command(),
            "session-bridge",
            &mut io::stdout(),
        );
        return Ok(None);
    }
    let mut roots = Roots::local()?;
    if let Some(data) = &cli.data_dir {
        roots.data = std::path::absolute(data)?;
    }
    if let Some(name) = &cli.profile {
        let profile = profiles(&roots.data)?
            .into_iter()
            .find(|entry| entry.name == *name)
            .context("unknown profile; run profile list")?;
        match profile.agent {
            Agent::Claude => roots.claude = profile.path,
            Agent::Codex => {
                roots.codex_sqlite = profile.path.clone();
                roots.codex = profile.path;
            }
            Agent::Opencode => roots.opencode_db = Some(profile.path),
        }
    }
    let value = match cli.command.as_ref() {
        Some(Action::List {
            agent,
            cwd,
            archived,
            include_children,
        }) => {
            let mut scan = catalog(&roots, *agent);
            scan.sessions.retain(|item| {
                (*archived || !item.reference.archived)
                    && (*include_children || item.reference.parent_id.is_none())
                    && cwd.as_ref().is_none_or(|cwd| &item.reference.cwd == cwd)
            });
            serde_json::to_value(listing(scan))?
        }
        Some(Action::Search { query, full }) => {
            serde_json::to_value(search(&roots, query, *full)?)?
        }
        Some(Action::Inspect { session }) => serde_json::to_value(read(&roots, session)?)?,
        Some(Action::Convert { session, options }) => {
            execute(&roots, &read(&roots, session)?, options, cli.json)?
        }
        Some(Action::Handoff {
            session,
            to,
            context,
            cwd,
        }) => execute(
            &roots,
            &read(&roots, session)?,
            &ConvertOptions {
                to: *to,
                mode: TransferMode::Handoff,
                context: *context,
                cwd: cwd.clone(),
                dry_run: false,
                new_copy: false,
                add_opening_marker: false,
                resume: false,
            },
            cli.json,
        )?,
        Some(Action::Resume {
            session,
            print_command,
        }) => {
            let item = locate(&roots, session)?;
            resume(&roots, &item.reference, *print_command || cli.json)?
        }
        Some(Action::Export { session, output }) => {
            storage::export(&read(&roots, session)?, output)?;
            json!({"archive": output})
        }
        Some(Action::Import {
            archive,
            to,
            mode,
            context,
            cwd,
            dry_run,
            new_copy,
            add_opening_marker,
        }) => {
            let session = storage::import(archive)?;
            if let Some(to) = to {
                execute(
                    &roots,
                    &session,
                    &ConvertOptions {
                        to: *to,
                        mode: *mode,
                        context: *context,
                        cwd: cwd.clone(),
                        dry_run: *dry_run,
                        new_copy: *new_copy,
                        add_opening_marker: *add_opening_marker,
                        resume: false,
                    },
                    cli.json,
                )?
            } else {
                serde_json::to_value(session)?
            }
        }
        Some(Action::Transfers) => serde_json::to_value(transfer::receipts(&roots.data)?)?,
        Some(Action::Recover { operation }) => {
            serde_json::to_value(transfer::recover(&roots.data, *operation)?)?
        }
        Some(Action::Index) => serde_json::to_value(listing(refresh(&roots)?.1))?,
        Some(Action::Sync { action }) => sync(&roots, action, cli.json)?,
        Some(Action::Doctor) => json!({
            "platform": env::consts::OS, "architecture": env::consts::ARCH,
            "data": roots.data, "desktop_native_verified": false,
            "claude": {"home": roots.claude, "present":roots.claude.is_dir(), "executable": executable(Agent::Claude).ok()},
            "codex": {"home": roots.codex, "sqlite_home":roots.codex_sqlite, "present":roots.codex.is_dir(), "executable": executable(Agent::Codex).ok()},
            "opencode": {"database": roots.opencode_db, "present":roots.opencode_db.as_deref().is_some_and(Path::is_file), "executable": executable(Agent::Opencode).ok()}
        }),
        Some(Action::Profile { action }) => profile(&roots, action)?,
        Some(Action::Wsl { action }) => match action {
            WslAction::Status => platform::wsl_status()?,
            WslAction::Identity { distribution } => {
                serde_json::to_value(platform::wsl_identity(distribution)?)?
            }
            WslAction::Inventory {
                distribution,
                companion,
                doctor,
            } => {
                let argv = [if *doctor {
                    "doctor".into()
                } else {
                    "list".into()
                }];
                platform::wsl_inventory(distribution, companion.as_deref(), &argv)?
            }
            WslAction::Path {
                path,
                distro,
                to_windows,
            } => json!({"path":platform::map_wsl_path(path, distro.as_deref(), *to_windows)?}),
        },
        Some(Action::Pick { query }) => pick(&roots, query.as_deref(), cli.json)?,
        None if !cli.json && io::stdin().is_terminal() && io::stdout().is_terminal() => {
            pick(&roots, None, false)?
        }
        None if cli.json => serde_json::to_value(listing(catalog(&roots, None)))?,
        None => {
            Cli::command().print_help()?;
            println!();
            return Ok(None);
        }
        Some(Action::Completion { .. }) => unreachable!(),
    };
    Ok(Some(value))
}

fn root(roots: &Roots, agent: Agent) -> Option<&Path> {
    match agent {
        Agent::Claude => Some(&roots.claude),
        Agent::Codex => Some(&roots.codex),
        Agent::Opencode => roots.opencode_db.as_deref(),
    }
}

const AGENTS: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Opencode];

fn catalog(roots: &Roots, selected: Option<Agent>) -> Scan {
    let mut result = Scan::default();
    for agent in AGENTS
        .into_iter()
        .filter(|agent| selected.is_none_or(|only| only == *agent))
    {
        if let Some(root) = root(roots, agent) {
            let mut scan = reader::discover(agent, root);
            if agent == Agent::Codex {
                reader::apply_codex_titles(&mut scan.sessions, root, &roots.codex_sqlite, false);
            }
            result.sessions.extend(scan.sessions);
            result.skipped += scan.skipped;
        }
    }
    result
}

fn locate(roots: &Roots, key: &str) -> Result<Located> {
    let (agent, id) = key
        .split_once(':')
        .context("use an agent-qualified session ID, such as claude:abc123")?;
    let agent: Agent = agent.parse()?;
    ensure!(!id.is_empty(), "session ID is empty");
    let mut choices: Vec<_> = catalog(roots, Some(agent))
        .sessions
        .into_iter()
        .filter(|item| item.reference.id.starts_with(id))
        .collect();
    if choices.iter().any(|item| item.reference.id == id) {
        choices.retain(|item| item.reference.id == id);
    }
    ensure!(
        choices.len() <= 1,
        "ambiguous session ID or multiple rollout segments; use an exact ID or narrower profile"
    );
    choices.pop().context("session not found")
}

fn read(roots: &Roots, key: &str) -> Result<Session> {
    reader::read(&locate(roots, key)?)
}

fn listing(mut scan: Scan) -> Listing {
    scan.sessions
        .sort_by(|a, b| a.reference.id.cmp(&b.reference.id));
    Listing {
        sessions: scan
            .sessions
            .into_iter()
            .map(|item| item.reference)
            .collect(),
        skipped: scan.skipped,
    }
}

fn refresh(roots: &Roots) -> Result<(Index, Scan)> {
    let mut db = Index::open(&roots.data)?;
    let mut result = Scan::default();
    for agent in AGENTS {
        if let Some(root) = root(roots, agent) {
            let mut scan = db.update(agent, root)?;
            if agent == Agent::Codex {
                reader::apply_codex_titles(&mut scan.sessions, root, &roots.codex_sqlite, true);
            }
            result.sessions.extend(scan.sessions);
            result.skipped += scan.skipped;
        }
    }
    Ok((db, result))
}

fn search(roots: &Roots, query: &str, full: bool) -> Result<Listing> {
    let (db, mut scan) = refresh(roots)?;
    let matched: std::collections::HashSet<_> = db
        .search(query)?
        .into_iter()
        .map(|item| item.key())
        .collect();
    let query = query.to_lowercase();
    scan.sessions.retain(|item| {
        let metadata = matched.contains(&item.reference.key())
            || item
                .reference
                .title
                .as_ref()
                .is_some_and(|title| title.to_lowercase().contains(&query))
            || item
                .reference
                .cwd
                .to_string_lossy()
                .to_lowercase()
                .contains(&query);
        metadata
            || (full
                && reader::read(item).is_ok_and(|session| {
                    session.events.iter().any(|event| match &event.content {
                        Content::Message { text, .. } => {
                            event.active && text.to_lowercase().contains(&query)
                        }
                        _ => false,
                    })
                }))
    });
    Ok(listing(scan))
}

fn execute(
    roots: &Roots,
    session: &Session,
    options: &ConvertOptions,
    json_output: bool,
) -> Result<Value> {
    let mode = options.mode.into();
    let mut plan = transfer::plan(
        session,
        options.to,
        mode,
        options.context,
        options.cwd.as_deref(),
    )?;
    if options.add_opening_marker || (mode == Mode::Native && options.to == Agent::Codex) {
        plan.add_codex_opening_marker()?;
    }
    let binary = if mode == Mode::Native && options.to != Agent::Claude {
        let ready = match options.to {
            Agent::Codex => {
                zomeru_session_bridge::codex_import::validate(&plan.messages).and_then(|()| {
                    ensure!(roots.codex.is_dir(), "Codex destination home is missing");
                    ensure!(
                        roots.codex_sqlite == roots.codex,
                        "native import with a separate CODEX_SQLITE_HOME is unavailable"
                    );
                    let exe = executable(options.to)?;
                    zomeru_session_bridge::codex_import::check_compatibility(&exe)?;
                    Ok(exe)
                })
            }
            Agent::Opencode => zomeru_session_bridge::opencode_import::validate(&plan.messages)
                .and_then(|()| {
                    ensure!(
                        roots.opencode_db.is_some(),
                        "OpenCode destination is not persistent"
                    );
                    executable(options.to)
                }),
            Agent::Claude => unreachable!(),
        };
        match ready {
            Ok(binary) => Some(binary),
            Err(error) => {
                plan.native_unavailable(format!("{error:#}"));
                None
            }
        }
    } else {
        None
    };
    if options.dry_run {
        return Ok(serde_json::to_value(plan.preview())?);
    }
    ensure!(
        mode == Mode::Native || !options.resume,
        "--resume requires a native target"
    );
    let destination = (mode == Mode::Native)
        .then(|| root(roots, options.to))
        .flatten();
    let receipt = plan.execute(
        &roots.data,
        options.new_copy,
        destination,
        |cwd, messages, operation, reconcile| {
            let exe = binary
                .as_deref()
                .context("destination executable unavailable")?;
            match options.to {
                Agent::Claude => bail!("Claude native import unavailable"),
                Agent::Codex if reconcile => zomeru_session_bridge::codex_import::recover(
                    exe,
                    &roots.codex,
                    cwd,
                    messages,
                    operation,
                ),
                Agent::Codex => zomeru_session_bridge::codex_import::import(
                    exe,
                    &roots.codex,
                    cwd,
                    messages,
                    plan.title(),
                    operation,
                )
                .map(Some),
                Agent::Opencode if reconcile => zomeru_session_bridge::opencode_import::recover(
                    exe,
                    roots
                        .opencode_db
                        .as_deref()
                        .context("missing OpenCode database")?,
                    cwd,
                    messages,
                    operation,
                ),
                Agent::Opencode => zomeru_session_bridge::opencode_import::import(
                    exe,
                    roots
                        .opencode_db
                        .as_deref()
                        .context("missing OpenCode database")?,
                    cwd,
                    messages,
                    plan.title(),
                    operation,
                )
                .map(Some),
            }
        },
    )?;
    let target = if mode == Mode::Native {
        let id = receipt
            .target_id
            .as_deref()
            .context("missing target session identifier")?;
        let key = format!("{}:{id}", options.to);
        let item = locate(roots, &key).with_context(|| {
            format!("Transfer {} recorded {key}, but the session could not be found in the destination catalog. Check the destination before using --new-copy.", receipt.operation)
        })?;
        ensure!(
            item.reference.id == id,
            "Recorded session {key} is missing from the destination catalog"
        );
        Some(item.reference)
    } else {
        None
    };
    if options.resume {
        let resumed = resume(
            roots,
            &target.context("missing target session")?,
            json_output,
        )?;
        Ok(json!({"transfer": receipt, "resume": resumed}))
    } else {
        Ok(serde_json::to_value(receipt)?)
    }
}

fn executable(agent: Agent) -> Result<PathBuf> {
    let configured = format!("SESSION_BRIDGE_{}_EXE", agent.to_string().to_uppercase());
    if let Some(path) = env::var_os(&configured) {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute() && path.is_file(),
            "{configured} must name an absolute executable path"
        );
        #[cfg(windows)]
        ensure!(
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
            "{configured} must be a Windows executable"
        );
        return Ok(path);
    }
    let name = if cfg!(windows) {
        format!("{agent}.exe")
    } else {
        agent.to_string()
    };
    let path = env::var_os("PATH").context("PATH is not configured")?;
    env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
        .with_context(|| format!("{name} was not found on PATH"))
}

fn resume(roots: &Roots, session: &SessionRef, print_only: bool) -> Result<Value> {
    ensure!(
        session.id.len() <= 160
            && session
                .id
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
            && session
                .id
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric),
        "unsafe resume identifier"
    );
    ensure!(
        session.cwd.is_absolute() && session.cwd.is_dir(),
        "session workspace is not available to this runtime"
    );
    let exe = executable(session.agent)?;
    let args = match session.agent {
        Agent::Claude => vec!["--resume", &session.id],
        Agent::Codex => vec!["resume", &session.id],
        Agent::Opencode => vec!["--session", &session.id],
    };
    let environment = match session.agent {
        Agent::Claude => vec![("CLAUDE_CONFIG_DIR", &roots.claude)],
        Agent::Codex => vec![
            ("CODEX_HOME", &roots.codex),
            ("CODEX_SQLITE_HOME", &roots.codex_sqlite),
        ],
        Agent::Opencode => roots
            .opencode_db
            .iter()
            .map(|db| ("OPENCODE_DB", db))
            .collect(),
    };
    if !print_only {
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "native resume needs a terminal; use --print-command to inspect the launch"
        );
        let mut command = Command::new(&exe);
        command
            .current_dir(&session.cwd)
            .args(&args)
            .envs(environment.iter().copied());
        ensure!(command.status()?.success(), "agent exited unsuccessfully");
    }
    let environment: std::collections::BTreeMap<_, _> = environment.into_iter().collect();
    Ok(
        json!({"exe":exe, "args":args, "cwd":session.cwd, "env":environment, "launched":!print_only}),
    )
}

fn profiles(data: &Path) -> Result<Vec<Profile>> {
    let path = data.join("profiles.json");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= 1024 * 1024,
        "invalid profile file"
    );
    serde_json::from_slice(&fs::read(path)?).context("invalid profile configuration")
}

fn profile(roots: &Roots, action: &ProfileAction) -> Result<Value> {
    match action {
        ProfileAction::List => Ok(json!({
            "local":{"claude":roots.claude,"codex":roots.codex,"opencode":roots.opencode_db},
            "custom":profiles(&roots.data)?
        })),
        ProfileAction::Add { name, agent, path } => {
            storage::private_directory(&roots.data)?;
            let _lock = storage::lock_private(&roots.data.join("profiles.lock"))?;
            ensure!(
                name.len() <= 80
                    && !name.is_empty()
                    && name
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_')),
                "profile names use letters, digits, hyphens, or underscores"
            );
            let path = std::path::absolute(path)?;
            let mut entries = profiles(&roots.data)?;
            ensure!(
                !entries.iter().any(|entry| entry.name == *name),
                "profile already exists"
            );
            entries.push(Profile {
                name: name.clone(),
                agent: *agent,
                path,
            });
            storage::atomic(&roots.data.join("profiles.json"), true, |file| {
                serde_json::to_writer_pretty(file, &entries)?;
                Ok(())
            })?;
            Ok(json!({"profile": name}))
        }
    }
}

fn sync(roots: &Roots, action: &SyncAction, json_output: bool) -> Result<Value> {
    let mut sync = Sync::open(&roots.data)?;
    Ok(match action {
        SyncAction::Link { session, name } | SyncAction::Check { name, session } => {
            serde_json::to_value(sync.capture(name, read(roots, session)?)?)?
        }
        SyncAction::List => serde_json::to_value(sync.links()?)?,
        SyncAction::Status { name } => serde_json::to_value(sync.status(name)?)?,
        SyncAction::Select { name, checkpoint } => {
            sync.select(name, checkpoint)?;
            json!({"selected":checkpoint})
        }
        SyncAction::Open { name, options } => {
            execute(roots, &sync.get(name, None)?, options, json_output)?
        }
        SyncAction::Backup {
            name,
            output,
            checkpoint,
        } => {
            storage::export(&sync.get(name, checkpoint.as_deref())?, output)?;
            json!({"archive":output})
        }
        SyncAction::Restore { name, archive } => {
            serde_json::to_value(sync.capture(name, storage::import(archive)?)?)?
        }
    })
}

fn pick(roots: &Roots, query: Option<&str>, json_output: bool) -> Result<Value> {
    ensure!(
        !json_output && io::stdin().is_terminal() && io::stdout().is_terminal(),
        "pick needs an interactive terminal"
    );
    let mut list = if let Some(query) = query {
        search(roots, query, false)?
    } else {
        listing(catalog(roots, None))
    };
    list.sessions
        .retain(|session| !session.archived && session.parent_id.is_none());
    if list.sessions.is_empty() {
        return Ok(serde_json::to_value(list)?);
    }
    for (i, session) in list.sessions.iter().enumerate().take(40) {
        println!(
            "{:>2}. {:<42} {}",
            i + 1,
            terminal_text(&session.key()),
            terminal_text(session.title.as_deref().unwrap_or_default())
        );
    }
    if list.sessions.len() > 40 {
        println!(
            "Showing 40 of {} sessions. Use pick --query to narrow the results.",
            list.sessions.len()
        );
    }
    print!("Choose a session number, or Enter to exit: ");
    io::stdout().flush()?;
    let mut value = String::new();
    io::stdin().read_line(&mut value)?;
    if value.trim().is_empty() {
        return Ok(json!({"selection": null}));
    }
    let position = value
        .trim()
        .parse::<usize>()
        .context("expected a session number")?;
    ensure!(
        (1..=40.min(list.sessions.len())).contains(&position),
        "session number is outside the list"
    );
    let session = &list.sessions[position - 1];
    Ok(json!({"selection":session.key(), "cwd":session.cwd}))
}

fn terminal_text(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect()
}

fn render(value: Value, json_output: bool) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    if json_output {
        writeln!(
            stdout,
            "{}",
            json!({"schema_version":1, "ok":true, "data":value})
        )
    } else if let Some(sessions) = value["sessions"].as_array() {
        for session in sessions {
            writeln!(
                stdout,
                "{}:{}\t{}\t{}",
                terminal_text(session["agent"].as_str().unwrap_or("")),
                terminal_text(session["id"].as_str().unwrap_or("")),
                terminal_text(session["title"].as_str().unwrap_or("")),
                terminal_text(session["cwd"].as_str().unwrap_or(""))
            )?;
        }
        let skipped = value["skipped"].as_u64().unwrap_or_default();
        if skipped != 0 {
            writeln!(
                io::stderr(),
                "Skipped {skipped} unreadable session sources."
            )?;
        }
        Ok(())
    } else {
        let output = serde_json::to_string_pretty(&value)?;
        writeln!(stdout, "{output}")
    }
}
