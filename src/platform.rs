use std::env;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use directories::BaseDirs;
use serde::Serialize;
use serde_json::{Value, json};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const OUTPUT_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Debug)]
pub struct Roots {
    pub claude: PathBuf,
    pub codex: PathBuf,
    pub codex_sqlite: PathBuf,
    pub opencode: PathBuf,
    /// The database filename can differ from opencode.db. An in-memory store has no path.
    pub opencode_db: Option<PathBuf>,
    pub data: PathBuf,
}

impl Roots {
    pub fn local() -> Result<Self> {
        let directories = BaseDirs::new().context("cannot determine the user home directory")?;
        let local_data = if cfg!(windows) {
            absolute_env(env::var_os("LOCALAPPDATA"), "LOCALAPPDATA")?
                .unwrap_or_else(|| directories.data_local_dir().to_owned())
        } else {
            directories.data_local_dir().to_owned()
        };
        Self::from_environment(directories.home_dir(), &local_data, |key| env::var_os(key))
    }

    fn from_environment(
        home: &Path,
        local_data: &Path,
        get: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self> {
        let claude = absolute_env(get("CLAUDE_CONFIG_DIR"), "CLAUDE_CONFIG_DIR")?
            .unwrap_or_else(|| home.join(".claude"));
        let codex =
            absolute_env(get("CODEX_HOME"), "CODEX_HOME")?.unwrap_or_else(|| home.join(".codex"));
        let codex_sqlite = absolute_env(get("CODEX_SQLITE_HOME"), "CODEX_SQLITE_HOME")?
            .unwrap_or_else(|| codex.clone());

        // OpenCode uses XDG conventions across platforms, independently of the bridge.
        let opencode = get("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local").join("share"))
            .join("opencode");
        let opencode_db = match get("OPENCODE_DB").filter(|value| !value.is_empty()) {
            Some(value) if value == ":memory:" => None,
            Some(value) => Some(opencode.join(value)),
            None => Some(opencode.join("opencode.db")),
        };

        let data = absolute_env(get("SESSION_BRIDGE_HOME"), "SESSION_BRIDGE_HOME")?
            .or(absolute_env(
                get("SESSIONBRIDGE_HOME"),
                "SESSIONBRIDGE_HOME",
            )?)
            .unwrap_or_else(|| local_data.join("session-bridge"));
        Ok(Self {
            claude,
            codex,
            codex_sqlite,
            opencode,
            opencode_db,
            data,
        })
    }
}

fn absolute_env(value: Option<OsString>, name: &str) -> Result<Option<PathBuf>> {
    let Some(path) = value.filter(|value| !value.is_empty()).map(PathBuf::from) else {
        return Ok(None);
    };
    ensure!(path.is_absolute(), "{name} must be an absolute path");
    Ok(Some(path))
}

#[derive(Debug, Serialize)]
pub struct WslIdentity {
    pub distribution: String,
    pub user: String,
    pub home: String,
}

pub fn wsl_status() -> Result<Value> {
    let current = current_distribution();
    let Some(exe) = wsl_executable() else {
        return Ok(json!({
            "available": false,
            "current_distribution": current,
            "distributions": []
        }));
    };
    let mut installed = Command::new(&exe);
    installed.args(["--list", "--quiet"]);
    let installed = distro_list(successful_output(&mut installed, "list WSL distributions")?)?;

    let mut running = Command::new(exe);
    running.args(["--list", "--running", "--quiet"]);
    let (status, output) = bounded_output(&mut running, "list running WSL distributions")?;
    // Some releases exit unsuccessfully if no distributions are running. Unknown
    // state is distinct from a positive report that an installed distribution stopped.
    let running = status.success().then(|| distro_list(output)).transpose()?;
    let distributions: Vec<_> = installed
        .into_iter()
        .map(|name| {
            let running = running
                .as_ref()
                .map(|items| items.iter().any(|item| same_distro(item, &name)));
            json!({ "name": name, "running": running })
        })
        .collect();
    Ok(json!({
        "available": true,
        "current_distribution": current,
        "distributions": distributions
    }))
}

