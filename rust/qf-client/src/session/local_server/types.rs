//! Public configuration, readiness information, and errors for local-server management.

use crate::session::types::GametypeKind;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// Configuration for spawning a managed local game server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalServerConfig {
    pub map_input: PathBuf,
    pub entry: Option<String>,
    pub game_dirs: Vec<PathBuf>,
    pub gametype: GametypeKind,
    pub bots: u8,
    pub start_match: bool,
    pub server_bin: Option<PathBuf>,
    pub startup_timeout: Duration,
}

/// Parsed result from a successful local-server `READY` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerReadyInfo {
    pub bind_addr: std::net::SocketAddr,
    pub spawn_count: Option<u32>,
    pub map_name: Option<String>,
    pub raw_line: String,
}

/// Errors produced while locating, starting, or managing a local server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalServerError {
    ExplicitBinaryNotFile {
        path: PathBuf,
        detail: String,
    },
    EnvironmentBinaryNotFile {
        path: PathBuf,
        detail: String,
    },
    BinaryNotFound {
        server_name: String,
        searched: Vec<PathBuf>,
    },
    SpawnFailed {
        executable: PathBuf,
        detail: String,
    },
    ServerBuildFailed {
        detail: String,
    },
    ServerBuildContextAmbiguous {
        detail: String,
    },
    SiblingMetadataFailed {
        path: PathBuf,
        detail: String,
    },
    ClientMetadataFailed {
        path: PathBuf,
        detail: String,
    },
    ServerBuildTimeout {
        timeout: Duration,
        cleanup_detail: Option<String>,
    },
    StartupCancelled {
        cleanup_detail: Option<String>,
    },
    ReaderThreadFailed {
        stream: String,
        detail: String,
    },
    StartupFailed {
        exit_code: Option<i32>,
        stderr_tail: String,
    },
    StartupTimeout {
        stderr_tail: String,
    },
    Crashed {
        exit_code: Option<i32>,
        stderr_tail: String,
    },
    CleanupFailed {
        detail: String,
    },
}

impl fmt::Display for LocalServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExplicitBinaryNotFile { path, detail } => write!(
                formatter,
                "explicit server binary '{}' is not a usable file: {}",
                path.display(),
                detail
            ),
            Self::EnvironmentBinaryNotFile { path, detail } => write!(
                formatter,
                "QF_SERVER_BIN '{}' is not a usable file: {}",
                path.display(),
                detail
            ),
            Self::BinaryNotFound {
                server_name,
                searched,
            } => {
                write!(formatter, "could not find {server_name}")?;
                if !searched.is_empty() {
                    write!(formatter, "; searched:")?;
                    for path in searched {
                        write!(formatter, " {}", path.display())?;
                    }
                }
                Ok(())
            }
            Self::SpawnFailed { executable, detail } => write!(
                formatter,
                "failed to spawn local server '{}': {}",
                executable.display(),
                detail
            ),
            Self::ServerBuildFailed { detail } => {
                write!(formatter, "failed to build local qf-server: {detail}")
            }
            Self::ServerBuildContextAmbiguous { detail } => {
                write!(
                    formatter,
                    "could not determine a verified Cargo build context: {detail}"
                )
            }
            Self::SiblingMetadataFailed { path, detail } => write!(
                formatter,
                "could not inspect developer server sibling '{}': {detail}",
                path.display()
            ),
            Self::ClientMetadataFailed { path, detail } => write!(
                formatter,
                "could not inspect developer client executable '{}': {detail}",
                path.display()
            ),
            Self::ServerBuildTimeout {
                timeout,
                cleanup_detail,
            } => {
                write!(
                    formatter,
                    "timed out building local qf-server after {timeout:?}"
                )?;
                if let Some(detail) = cleanup_detail {
                    write!(formatter, "; cargo cleanup: {detail}")?;
                }
                Ok(())
            }
            Self::StartupCancelled { cleanup_detail } => {
                formatter.write_str("startup cancelled")?;
                if let Some(detail) = cleanup_detail {
                    write!(formatter, "; child cleanup: {detail}")?;
                }
                Ok(())
            }
            Self::ReaderThreadFailed { stream, detail } => {
                write!(formatter, "local server {stream} reader failed: {detail}")
            }
            Self::StartupFailed {
                exit_code,
                stderr_tail,
            } => match exit_code {
                Some(code) => write!(
                    formatter,
                    "local server exited before READY (code {code}); stderr: {stderr_tail}"
                ),
                None => write!(
                    formatter,
                    "local server exited before READY (no exit code); stderr: {stderr_tail}"
                ),
            },
            Self::StartupTimeout { stderr_tail } => write!(
                formatter,
                "timed out waiting for local server READY; stderr: {stderr_tail}"
            ),
            Self::Crashed {
                exit_code,
                stderr_tail,
            } => match exit_code {
                Some(code) => write!(
                    formatter,
                    "local server crashed unexpectedly (code {code}); stderr: {stderr_tail}"
                ),
                None => write!(
                    formatter,
                    "local server crashed unexpectedly (no exit code); stderr: {stderr_tail}"
                ),
            },
            Self::CleanupFailed { detail } => {
                write!(formatter, "local server cleanup failed: {detail}")
            }
        }
    }
}

impl std::error::Error for LocalServerError {}
