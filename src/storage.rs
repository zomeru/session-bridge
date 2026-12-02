use crate::model::{MAX_SESSION_BYTES, Session};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Seek, Write},
    path::Path,
};

pub fn private_directory(path: &Path) -> Result<()> {
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options
        .create(path)
        .context("could not create bridge data directory")?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_dir(), "bridge data directory must not be a symlink");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "bridge data directory must be private (chmod 700)"
        );
    }
    Ok(())
}

pub(crate) fn private_file(path: &Path) -> Result<File> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(metadata.is_file(), "bridge state must be a regular file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "bridge state must be private (chmod 600)"
            );
        }
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).context("could not open bridge state")
}

pub fn lock_private(path: &Path) -> Result<File> {
    let file = private_file(path)?;
    file.try_lock()
        .context("bridge state is busy; try again after the other operation finishes")?;
    Ok(file)
}

pub fn atomic(
    path: &Path,
    replace: bool,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let meta = fs::symlink_metadata(parent).context("output directory is unavailable")?;
    ensure!(meta.is_dir(), "output directory must be a real directory");
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    write(staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    if replace {
        staged
            .persist(path)
            .map_err(|e| e.error)
            .context("could not update bridge output")?;
    } else {
        staged
            .persist_noclobber(path)
            .map_err(|e| e.error)
            .context("could not publish output without replacing an existing file")?;
    }
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    {
        use std::fmt::Write as _;
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            let _ = write!(&mut digest, "{byte:02x}");
        }
        digest
    }
}

const ARCHIVE_MAGIC: &[u8; 8] = b"SBRIDGE1";

#[derive(Serialize, Deserialize)]
struct Archive {
    integrity: String,
    session: Session,
}

pub fn export(session: &Session, path: &Path) -> Result<()> {
    session.validate()?;
    let mut session = session.clone();
    session.redact();
    let bytes = serde_json::to_vec(&session)?;
    ensure!(
        bytes.len() as u64 <= MAX_SESSION_BYTES - 1024,
        "normalized session exceeds archive size limit"
    );
    let archive = Archive {
        integrity: hash(&bytes),
        session,
    };
    atomic(path, false, |file| {
        file.write_all(ARCHIVE_MAGIC)?;
        let mut encoder = zstd::stream::write::Encoder::new(BufWriter::new(file), 3)?;
        serde_json::to_writer(&mut encoder, &archive)?;
        encoder.finish()?.flush()?;
        Ok(())
    })
}

pub fn import(path: &Path) -> Result<Session> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_SESSION_BYTES,
        "archive must be a bounded regular file"
    );
    let mut file = BufReader::new(File::open(path)?);
    let mut magic = [0; ARCHIVE_MAGIC.len()];
    file.read_exact(&mut magic)
        .context("invalid archive header")?;
    if magic.starts_with(b"PK\x03\x04") {
        file.rewind()?;
        return crate::legacy::read(file);
    }
    ensure!(
        &magic == ARCHIVE_MAGIC,
        "unsupported archive format or version"
    );
    let mut decoder = zstd::stream::read::Decoder::with_buffer(file)?;
    decoder.window_log_max(27)?;
    let mut payload = Vec::new();
    decoder
        .take(MAX_SESSION_BYTES + 1)
        .read_to_end(&mut payload)?;
    ensure!(
        payload.len() as u64 <= MAX_SESSION_BYTES,
        "archive exceeds decompression limit"
    );
    let archive: Archive = serde_json::from_slice(&payload)
        .map_err(|_| anyhow::anyhow!("invalid archive contents"))?;
    ensure!(
        archive.integrity == hash(&serde_json::to_vec(&archive.session)?),
        "archive integrity check failed"
    );
    archive.session.validate()?;
    let mut session = archive.session;
    session.redact();
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Agent, SCHEMA_VERSION, SessionRef};

    #[test]
    fn archive_round_trip_and_refuses_overwrite() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("fixture.sbridge");
        let session = Session {
            schema_version: SCHEMA_VERSION,
            source: SessionRef {
                agent: Agent::Codex,
                id: "fixture".into(),
                cwd: "/workspace".into(),
                title: None,
                version: None,
                parent_id: None,
                archived: false,
            },
            events: vec![],
            warnings: vec![],
        };
        export(&session, &path)?;
        assert!(export(&session, &path).is_err());
        assert_eq!(import(&path)?, session);
        fs::write(&path, b"SBRIDGE1invalid")?;
        assert!(import(&path).is_err());
        Ok(())
    }

    #[test]
    fn atomic_interruption_leaves_original() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("existing");
        fs::write(&path, "original")?;
        assert!(
            atomic(&path, true, |file| {
                file.write_all(b"temporary")?;
                anyhow::bail!("simulated failure before publication")
            })
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path)?, "original");
        assert_eq!(fs::read_dir(temp.path())?.count(), 1);
        Ok(())
    }
}