/// Probe the default user of an explicitly selected WSL distro.
pub fn wsl_identity(distro: &str) -> Result<WslIdentity> {
    validate_distro(distro)?;
    let mut user = wsl_exec(Some(distro))?;
    user.args(["id", "-un"]);
    let user = single_line(successful_output(&mut user, "read WSL user")?)?;

    let mut home = wsl_exec(Some(distro))?;
    home.args(["printenv", "HOME"]);
    let home = single_line(successful_output(&mut home, "read WSL home directory")?)?;
    ensure!(
        home.starts_with('/'),
        "WSL reported a relative home directory"
    );
    Ok(WslIdentity {
        distribution: distro.to_owned(),
        user,
        home,
    })
}

/// Translate through the selected distro so custom mounts are resolved by WSL.
pub fn map_wsl_path(path: &Path, distro: Option<&str>, to_windows: bool) -> Result<PathBuf> {
    let bytes = path.as_os_str().as_encoded_bytes();
    ensure!(
        !bytes
            .iter()
            .any(|&byte| matches!(byte, b'\0' | b'\r' | b'\n')),
        "WSL path must be a single line"
    );
    let normalized;
    let mut selected = distro;
    let path = if to_windows {
        ensure!(bytes.starts_with(b"/"), "expected an absolute Linux path");
        path.as_os_str()
    } else {
        // wslpath supports drive prefixes and WSL UNC paths, but fails on
        // extended UNC syntax unless the Windows namespace prefix is removed.
        let input = path.to_str().context("Windows paths must be Unicode")?;
        normalized = windows_path(input)?;
        if let Some(unc) = wsl_unc_distribution(&normalized)? {
            if let Some(explicit) = distro {
                ensure!(
                    same_distro(explicit, unc),
                    "WSL UNC path names a different distribution"
                );
            }
            selected = Some(unc);
        }
        OsStr::new(&normalized)
    };
    if let Some(name) = selected {
        validate_distro(name)?;
    }
    let current = current_distribution();
    let mut command = if current
        .as_deref()
        .is_some_and(|name| selected.is_none_or(|other| same_distro(name, other)))
    {
        Command::new("/usr/bin/wslpath")
    } else {
        let mut command = wsl_exec(selected)?;
        command.arg("wslpath");
        command
    };
    command.arg(if to_windows { "-w" } else { "-u" }).arg(path);
    let mapped = single_line(successful_output(&mut command, "translate path with WSL")?)?;
    if to_windows {
        windows_path(&mapped).context("WSL returned an invalid Windows path")?;
    } else {
        ensure!(
            mapped.starts_with('/'),
            "WSL returned a relative Linux path"
        );
    }
    Ok(PathBuf::from(mapped))
}

fn current_distribution() -> Option<String> {
    if cfg!(target_os = "linux") {
        return env::var("WSL_DISTRO_NAME")
            .ok()
            .filter(|name| validate_distro(name).is_ok());
    }
    None
}

fn validate_distro(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 512
            && !name.starts_with('-')
            && !name.chars().any(|character| {
                character.is_control() || matches!(character, '\\' | '/' | ':')
            }),
        "invalid WSL distribution name"
    );
    Ok(())
}

fn same_distro(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right) || left.to_lowercase() == right.to_lowercase()
}

fn distro_list(output: Vec<u8>) -> Result<Vec<String>> {
    let text = decode_output(output)?;
    text.lines()
        .filter(|name| !name.trim().is_empty())
        .map(|name| {
            validate_distro(name)?;
            Ok(name.to_owned())
        })
        .collect()
}

fn windows_path(path: &str) -> Result<String> {
    let path = path.replace('/', "\\");
    let path = if path
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        format!(r"\\{}", &path[8..])
    } else if let Some(drive) = path.strip_prefix(r"\\?\") {
        ensure!(is_drive_path(drive), "unsupported Windows device path");
        drive.to_owned()
    } else {
        path
    };
    ensure!(
        is_drive_path(&path) || unc_path_parts(&path).is_some(),
        "expected an absolute Windows drive or UNC path"
    );
    Ok(path)
}

fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
}

fn unc_path_parts(path: &str) -> Option<(&str, &str)> {
    let mut parts = path.strip_prefix(r"\\")?.split('\\');
    let server = parts.next()?;
    let share = parts.next()?;
    [server, share]
        .into_iter()
        .all(|part| !part.is_empty() && !matches!(part, "." | ".." | "?"))
        .then_some((server, share))
}

fn wsl_unc_distribution(path: &str) -> Result<Option<&str>> {
    let Some((host, share)) = unc_path_parts(path) else {
        return Ok(None);
    };
    if host.eq_ignore_ascii_case("wsl.localhost") || host.eq_ignore_ascii_case("wsl$") {
        validate_distro(share)?;
        return Ok(Some(share));
    }
    Ok(None)
}

fn wsl_executable() -> Option<PathBuf> {
    if cfg!(windows) {
        let system_root = PathBuf::from(env::var_os("SystemRoot")?);
        let exe = system_root.join("System32").join("wsl.exe");
        return (exe.is_absolute() && exe.is_file()).then_some(exe);
    }
    current_distribution()?;
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("wsl.exe"))
        .find(|exe| exe.is_file())
}

fn wsl_exec(distro: Option<&str>) -> Result<Command> {
    let executable = wsl_executable().context("wsl.exe is unavailable in this environment")?;
    let mut command = Command::new(executable);
    if let Some(name) = distro {
        validate_distro(name)?;
        command.args(["--distribution", name]);
    }
    command.arg("--exec");
    Ok(command)
}

fn decode_output(bytes: Vec<u8>) -> Result<String> {
    if bytes.contains(&0) || bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let (bytes, big_endian) = if let Some(bytes) = bytes.strip_prefix(&[0xfe, 0xff]) {
            (bytes, true)
        } else {
            (bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(&bytes), false)
        };
        ensure!(bytes.len() % 2 == 0, "incomplete UTF-16 response from WSL");
        let units: Vec<_> = bytes
            .chunks_exact(2)
            .map(|pair| {
                if big_endian {
                    u16::from_be_bytes([pair[0], pair[1]])
                } else {
                    u16::from_le_bytes([pair[0], pair[1]])
                }
            })
            .collect();
        String::from_utf16(&units).context("invalid UTF-16 response from WSL")
    } else {
        String::from_utf8(bytes).context("invalid UTF-8 response from WSL")
    }
}

fn single_line(output: Vec<u8>) -> Result<String> {
    let output = decode_output(output)?;
    let line = output.strip_suffix('\n').unwrap_or(&output);
    let line = line.strip_suffix('\r').unwrap_or(line);
    ensure!(
        !line.is_empty() && !line.contains(['\0', '\r', '\n']),
        "invalid single-line response from WSL"
    );
    Ok(line.to_owned())
}

fn successful_output(command: &mut Command, operation: &str) -> Result<Vec<u8>> {
    let (status, output) = bounded_output(command, operation)?;
    ensure!(status.success(), "{operation} failed ({status})");
    Ok(output)
}

fn bounded_output(command: &mut Command, operation: &str) -> Result<(ExitStatus, Vec<u8>)> {
    capture_command(command, operation, COMMAND_TIMEOUT, OUTPUT_LIMIT)
}

