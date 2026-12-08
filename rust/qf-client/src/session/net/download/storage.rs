//! Safe staging, resume, hashing, and atomic publication of downloaded packs.

use super::*;
pub(super) fn validate_pak_name(name: &str) -> Result<(), DownloadError> {
    if name.is_empty()
        || name.len() > 255
        || !name.ends_with(".pk3")
        || name == ".pk3"
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.contains("..")
        || name.as_bytes().iter().any(|b| {
            b.is_ascii_control() || !b.is_ascii_alphanumeric() && !matches!(b, b'.' | b'-' | b'_')
        })
    {
        return Err(DownloadError::InvalidPakName(format!(
            "unsafe pack name: {name}"
        )));
    }

    let stem = &name[..name.len() - 4];

    let upper = stem.to_ascii_uppercase();

    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    if stem.is_empty()
        || stem.starts_with('.')
        || stem.ends_with('.')
        || RESERVED.contains(&upper.as_str())
    {
        return Err(DownloadError::InvalidPakName(format!(
            "unsafe pack name: {name}"
        )));
    }

    Ok(())
}

pub(super) fn validate_directory(directory: &Path) -> Result<PathBuf, DownloadError> {
    if directory.as_os_str().is_empty() {
        return Err(DownloadError::InvalidDirectory("directory is empty".into()));
    }

    fs::create_dir_all(directory).map_err(|e| {
        DownloadError::InvalidDirectory(format!("cannot create {}: {e}", directory.display()))
    })?;

    let canonical = fs::canonicalize(directory).map_err(|e| {
        DownloadError::InvalidDirectory(format!("cannot resolve {}: {e}", directory.display()))
    })?;

    if !canonical.is_dir() {
        return Err(DownloadError::InvalidDirectory(format!(
            "{} is not a directory",
            directory.display()
        )));
    }

    #[cfg(windows)]
    let canonical = {
        let text = canonical.to_string_lossy();

        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{}", rest))
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            PathBuf::from(rest)
        } else {
            canonical
        }
    };

    Ok(canonical)
}

pub(super) fn remove_part(path: &Path) -> Result<(), DownloadError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.is_file() || metadata.file_type().is_symlink() {
                fs::remove_file(path).map_err(|e| {
                    DownloadError::Io(format!("cannot remove {}: {e}", path.display()))
                })
            } else {
                Err(DownloadError::FileCollision(format!(
                    "occupied non-file path {}",
                    path.display()
                )))
            }
        }

        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),

        Err(e) => Err(DownloadError::Io(format!(
            "cannot inspect {}: {e}",
            path.display()
        ))),
    }
}

