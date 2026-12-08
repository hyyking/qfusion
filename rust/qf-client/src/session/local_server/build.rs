//! Cargo-aware local-server binary resolution and on-demand builds.

use super::process::{
    ChildCleanupGuard, OwnedProcessChild, StartupProcessSlot, reap_owned_process,
    spawn_managed_child,
};
use super::types::LocalServerError;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub(super) fn server_name() -> &'static str {
    if cfg!(windows) {
        "qf-server.exe"
    } else {
        "qf-server"
    }
}

pub(super) fn file_metadata_error(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => String::new(),
        Ok(_) => "path is not a file".to_owned(),
        Err(error) => error.to_string(),
    }
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

const SERVER_BUILD_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const AUTO_BUILT_SERVER_STARTUP_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Cargo profile selected for a developer on-demand server build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerBuildProfile {
    Debug,
    Release,
}

impl ServerBuildProfile {
    fn as_cargo_name(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
        }
    }
}

/// Verified output configuration for an on-demand workspace server build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerBuildContext {
    pub target_dir: PathBuf,
    pub profile: ServerBuildProfile,
    pub target_triple: Option<String>,
}

impl ServerBuildContext {
    /// Return the exact Cargo output path for `server_name`.
    pub fn output_path(&self, server_name: &str) -> PathBuf {
        match &self.target_triple {
            Some(triple) => self
                .target_dir
                .join(triple)
                .join(self.profile.as_cargo_name())
                .join(server_name),
            None => self
                .target_dir
                .join(self.profile.as_cargo_name())
                .join(server_name),
        }
    }
}

pub(super) fn apply_managed_process_creation_flags(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command;
}

fn client_profile(current_exe: &Path) -> Option<ServerBuildProfile> {
    match current_exe.parent()?.file_name()?.to_str()? {
        "debug" => Some(ServerBuildProfile::Debug),
        "release" => Some(ServerBuildProfile::Release),
        _ => None,
    }
}

pub(super) fn looks_like_target_triple(name: &str) -> bool {
    let components = name.split('-').collect::<Vec<_>>();
    if components.len() < 2
        || components.iter().any(|component| {
            component.is_empty()
                || !component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return false;
    }

    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    Command::new(rustc)
        .args(["--print", "cfg", "--target", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CargoBuildConfiguration {
    pub(super) target_dir: Option<PathBuf>,
    pub(super) target_dir_base: Option<PathBuf>,
    pub(super) target_triple: Option<String>,
}

fn strip_toml_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if quote == Some('"') => escaped = true,
            '"' | '\'' => {
                if quote == Some(character) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(character);
                }
            }
            '#' if quote.is_none() => return line[..index].trim_end(),
            _ => {}
        }
    }
    line.trim_end()
}

fn parse_toml_scalar(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Some(contents) = raw.strip_prefix('"') {
        let mut escaped = false;
        let mut value = String::new();
        for character in contents.chars() {
            if escaped {
                match character {
                    'n' => value.push('\n'),
                    'r' => value.push('\r'),
                    't' => value.push('\t'),
                    '"' => value.push('"'),
                    '\\' => value.push('\\'),
                    other => value.push(other),
                }
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                break;
            } else {
                value.push(character);
            }
        }
        return Some(value);
    }
    if let Some(contents) = raw.strip_prefix('\'') {
        return contents.split('\'').next().map(str::to_owned);
    }
    if raw.starts_with('[') {
        let inner = raw.trim_start_matches('[').trim_end_matches(']');
        return parse_toml_scalar(inner.trim().split(',').next()?);
    }
    None
}