pub(crate) fn capture_command(
    command: &mut Command,
    operation: &str,
    timeout: Duration,
    output_limit: u64,
) -> Result<(ExitStatus, Vec<u8>)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| operation.to_owned())?;
    let result = (|| {
        let stdout = child.stdout.take().context("child stdout unavailable")?;
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::Builder::new()
            .spawn(move || {
                let mut output = Vec::new();
                let result = stdout.take(output_limit + 1).read_to_end(&mut output);
                let _ = sender.send(result.map(|_| output));
            })
            .context("cannot start WSL output reader")?;

        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                bail!("{operation} timed out");
            }
            thread::sleep(Duration::from_millis(10));
        };
        let output = receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .with_context(|| format!("{operation} did not close its output"))??;
        ensure!(
            output.len() as u64 <= output_limit,
            "{operation} exceeded its output limit"
        );
        Ok((status, output))
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_session_store_overrides() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let data = home.join("data");
        let configured = |key: &str| match key {
            "CLAUDE_CONFIG_DIR" => Some(home.join("claude").into_os_string()),
            "CODEX_HOME" => Some(home.join("codex").into_os_string()),
            "CODEX_SQLITE_HOME" => Some(home.join("codex-sql").into_os_string()),
            "XDG_DATA_HOME" => Some(home.join("xdg").into_os_string()),
            "OPENCODE_DB" => Some("alternate.db".into()),
            "SESSION_BRIDGE_HOME" => Some(home.join("bridge").into_os_string()),
            _ => None,
        };
        let roots = Roots::from_environment(home, &data, configured)?;
        assert_eq!(roots.claude, home.join("claude"));
        assert_eq!(roots.codex, home.join("codex"));
        assert_eq!(roots.codex_sqlite, home.join("codex-sql"));
        assert_eq!(roots.opencode, home.join("xdg").join("opencode"));
        assert_eq!(roots.opencode_db, Some(roots.opencode.join("alternate.db")));
        assert_eq!(roots.data, home.join("bridge"));

        let memory_db = Roots::from_environment(home, &data, |key| {
            (key == "OPENCODE_DB").then(|| OsString::from(":memory:"))
        })?;
        assert_eq!(memory_db.opencode_db, None);
        assert_eq!(memory_db.data, data.join("session-bridge"));
        assert_eq!(memory_db.codex, memory_db.codex_sqlite);
        Ok(())
    }

    #[test]
    fn decodes_wsl_lists_without_interpreting_localized_state() -> Result<()> {
        let encoded = "Ubuntu (dev)\r\n开发环境\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(distro_list(encoded)?, ["Ubuntu (dev)", "开发环境"]);
        assert_eq!(distro_list(b"Alpine\n".to_vec())?, ["Alpine"]);
        assert!(distro_list(b"--shutdown\n".to_vec()).is_err());
        Ok(())
    }

    #[test]
    fn normalizes_drive_and_unc_paths_before_wsl_translation() -> Result<()> {
        assert_eq!(
            windows_path("R:/workspace/project")?,
            r"R:\workspace\project"
        );
        assert_eq!(windows_path(r"\\?\R:\workspace")?, r"R:\workspace");
        let unc = windows_path(r"\\?\UNC\wsl.localhost\Dev Distro\home\user")?;
        assert_eq!(unc, r"\\wsl.localhost\Dev Distro\home\user");
        assert_eq!(wsl_unc_distribution(&unc)?, Some("Dev Distro"));
        assert_eq!(wsl_unc_distribution(r"\\wsl$\Ubuntu\home")?, Some("Ubuntu"));
        assert_eq!(wsl_unc_distribution(r"\\server\share\folder")?, None);
        assert!(windows_path(r"R:relative").is_err());
        assert!(windows_path(r"\\?\GLOBALROOT\Device\volume").is_err());
        assert!(windows_path(r"\\.\PhysicalDrive0").is_err());
        assert!(map_wsl_path(Path::new(&unc), Some("Other"), false).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires a live WSL environment with wsl.exe and wslpath"]
    fn live_wsl_round_trip_and_default_user() -> Result<()> {
        let distro = current_distribution().context("run this test inside WSL")?;
        let status = wsl_status()?;
        assert_eq!(status["available"], true);
        assert!(
            status["distributions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| { entry["name"] == distro && entry["running"] == true })
        );
        let identity = wsl_identity(&distro)?;
        let windows = map_wsl_path(Path::new(&identity.home), Some(&distro), true)?;
        assert_eq!(
            map_wsl_path(&windows, None, false)?,
            PathBuf::from(identity.home)
        );
        let current = env::current_dir()?;
        assert_eq!(
            map_wsl_path(&map_wsl_path(&current, None, true)?, None, false)?,
            current
        );
        Ok(())
    }
}