pub(super) fn hash_file(
    path: &Path,
    cancel: &CancelState,
) -> Result<(u64, [u8; 32]), DownloadError> {
    if cancel.is_cancelled() {
        return Err(DownloadError::Canceled);
    }

    #[cfg(test)]
    cancel.pause_commit(CommitBarrierPhase::DuringDiscovery);

    let metadata = fs::symlink_metadata(path)
        .map_err(|e| DownloadError::Io(format!("cannot inspect {}: {e}", path.display())))?;

    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(DownloadError::FileCollision(format!(
            "occupied by non-regular path {}",
            path.display()
        )));
    }

    let mut file = File::open(path)
        .map_err(|e| DownloadError::Io(format!("cannot open {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];

    loop {
        if cancel.is_cancelled() {
            return Err(DownloadError::Canceled);
        }

        let count = file
            .read(&mut buffer)
            .map_err(|e| DownloadError::Io(format!("cannot hash {}: {e}", path.display())))?;
        if count == 0 {
            break;
        }
        size = size
            .checked_add(count as u64)
            .ok_or(DownloadError::TooLarge)?;
        hasher.update(&buffer[..count]);
    }

    Ok((size, hasher.finalize()))
}

pub(super) fn collision_name(name: &str, digest: &[u8; 32], ordinal: usize) -> String {
    let stem = &name[..name.len() - 4];
    let hash = format_hex(digest);
    let suffix = if ordinal == 0 {
        format!("_{}", &hash[..8])
    } else {
        format!("_{}_{}", &hash[..8], ordinal)
    };
    let max_stem = 255usize.saturating_sub(suffix.len() + 4);
    let mut stem = stem.to_string();
    if stem.len() > max_stem {
        stem.truncate(max_stem);
    }
    while stem.ends_with('.') || stem.ends_with(' ') {
        stem.pop();
    }
    if stem.is_empty() {
        stem.push_str("pak");
    }
    format!("{stem}{suffix}.pk3")
}
#[derive(Clone, Debug)]
pub(super) enum TargetCandidate {
    Existing(PathBuf),
    Vacant(PathBuf),
}

pub(super) fn matching_pack(
    path: &Path,
    pak: &qf_protocol::PakDescriptor,
    cancel: &CancelState,
) -> Result<bool, DownloadError> {
    if cancel.is_cancelled() {
        return Err(DownloadError::Canceled);
    }

    let metadata = fs::symlink_metadata(path)
        .map_err(|e| DownloadError::Io(format!("cannot inspect {}: {e}", path.display())))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Ok(false);
    }

    let (size, digest) = match hash_file(path, cancel) {
        Ok(value) => value,
        Err(DownloadError::Canceled) => return Err(DownloadError::Canceled),
        Err(_) => return Ok(false),
    };
    Ok(size == pak.size_bytes && digest == pak.sha256)
}

pub(super) fn choose_target(
    directory: &Path,
    pak: &qf_protocol::PakDescriptor,
    cancel: &CancelState,
) -> Result<TargetCandidate, DownloadError> {
    let base = directory.join(&pak.pak_name);
    if cancel.is_cancelled() {
        return Err(DownloadError::Canceled);
    }

    match fs::symlink_metadata(&base) {
        Ok(_) if matching_pack(&base, pak, cancel)? => {
            return Ok(TargetCandidate::Existing(base));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TargetCandidate::Vacant(base));
        }
        Err(e) => {
            return Err(DownloadError::Io(format!(
                "cannot inspect {}: {e}",
                base.display()
            )));
        }
    }

    for ordinal in 0..=10000usize {
        if cancel.is_cancelled() {
            return Err(DownloadError::Canceled);
        }
        let candidate = directory.join(collision_name(&pak.pak_name, &pak.sha256, ordinal));
        match fs::symlink_metadata(&candidate) {
            Ok(_) if matching_pack(&candidate, pak, cancel)? => {
                return Ok(TargetCandidate::Existing(candidate));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(DownloadError::Io(format!(
                    "cannot inspect {}: {e}",
                    candidate.display()
                )));
            }
        }
    }

    for ordinal in 0..=10000usize {
        if cancel.is_cancelled() {
            return Err(DownloadError::Canceled);
        }
        let candidate = directory.join(collision_name(&pak.pak_name, &pak.sha256, ordinal));
        match fs::symlink_metadata(&candidate) {
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(TargetCandidate::Vacant(candidate));
            }
            Err(e) => {
                return Err(DownloadError::Io(format!(
                    "cannot inspect {}: {e}",
                    candidate.display()
                )));
            }
        }
    }

    Err(DownloadError::FileCollision(
        "could not find a safe collision suffix".into(),
    ))
}
pub(super) fn hash_part_prefix(
    path: &Path,
    expected_size: u64,
    cancel: &CancelState,
) -> Result<(u64, Sha256), DownloadError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                remove_part(path)?;

                return Err(DownloadError::FileCollision(format!(
                    "unsafe symlink or special file {}",
                    path.display()
                )));
            }

            let mut file = File::open(path)
                .map_err(|e| DownloadError::Io(format!("cannot open {}: {e}", path.display())))?;

            let mut hasher = Sha256::new();

            let mut size = 0u64;

            let mut buffer = [0u8; 64 * 1024];

            loop {
                if cancel.is_cancelled() {
                    return Err(DownloadError::Canceled);
                }

                let count = file.read(&mut buffer).map_err(|e| {
                    DownloadError::Io(format!("cannot read {}: {e}", path.display()))
                })?;

                if count == 0 {
                    break;
                }

                size = size
                    .checked_add(count as u64)
                    .ok_or(DownloadError::TooLarge)?;

                if size > expected_size {
                    remove_part(path)?;

                    return Ok((0, Sha256::new()));
                }

                hasher.update(&buffer[..count]);
            }

            Ok((size, hasher))
        }

        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((0, Sha256::new())),

        Err(e) => Err(DownloadError::Io(format!(
            "cannot inspect {}: {e}",
            path.display()
        ))),
    }
}

pub(super) fn publish_no_clobber(
    cancel: &CancelState,
    directory: &Path,
    pak: &qf_protocol::PakDescriptor,
    part: &Path,
) -> Result<Option<PathBuf>, DownloadError> {
    let mut candidate = choose_target(directory, pak, cancel)?;

    #[cfg(test)]
    cancel.pause_commit(CommitBarrierPhase::BeforeGuard);

    loop {
        let target = match candidate {
            TargetCandidate::Existing(path) => {
                let completed = cancel.complete_if_active(path.clone());
                if completed.is_err() {
                    return Ok(None);
                }
                let _ = fs::remove_file(part);
                return Ok(Some(path));
            }
            TargetCandidate::Vacant(path) => path,
        };

        let mut state = cancel.state.lock().unwrap_or_else(|p| p.into_inner());
        if cancel.is_cancelled() || state.terminal.is_some() {
            return Ok(None);
        }

        #[cfg(test)]
        cancel.pause_commit(CommitBarrierPhase::WhileGuard);

        match fs::hard_link(part, &target) {
            Ok(()) => {
                state.terminal = Some(DownloadPoll::Complete(target.clone()));
                drop(state);
                let _ = fs::remove_file(part);
                return Ok(Some(target));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                drop(state);
                candidate = choose_target(directory, pak, cancel)?;
            }
            Err(e) => {
                return Err(DownloadError::Io(format!(
                    "cannot atomically publish {}: {e}",
                    target.display()
                )));
            }
        }
    }
}