fn cargo_build_value(contents: &str, key: &str) -> Result<Option<String>, String> {
    let mut in_build_section = false;
    let mut in_root_section = true;
    let dotted_key = format!("build.{key}");
    for raw_line in contents.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_build_section = line == "[build]";
            in_root_section = false;
            continue;
        }
        let Some((name, raw_value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if (in_build_section && name == key) || (in_root_section && name == dotted_key) {
            let raw_value = raw_value.trim();
            if key == "target" && raw_value.starts_with('[') && raw_value.contains(',') {
                return Err("multiple Cargo [build] target values are unsupported for a managed server build".to_owned());
            }
            return parse_toml_scalar(raw_value)
                .map(Some)
                .ok_or_else(|| format!("unsupported Cargo [build] {key} value: {raw_value}"));
        }
    }
    Ok(None)
}
fn cargo_config_value_in_directory(
    directory: &Path,
    is_cargo_home: bool,
    key: &str,
    read: &mut impl FnMut(&Path) -> Option<String>,
) -> Result<Option<(String, PathBuf)>, String> {
    let cargo_dir = if is_cargo_home {
        directory.to_path_buf()
    } else {
        directory.join(".cargo")
    };
    let legacy = cargo_dir.join("config");
    let modern = cargo_dir.join("config.toml");
    let contents = read(&legacy).or_else(|| read(&modern));
    let base = if is_cargo_home {
        directory.parent().unwrap_or(directory)
    } else {
        directory
    };
    contents.map_or(Ok(None), |contents| {
        cargo_build_value(&contents, key)
            .map(|value| value.map(|value| (value, base.to_path_buf())))
    })
}

fn read_cargo_config_value_with(
    invocation_root: &Path,
    cargo_home: Option<&Path>,
    key: &str,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> Result<Option<(String, PathBuf)>, String> {
    let mut seen = std::collections::HashSet::new();
    for directory in invocation_root.ancestors() {
        if seen.insert(directory.to_path_buf())
            && let Some(value) = cargo_config_value_in_directory(directory, false, key, &mut read)?
        {
            return Ok(Some(value));
        }
    }
    if let Some(cargo_home) = cargo_home
        && seen.insert(cargo_home.to_path_buf())
        && let Some(value) = cargo_config_value_in_directory(cargo_home, true, key, &mut read)?
    {
        return Ok(Some(value));
    }
    Ok(None)
}
fn default_cargo_home() -> Option<PathBuf> {
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(cargo_home));
    }
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| {
        let drive = std::env::var_os("HOMEDRIVE")?;
        let path = std::env::var_os("HOMEPATH")?;
        let mut home = PathBuf::from(drive);
        home.push(path);
        Some(home.into_os_string())
    });
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME");
    home.map(|home| PathBuf::from(home).join(".cargo"))
}
fn read_cargo_build_configuration_with(
    invocation_root: &Path,
    cargo_home: Option<&Path>,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> Result<CargoBuildConfiguration, String> {
    let target_dir_entry =
        read_cargo_config_value_with(invocation_root, cargo_home, "target-dir", &mut read)?;
    let (target_dir, target_dir_base) = target_dir_entry.map_or((None, None), |(value, base)| {
        let target_dir = PathBuf::from(value);
        if target_dir.is_absolute() {
            (Some(target_dir), None)
        } else {
            (Some(target_dir), Some(base))
        }
    });
    let target_triple =
        read_cargo_config_value_with(invocation_root, cargo_home, "target", &mut read)?
            .map(|(value, _)| value)
            .filter(|value| !value.trim().is_empty());
    Ok(CargoBuildConfiguration {
        target_dir,
        target_dir_base,
        target_triple,
    })
}
fn read_cargo_build_configuration(
    invocation_root: &Path,
) -> Result<CargoBuildConfiguration, String> {
    let cargo_home =
        default_cargo_home().map(|path| absolute_configured_target_dir(invocation_root, &path));
    read_cargo_build_configuration_with(invocation_root, cargo_home.as_deref(), |path| {
        std::fs::read_to_string(path).ok()
    })
}
fn absolute_configured_target_dir(workspace_root: &Path, target_dir: &Path) -> PathBuf {
    if target_dir.is_absolute() {
        target_dir.to_path_buf()
    } else {
        workspace_root.join(target_dir)
    }
}

pub(super) fn ambiguous_build_context(detail: impl Into<String>) -> LocalServerError {
    LocalServerError::ServerBuildContextAmbiguous {
        detail: detail.into(),
    }
}

fn explicit_target_from_process_args() -> Option<OsString> {
    let mut args = std::env::args_os().skip(1);
    while let Some(argument) = args.next() {
        if argument == OsStr::new("--target") {
            return args.next();
        }
        let text = argument.to_string_lossy();
        if let Some(target) = text.strip_prefix("--target=") {
            return Some(OsString::from(target));
        }
    }
    None
}

fn client_layout_target_triple_with(
    current_exe: &Path,
    target_dir: &Path,
    profile: ServerBuildProfile,
    is_target: &mut impl FnMut(&str) -> bool,
) -> Option<Option<String>> {
    let relative = current_exe.strip_prefix(target_dir).ok()?;
    let components = relative
        .components()
        .map(|component| component.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?;
    let expected_exe = if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    };
    match components.as_slice() {
        [profile_name, executable]
            if *profile_name == profile.as_cargo_name() && *executable == expected_exe =>
        {
            Some(None)
        }
        [triple, profile_name, executable]
            if *profile_name == profile.as_cargo_name()
                && *executable == expected_exe
                && is_target(triple) =>
        {
            Some(Some((*triple).to_owned()))
        }
        _ => None,
    }
}

fn client_layout_target_triple(
    current_exe: &Path,
    target_dir: &Path,
    profile: ServerBuildProfile,
) -> Option<Option<String>> {
    client_layout_target_triple_with(
        current_exe,
        target_dir,
        profile,
        &mut looks_like_target_triple,
    )
}

fn resolve_server_build_context_with_validator(
    current_exe: &Path,
    workspace_root: &Path,
    explicit_target: Option<&OsStr>,
    cargo_target_dir: Option<&OsStr>,
    cargo_build_target: Option<&OsStr>,
    cargo_config: &CargoBuildConfiguration,
    is_target: &mut impl FnMut(&str) -> bool,
) -> Result<Option<ServerBuildContext>, LocalServerError> {
    let expected_name = if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    };
    if current_exe.file_name() != Some(OsStr::new(expected_name)) {
        return Ok(None);
    }

    let profile = match client_profile(current_exe) {
        Some(profile) => profile,
        None => {
            return Err(ambiguous_build_context(format!(
                "client executable '{}' is not in a debug or release profile directory",
                current_exe.display()
            )));
        }
    };

    let configured_target_dir = if let Some(target_dir) = cargo_target_dir {
        Some(absolute_configured_target_dir(
            workspace_root,
            &PathBuf::from(target_dir),
        ))
    } else {
        cargo_config.target_dir.as_deref().map(|target_dir| {
            let base = cargo_config
                .target_dir_base
                .as_deref()
                .unwrap_or(workspace_root);
            absolute_configured_target_dir(base, target_dir)
        })
    };
    let target_dir = match configured_target_dir {
        Some(target_dir) => target_dir,
        None => {
            let workspace_target = workspace_root.join("target");
            if current_exe.starts_with(&workspace_target) {
                workspace_target
            } else if let Some((target_dir, _)) =
                client_target_dir_with(current_exe, None, Some(workspace_root))
            {
                target_dir
            } else {
                return Err(ambiguous_build_context(format!(
                    "client executable '{}' is outside a verified Cargo target root",
                    current_exe.display()
                )));
            }
        }
    };

    if !current_exe.starts_with(&target_dir) {
        return Err(ambiguous_build_context(format!(
            "configured Cargo target root '{}' does not contain client executable '{}'",
            target_dir.display(),
            current_exe.display()
        )));
    }
    let layout_target = client_layout_target_triple_with(current_exe, &target_dir, profile, is_target)
        .ok_or_else(|| {
            ambiguous_build_context(format!(
                "client executable '{}' does not match the native or target-triple layout beneath Cargo target root '{}'",
                current_exe.display(),
                target_dir.display()
            ))
        })?;

    let configured_target = explicit_target
        .filter(|value| !value.is_empty())
        .or_else(|| cargo_build_target.filter(|value| !value.is_empty()))
        .or_else(|| cargo_config.target_triple.as_deref().map(OsStr::new));
    let target_triple = if let Some(configured_target) = configured_target {
        let configured_target = configured_target
            .to_str()
            .ok_or_else(|| ambiguous_build_context("configured Rust target is not valid UTF-8"))?;
        if !is_target(configured_target) {
            return Err(ambiguous_build_context(format!(
                "configured Rust target '{configured_target}' is not verified by rustc"
            )));
        }
        if layout_target.as_deref() != Some(configured_target) {
            return Err(ambiguous_build_context(format!(
                "configured Rust target '{configured_target}' does not match client layout beneath '{}'",
                target_dir.display()
            )));
        }
        Some(configured_target.to_owned())
    } else {
        layout_target
    };

    Ok(Some(ServerBuildContext {
        target_dir,
        profile,
        target_triple,
    }))
}

pub(super) fn resolve_server_build_context_with(
    current_exe: &Path,
    workspace_root: &Path,
    explicit_target: Option<&OsStr>,
    cargo_target_dir: Option<&OsStr>,
    cargo_build_target: Option<&OsStr>,
    cargo_config: &CargoBuildConfiguration,
) -> Result<Option<ServerBuildContext>, LocalServerError> {
    resolve_server_build_context_with_validator(
        current_exe,
        workspace_root,
        explicit_target,
        cargo_target_dir,
        cargo_build_target,
        cargo_config,
        &mut looks_like_target_triple,
    )
}

pub(super) struct ServerBuildContextConfigInputs<'a> {
    pub(super) current_exe: &'a Path,
    pub(super) invocation_root: &'a Path,
    pub(super) explicit_target: Option<&'a OsStr>,
    pub(super) cargo_target_dir: Option<&'a OsStr>,
    pub(super) cargo_build_target: Option<&'a OsStr>,
    pub(super) cargo_home: Option<&'a Path>,
}

pub(super) fn resolve_server_build_context_with_config_reader(
    inputs: ServerBuildContextConfigInputs<'_>,
    read: impl FnMut(&Path) -> Option<String>,
    is_target: &mut impl FnMut(&str) -> bool,
) -> Result<Option<ServerBuildContext>, LocalServerError> {
    let ServerBuildContextConfigInputs {
        current_exe,
        invocation_root,
        explicit_target,
        cargo_target_dir,
        cargo_build_target,
        cargo_home,
    } = inputs;
    let config = read_cargo_build_configuration_with(invocation_root, cargo_home, read)
        .map_err(ambiguous_build_context)?;
    resolve_server_build_context_with_validator(
        current_exe,
        invocation_root,
        explicit_target,
        cargo_target_dir,
        cargo_build_target,
        &config,
        is_target,
    )
}

pub fn resolve_server_build_context(
    current_exe: &Path,
) -> Result<Option<ServerBuildContext>, LocalServerError> {
    let Some(workspace_root) = cargo_workspace_root() else {
        return Ok(None);
    };
    let cargo_home =
        default_cargo_home().map(|path| absolute_configured_target_dir(&workspace_root, &path));
    resolve_server_build_context_with_config_reader(
        ServerBuildContextConfigInputs {
            current_exe,
            invocation_root: &workspace_root,
            explicit_target: explicit_target_from_process_args().as_deref(),
            cargo_target_dir: std::env::var_os("CARGO_TARGET_DIR").as_deref(),
            cargo_build_target: std::env::var_os("CARGO_BUILD_TARGET").as_deref(),
            cargo_home: cargo_home.as_deref(),
        },
        |path| std::fs::read_to_string(path).ok(),
        &mut looks_like_target_triple,
    )
}
pub(super) fn client_target_dir_with(
    current_exe: &Path,
    cargo_target_dir: Option<&OsStr>,
    workspace_root: Option<&Path>,
) -> Option<(PathBuf, bool)> {
    let expected_name = if cfg!(windows) {
        "qf-client.exe"
    } else {
        "qf-client"
    };
    if current_exe.file_name()? != OsStr::new(expected_name) {
        return None;
    }
    let profile = client_profile(current_exe)?;
    let release = profile == ServerBuildProfile::Release;
    let inferred_workspace_root = if workspace_root.is_none() {
        cargo_workspace_root()
    } else {
        None
    };
    let workspace_root = workspace_root.or(inferred_workspace_root.as_deref());

    if let Some(target_dir) = cargo_target_dir {
        let target_dir = if Path::new(target_dir).is_absolute() {
            PathBuf::from(target_dir)
        } else {
            workspace_root?.join(Path::new(target_dir))
        };
        return client_layout_target_triple(current_exe, &target_dir, profile)
            .map(|_| (target_dir, release));
    }

    if let Some(workspace_root) = workspace_root {
        let target_dir = workspace_root.join("target");
        if client_layout_target_triple(current_exe, &target_dir, profile).is_some() {
            return Some((target_dir, release));
        }
    }

    let profile_dir = current_exe.parent()?;
    let container = profile_dir.parent()?;
    let container_name = container.file_name()?.to_str()?;
    let target_dir = if container_name == "target" {
        container.to_path_buf()
    } else if looks_like_target_triple(container_name)
        && container.parent()?.file_name() == Some(OsStr::new("target"))
    {
        container.parent()?.to_path_buf()
    } else {
        return None;
    };
    client_layout_target_triple(current_exe, &target_dir, profile).map(|_| (target_dir, release))
}

fn cargo_workspace_root() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
    (root.join("Cargo.toml").is_file()
        && root
            .join("rust")
            .join("qf-server")
            .join("Cargo.toml")
            .is_file())
    .then(|| root.to_path_buf())
}

pub(super) fn server_build_command(context: &ServerBuildContext, workspace_root: &Path) -> Command {
    let manifest = workspace_root.join("Cargo.toml");
    let mut command = Command::new("cargo");
    command
        .current_dir(workspace_root)
        .arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--bin")
        .arg("qf-server")
        .env("CARGO_TARGET_DIR", &context.target_dir)
        .stdin(Stdio::null());
    if let Some(triple) = &context.target_triple {
        command.arg("--target").arg(triple);
    }
    if context.profile == ServerBuildProfile::Release {
        command.arg("--release");
    }
    apply_managed_process_creation_flags(&mut command);
    command
}

pub(super) fn supervise_server_build_child(
    child: OwnedProcessChild,
    cancelled: &AtomicBool,
) -> Result<(), LocalServerError> {
    let mut cleanup = ChildCleanupGuard::from_owned(child);
    let deadline = Instant::now() + SERVER_BUILD_TIMEOUT;
    loop {
        if cancelled.load(Ordering::Acquire) {
            let cleanup_detail = cleanup
                .take()
                .and_then(|child| reap_owned_process(child).err());
            return Err(LocalServerError::StartupCancelled { cleanup_detail });
        }
        let status = match cleanup
            .child_mut()
            .expect("cargo child remains supervised until it exits")
            .try_wait()
        {
            Ok(Some(status)) => status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let cleanup_detail = cleanup
                        .take()
                        .and_then(|child| reap_owned_process(child).err());
                    return Err(LocalServerError::ServerBuildTimeout {
                        timeout: SERVER_BUILD_TIMEOUT,
                        cleanup_detail,
                    });
                }
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(error) => {
                let cleanup_detail = cleanup
                    .take()
                    .and_then(|child| reap_owned_process(child).err());
                let detail = cleanup_detail.map_or_else(
                    || format!("could not supervise cargo: {error}"),
                    |cleanup| format!("could not supervise cargo: {error}; cleanup: {cleanup}"),
                );
                return Err(LocalServerError::ServerBuildFailed { detail });
            }
        };

        if !status.success() {
            let cleanup_detail = cleanup
                .take()
                .and_then(|child| reap_owned_process(child).err());
            let detail = cleanup_detail.map_or_else(
                || format!("cargo exited with {status}"),
                |cleanup| format!("cargo exited with {status}; cleanup: {cleanup}"),
            );
            return Err(LocalServerError::ServerBuildFailed { detail });
        }
        if let Some(detail) = cleanup
            .take()
            .and_then(|child| reap_owned_process(child).err())
        {
            return Err(LocalServerError::ServerBuildFailed {
                detail: format!("cargo completed but process-tree cleanup failed: {detail}"),
            });
        }
        return Ok(());
    }
}
fn build_server_binary_for_context(
    context: &ServerBuildContext,
    workspace_root: &Path,
    cancelled: &AtomicBool,
    process_slot: &StartupProcessSlot,
) -> Result<PathBuf, LocalServerError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(LocalServerError::StartupCancelled {
            cleanup_detail: None,
        });
    }
    let mut command = server_build_command(context, workspace_root);
    let child = match spawn_managed_child(&mut command, process_slot) {
        Ok(child) => child,
        Err(detail) if cancelled.load(Ordering::Acquire) => {
            return Err(LocalServerError::StartupCancelled {
                cleanup_detail: Some(detail),
            });
        }
        Err(detail) => {
            return Err(LocalServerError::ServerBuildFailed {
                detail: format!("could not start supervised cargo: {detail}"),
            });
        }
    };
    supervise_server_build_child(child, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(LocalServerError::StartupCancelled {
            cleanup_detail: None,
        });
    }

    let executable = context.output_path(server_name());
    if !is_regular_file(&executable) {
        return Err(LocalServerError::ServerBuildFailed {
            detail: format!(
                "cargo succeeded but '{}' was not created as a regular file: {}",
                executable.display(),
                file_metadata_error(&executable)
            ),
        });
    }
    Ok(executable)
}
fn build_server_binary(
    target_dir: &Path,
    release: bool,
    workspace_root: &Path,
    cancelled: &AtomicBool,
    process_slot: &StartupProcessSlot,
) -> Result<PathBuf, LocalServerError> {
    let context = ServerBuildContext {
        target_dir: target_dir.to_path_buf(),
        profile: if release {
            ServerBuildProfile::Release
        } else {
            ServerBuildProfile::Debug
        },
        target_triple: None,
    };
    build_server_binary_for_context(&context, workspace_root, cancelled, process_slot)
}
pub(super) struct ServerBinaryResolution {
    pub(super) executable: PathBuf,
    pub(super) built_on_demand: bool,
}

fn verified_server_build_context(
    context_resolver: &mut impl FnMut(
        &Path,
        &Path,
    ) -> Result<Option<ServerBuildContext>, LocalServerError>,
    current_exe: &Path,
    workspace_root: &Path,
    sibling: &Path,
    sibling_state: &str,
) -> Result<ServerBuildContext, LocalServerError> {
    context_resolver(current_exe, workspace_root)?.ok_or_else(|| {
        ambiguous_build_context(format!(
            "{sibling_state} '{}' cannot be matched to a verified workspace build context",
            sibling.display()
        ))
    })
}
struct ServerBinaryFallbackInputs<'a> {
    explicit: Option<&'a Path>,
    env_server_bin: Option<&'a OsStr>,
    current_exe: Option<&'a Path>,
    path_value: Option<&'a OsStr>,
    cancelled: &'a AtomicBool,
    process_slot: &'a StartupProcessSlot,
}

fn resolve_server_binary_with_fallback_cancellable_impl(
    inputs: ServerBinaryFallbackInputs<'_>,
    mut context_resolver: impl FnMut(
        &Path,
        &Path,
    ) -> Result<Option<ServerBuildContext>, LocalServerError>,
    mut build_resolver: impl FnMut(
        &ServerBuildContext,
        &Path,
        &AtomicBool,
        &StartupProcessSlot,
    ) -> Result<PathBuf, LocalServerError>,
) -> Result<ServerBinaryResolution, LocalServerError> {
    let ServerBinaryFallbackInputs {
        explicit,
        env_server_bin,
        current_exe,
        path_value,
        cancelled,
        process_slot,
    } = inputs;
    if cancelled.load(Ordering::Acquire) {
        return Err(LocalServerError::StartupCancelled {
            cleanup_detail: None,
        });
    }
    if let Some(explicit) = explicit {
        let detail = file_metadata_error(explicit);
        if detail.is_empty() {
            return Ok(ServerBinaryResolution {
                executable: explicit.to_path_buf(),
                built_on_demand: false,
            });
        }
        return Err(LocalServerError::ExplicitBinaryNotFile {
            path: explicit.to_path_buf(),
            detail,
        });
    }

    if let Some(env_server_bin) = env_server_bin
        && !env_server_bin.is_empty()
    {
        let path = PathBuf::from(env_server_bin);
        let detail = file_metadata_error(&path);
        if detail.is_empty() {
            return Ok(ServerBinaryResolution {
                executable: path,
                built_on_demand: false,
            });
        }
        return Err(LocalServerError::EnvironmentBinaryNotFile { path, detail });
    }

    let name = server_name();
    let mut context_ambiguity = None;
    if let Some(current_exe) = current_exe
        && let Some(parent) = current_exe.parent()
    {
        let sibling = parent.join(name);
        match std::fs::metadata(&sibling) {
            Ok(metadata) if metadata.is_file() => match std::fs::metadata(current_exe) {
                Ok(client_metadata) if client_metadata.is_file() => {
                    let sibling_modified = metadata.modified().map_err(|error| {
                        LocalServerError::SiblingMetadataFailed {
                            path: sibling.clone(),
                            detail: error.to_string(),
                        }
                    })?;
                    let client_modified = client_metadata.modified().map_err(|error| {
                        LocalServerError::ClientMetadataFailed {
                            path: current_exe.to_path_buf(),
                            detail: error.to_string(),
                        }
                    })?;
                    if sibling_modified < client_modified {
                        if let Some(workspace_root) = cargo_workspace_root() {
                            let context = verified_server_build_context(
                                &mut context_resolver,
                                current_exe,
                                &workspace_root,
                                &sibling,
                                "old developer sibling",
                            );
                            match context {
                                Ok(context) => {
                                    let executable = build_resolver(
                                        &context,
                                        &workspace_root,
                                        cancelled,
                                        process_slot,
                                    )?;
                                    return Ok(ServerBinaryResolution {
                                        executable,
                                        built_on_demand: true,
                                    });
                                }
                                Err(
                                    error @ LocalServerError::ServerBuildContextAmbiguous { .. },
                                ) => {
                                    context_ambiguity = Some(error);
                                }
                                Err(error) => return Err(error),
                            }
                        }
                    } else {
                        return Ok(ServerBinaryResolution {
                            executable: sibling,
                            built_on_demand: false,
                        });
                    }
                }
                Ok(_) => {
                    return Ok(ServerBinaryResolution {
                        executable: sibling,
                        built_on_demand: false,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(LocalServerError::ClientMetadataFailed {
                        path: current_exe.to_path_buf(),
                        detail: error.to_string(),
                    });
                }
            },
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::metadata(current_exe) {
                    Ok(metadata) if metadata.is_file() => {
                        if let Some(workspace_root) = cargo_workspace_root() {
                            let context = verified_server_build_context(
                                &mut context_resolver,
                                current_exe,
                                &workspace_root,
                                &sibling,
                                "missing developer sibling",
                            );
                            match context {
                                Ok(context) => {
                                    let executable = build_resolver(
                                        &context,
                                        &workspace_root,
                                        cancelled,
                                        process_slot,
                                    )?;
                                    return Ok(ServerBinaryResolution {
                                        executable,
                                        built_on_demand: true,
                                    });
                                }
                                Err(
                                    error @ LocalServerError::ServerBuildContextAmbiguous { .. },
                                ) => {
                                    context_ambiguity = Some(error);
                                }
                                Err(error) => return Err(error),
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(LocalServerError::ClientMetadataFailed {
                            path: current_exe.to_path_buf(),
                            detail: error.to_string(),
                        });
                    }
                }
            }
            Err(error) => {
                return Err(LocalServerError::SiblingMetadataFailed {
                    path: sibling,
                    detail: error.to_string(),
                });
            }
        }
    }

    let fallback = if context_ambiguity.is_some() {
        resolve_server_binary_with(explicit, env_server_bin, None, path_value)
    } else {
        resolve_server_binary_with(explicit, env_server_bin, current_exe, path_value)
    };
    match fallback {
        Ok(executable) => Ok(ServerBinaryResolution {
            executable,
            built_on_demand: false,
        }),
        Err(error) => Err(context_ambiguity.unwrap_or(error)),
    }
}

#[cfg(test)]
pub(super) fn resolve_server_binary_with_fallback_impl(
    explicit: Option<&Path>,
    env_server_bin: Option<&OsStr>,
    current_exe: Option<&Path>,
    path_value: Option<&OsStr>,
    context_resolver: impl FnMut(&Path, &Path) -> Result<Option<ServerBuildContext>, LocalServerError>,
    mut build_resolver: impl FnMut(&ServerBuildContext, &Path) -> Result<PathBuf, LocalServerError>,
) -> Result<ServerBinaryResolution, LocalServerError> {
    let not_cancelled = AtomicBool::new(false);
    let process_slot = StartupProcessSlot::new();
    resolve_server_binary_with_fallback_cancellable_impl(
        ServerBinaryFallbackInputs {
            explicit,
            env_server_bin,
            current_exe,
            path_value,
            cancelled: &not_cancelled,
            process_slot: &process_slot,
        },
        context_resolver,
        |context, workspace, _, _| build_resolver(context, workspace),
    )
}
#[cfg(test)]
pub(super) fn resolve_server_binary_with_fallback(
    explicit: Option<&Path>,
    env_server_bin: Option<&OsStr>,
    current_exe: Option<&Path>,
    path_value: Option<&OsStr>,
) -> Result<ServerBinaryResolution, LocalServerError> {
    let not_cancelled = AtomicBool::new(false);
    let process_slot = StartupProcessSlot::new();
    resolve_server_binary_with_fallback_cancellable(
        explicit,
        env_server_bin,
        current_exe,
        path_value,
        &not_cancelled,
        &process_slot,
    )
}

fn resolve_server_binary_with_fallback_cancellable(
    explicit: Option<&Path>,
    env_server_bin: Option<&OsStr>,
    current_exe: Option<&Path>,
    path_value: Option<&OsStr>,
    cancelled: &AtomicBool,
    process_slot: &StartupProcessSlot,
) -> Result<ServerBinaryResolution, LocalServerError> {
    resolve_server_binary_with_fallback_cancellable_impl(
        ServerBinaryFallbackInputs {
            explicit,
            env_server_bin,
            current_exe,
            path_value,
            cancelled,
            process_slot,
        },
        |current_exe, workspace_root| {
            let cargo_config =
                read_cargo_build_configuration(workspace_root).map_err(ambiguous_build_context)?;
            resolve_server_build_context_with(
                current_exe,
                workspace_root,
                explicit_target_from_process_args().as_deref(),
                std::env::var_os("CARGO_TARGET_DIR").as_deref(),
                std::env::var_os("CARGO_BUILD_TARGET").as_deref(),
                &cargo_config,
            )
        },
        |context, workspace, cancelled, process_slot| {
            if context.target_triple.is_none() {
                build_server_binary(
                    &context.target_dir,
                    context.profile == ServerBuildProfile::Release,
                    workspace,
                    cancelled,
                    process_slot,
                )
            } else {
                build_server_binary_for_context(context, workspace, cancelled, process_slot)
            }
        },
    )
}

pub(super) fn resolve_server_binary_for_current_process(
    explicit: Option<&Path>,
    cancelled: &AtomicBool,
    process_slot: &StartupProcessSlot,
) -> Result<ServerBinaryResolution, LocalServerError> {
    let env_server_bin = std::env::var_os("QF_SERVER_BIN");
    let current_exe = std::env::current_exe().ok();
    let path_value = std::env::var_os("PATH");
    resolve_server_binary_with_fallback_cancellable(
        explicit,
        env_server_bin.as_deref(),
        current_exe.as_deref(),
        path_value.as_deref(),
        cancelled,
        process_slot,
    )
}
pub(super) fn resolve_server_binary_with(
    explicit: Option<&Path>,
    env_server_bin: Option<&OsStr>,
    current_exe: Option<&Path>,
    path_value: Option<&OsStr>,
) -> Result<PathBuf, LocalServerError> {
    if let Some(explicit) = explicit {
        let detail = file_metadata_error(explicit);
        if detail.is_empty() {
            return Ok(explicit.to_path_buf());
        }
        return Err(LocalServerError::ExplicitBinaryNotFile {
            path: explicit.to_path_buf(),
            detail,
        });
    }

    if let Some(env_server_bin) = env_server_bin
        && !env_server_bin.is_empty()
    {
        let path = PathBuf::from(env_server_bin);
        let detail = file_metadata_error(&path);
        if detail.is_empty() {
            return Ok(path);
        }
        return Err(LocalServerError::EnvironmentBinaryNotFile { path, detail });
    }

    let name = server_name();
    let mut searched = Vec::new();
    if let Some(executable) = current_exe
        && let Some(parent) = executable.parent()
    {
        let sibling = parent.join(name);
        searched.push(sibling.clone());
        if is_regular_file(&sibling) {
            return Ok(sibling);
        }
    }

    if let Some(path_value) = path_value {
        for directory in std::env::split_paths(path_value) {
            let candidate = directory.join(name);
            searched.push(candidate.clone());
            if is_regular_file(&candidate) {
                return Ok(candidate);
            }
        }
    }

    Err(LocalServerError::BinaryNotFound {
        server_name: name.to_owned(),
        searched,
    })
}

/// Resolves the local server executable, building it for eligible workspace launches.
///
/// Resolution is explicit path, non-empty `QF_SERVER_BIN`, executable sibling, then `PATH`.
/// Only when all are absent does a client in this source workspace's debug/release target
/// directory build the server on demand. Invalid explicit or environment paths fail immediately.
pub fn resolve_server_binary(explicit: Option<&Path>) -> Result<PathBuf, LocalServerError> {
    resolve_server_binary_for_current_process(
        explicit,
        &AtomicBool::new(false),
        &StartupProcessSlot::new(),
    )
    .map(|resolution| resolution.executable)
}
