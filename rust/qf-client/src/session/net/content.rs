//! Server content contracts, validation, and verified client content.

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use qf_content::assets::{AssetManager, AssetReference};
use qf_protocol::messages::GametypeWire;
use qf_protocol::{ClientId, SessionToken, SlotId, SpawnCount};
use qf_sim::entities::MapSpawnFilter;

use crate::content::LoadedMap;
use crate::session::types::{AudioInitData, GametypeKind};
const MAX_PAK_SIZE: u64 = 256 * 1024 * 1024;

/// The immutable server content contract received in the reliable ServerData message.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerContentSpec {
    /// Server spawn/session generation.
    pub spawn_count: SpawnCount,
    /// Requested gametype.
    pub gametype: GametypeWire,
    /// Server content policy flags.
    pub flags: qf_protocol::ServerFlags,
    /// Stable map name.
    pub map_name: String,
    /// VFS BSP entry for the map.
    pub map_entry: String,
    /// SHA-256 digest of the BSP bytes.
    pub map_sha256: [u8; 32],
    /// Server-declared content archive manifest.
    pub content_manifest: Vec<qf_protocol::PakDescriptor>,
    /// Optional base URL for missing content downloads.
    pub content_http_url: Option<String>,
    /// Initial server key/value information.
    pub server_info: Vec<(String, String)>,
    /// Maximum number of client slots.
    pub max_clients: u8,
    /// Authoritative local-player slot.
    pub local_slot: SlotId,
    /// Generic gametype option schema.
    pub options_schema: Vec<qf_protocol::GametypeOptionDef>,
}

/// Failure while validating or loading server-selected content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContentError {
    /// A required archive is not present after downloads complete.
    MissingPack(String),
    /// An archive with the manifest digest has an inconsistent size or identity.
    WrongPack(String),
    /// The map could not be loaded from the VFS or preloaded map.
    MapLoad(String),
    /// The map entry/name/digest differs from the server contract.
    MapHashMismatch,
    /// A verification witness was replayed against a different content contract.
    StaleWitness,
    /// Invalid or unsafe content metadata.
    InvalidSpec(String),
}

impl fmt::Display for ContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPack(name) => write!(f, "required pack is missing: {name}"),
            Self::WrongPack(name) => write!(f, "pack does not match the manifest: {name}"),
            Self::MapLoad(message) => write!(f, "map loading failed: {message}"),
            Self::MapHashMismatch => f.write_str("loaded BSP does not match the server map digest"),
            Self::StaleWitness => f.write_str("verified content belongs to a different session"),
            Self::InvalidSpec(message) => write!(f, "invalid server content spec: {message}"),
        }
    }
}

impl Error for ContentError {}

/// A content proof bound to a specific client, token, spawn and complete server spec.
pub struct VerifiedClientContent {
    pub(super) client_id: ClientId,
    pub(super) token: SessionToken,
    pub(super) spec: ServerContentSpec,
    pub(super) map: Arc<LoadedMap>,
    pub(super) assets: Arc<AssetManager>,
    pub(super) audio: AudioInitData,
    pub(super) entity_assets: Vec<qf_sim::entities::EntityAssetRequirements>,
    pub(super) gametype: GametypeKind,
    pub(super) candidate_lump_indices: Vec<usize>,
}

pub(super) fn normalize_map_entry(entry: &str) -> String {
    entry
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_lowercase()
}

fn validate_safe_map_entry(entry: &str) -> Result<String, String> {
    let normalized = normalize_map_entry(entry);
    let map_stem = normalized
        .rsplit('/')
        .next()
        .and_then(|filename| filename.strip_suffix(".bsp"));
    let safe = normalized.starts_with("maps/")
        && normalized.ends_with(".bsp")
        && !normalized
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        && !normalized.bytes().any(|byte| byte.is_ascii_control())
        && map_stem.is_some_and(|stem| {
            !stem.is_empty()
                && stem != "."
                && stem != ".."
                && !stem
                    .chars()
                    .any(|character| character.is_whitespace() || character.is_control())
        });
    if !safe {
        return Err("unsafe map entry".into());
    }
    Ok(normalized)
}

pub(super) fn map_matches_server_spec(map: &LoadedMap, spec: &ServerContentSpec) -> bool {
    let normalized_map_entry = normalize_map_entry(&map.identity.entry);
    let normalized_spec_entry = normalize_map_entry(&spec.map_entry);
    let normalized_name_entry = normalize_map_entry(&format!("maps/{}.bsp", spec.map_name));
    let canonical_client_name = Path::new(&normalized_map_entry).file_stem();
    let canonical_spec_entry_name = Path::new(&normalized_spec_entry).file_stem();
    let canonical_spec_name = Path::new(&normalized_name_entry).file_stem();

    canonical_client_name.is_some_and(|client_name| {
        canonical_spec_entry_name == Some(client_name) && canonical_spec_name == Some(client_name)
    }) && normalized_map_entry == normalized_spec_entry
        && Path::new(&map.identity.entry).file_stem() == Some(OsStr::new(&map.identity.name))
        && map.identity.sha256 == spec.map_sha256
}

/// Verifies mounted archives and map bytes, then freezes content into a session witness.
pub fn verify_server_content(
    spec: &ServerContentSpec,
    client_id: ClientId,
    token: SessionToken,
    mut assets: AssetManager,
    preloaded: Option<LoadedMap>,
) -> Result<VerifiedClientContent, ContentError> {
    validate_content_spec(spec)?;
    let mut spec = spec.clone();
    spec.map_entry = normalize_map_entry(&spec.map_entry);
    let gametype = match &spec.gametype {
        GametypeWire::Bomb => GametypeKind::Bomb,
        GametypeWire::Freeplay => GametypeKind::Freeplay,
        GametypeWire::Custom(name) => GametypeKind::Custom(name.clone()),
    };

    let allowed: Vec<[u8; 32]> = spec.content_manifest.iter().map(|pak| pak.sha256).collect();
    assets.set_pure_paks(spec.flags.pure.then_some(allowed.as_slice()));

    for descriptor in &spec.content_manifest {
        let mounted = assets.vfs().pak_by_sha256(&descriptor.sha256);
        if let Some(pak) = mounted {
            if pak.size_bytes != descriptor.size_bytes {
                return Err(ContentError::WrongPack(descriptor.pak_name.clone()));
            }
        } else if spec.flags.pure || descriptor.required {
            return Err(ContentError::MissingPack(descriptor.pak_name.clone()));
        }
    }

    let map_matches = |map: &LoadedMap| map_matches_server_spec(map, &spec);
    let mut saw_mismatched_candidate = false;
    let mut load_error: Option<String> = None;
    let map = if spec.flags.pure {
        let map = LoadedMap::from_vfs(assets.vfs(), &spec.map_entry, None)
            .map_err(ContentError::MapLoad)?;
        if !map_matches(&map) {
            return Err(ContentError::MapHashMismatch);
        }
        map
    } else {
        let mut map = match preloaded {
            Some(candidate) if map_matches(&candidate) => Some(candidate),
            Some(_) => {
                saw_mismatched_candidate = true;
                None
            }
            None => None,
        };
        if map.is_none() {
            for descriptor in spec.content_manifest.iter().rev() {
                let Some(mounted) = assets.vfs().pak_by_sha256(&descriptor.sha256) else {
                    continue;
                };
                let map_path = mounted.path.clone();
                // Resolve by the manifest digest instead of whichever same-name pack is mounted last.
                let only_manifest_pak = [descriptor.sha256];
                assets.set_pure_paks(Some(&only_manifest_pak));
                let candidate = LoadedMap::from_vfs(assets.vfs(), &spec.map_entry, Some(map_path));
                assets.set_pure_paks(None);
                match candidate {
                    Ok(candidate) if map_matches(&candidate) => {
                        map = Some(candidate);
                        break;
                    }
                    Ok(_) => saw_mismatched_candidate = true,
                    Err(error) => load_error = Some(error),
                }
            }
        }
        if map.is_none() {
            match LoadedMap::from_vfs(assets.vfs(), &spec.map_entry, None) {
                Ok(candidate) if map_matches(&candidate) => map = Some(candidate),
                Ok(_) => saw_mismatched_candidate = true,
                Err(error) => load_error = Some(error),
            }
        }
        match map {
            Some(map) => map,
            None if saw_mismatched_candidate => return Err(ContentError::MapHashMismatch),
            None => {
                return Err(ContentError::MapLoad(
                    load_error.unwrap_or_else(|| "no BSP candidate could be loaded".to_owned()),
                ));
            }
        }
    };
    assets.load_shaders();
    let assets = Arc::new(assets);
    let custom_gametype = matches!(&gametype, GametypeKind::Custom(_));
    let mut entities = match &gametype {
        GametypeKind::Bomb => {
            let mut filter = MapSpawnFilter::new("bomb", true, false);
            filter.max_players_in_team = 5;
            map.spawn_filter_entities(&filter)
        }
        GametypeKind::Freeplay => {
            map.spawn_filter_entities(&MapSpawnFilter::new("freeplay", true, true))
        }
        GametypeKind::Custom(_) => map.spawn_custom_candidate_entities(),
    };
    entities.set_asset_manager(Arc::clone(&assets));
    let static_assets: Arc<[AssetReference]> = entities
        .static_asset_references()
        .unwrap_or_else(|| Arc::from(Vec::<AssetReference>::new()));
    // ServerData omits custom spawn filters and ambient state; never invent their audio.
    let audio = AudioInitData {
        assets: Arc::clone(&assets),
        static_assets,
        speaker_sounds: if custom_gametype {
            Vec::new()
        } else {
            entities.speaker_sounds()
        },
        initial_speaker_events: if custom_gametype {
            Vec::new()
        } else {
            entities.initial_speaker_events()
        },
        speaker_warnings: if custom_gametype {
            Vec::new()
        } else {
            entities.speaker_warnings().to_vec()
        },
        mover_specs: if custom_gametype {
            Vec::new()
        } else {
            entities.mover_sound_specs()
        },
    };
    let entity_assets = entities.entity_asset_requirements();
    let candidate_lump_indices = if custom_gametype {
        entity_assets
            .iter()
            .map(|requirements| requirements.lump_index)
            .collect()
    } else {
        Vec::new()
    };
    Ok(VerifiedClientContent {
        client_id,
        token,
        spec: spec.clone(),
        map: Arc::new(map),
        assets,
        audio,
        entity_assets,
        gametype,
        candidate_lump_indices,
    })
}

pub(super) fn validate_content_spec(spec: &ServerContentSpec) -> Result<(), ContentError> {
    if spec.map_name.is_empty()
        || spec.map_name.contains('/')
        || spec.map_name.contains('\\')
        || spec.map_name == "."
        || spec.map_name == ".."
        || spec.map_name.bytes().any(|b| b.is_ascii_control())
    {
        return Err(ContentError::InvalidSpec("unsafe map name".into()));
    }
    validate_safe_map_entry(&spec.map_entry).map_err(ContentError::InvalidSpec)?;
    if spec.max_clients == 0 || spec.local_slot.as_u8() >= spec.max_clients {
        return Err(ContentError::InvalidSpec(
            "local slot exceeds max clients".into(),
        ));
    }
    if spec.content_http_url.as_deref().is_some_and(|url| {
        !url.starts_with("http://")
            || url
                .chars()
                .any(|character| character.is_control() || character.is_whitespace())
    }) {
        return Err(ContentError::InvalidSpec(
            "unsupported content URL; only http:// is allowed".into(),
        ));
    }

    let mut names = BTreeSet::new();
    let mut digests = BTreeSet::new();
    for pak in &spec.content_manifest {
        let name = &pak.pak_name;
        let path = std::path::Path::new(name);
        if name.is_empty()
            || path.file_name().and_then(|part| part.to_str()) != Some(name.as_str())
            || !name.to_ascii_lowercase().ends_with(".pk3")
            || name
                .bytes()
                .any(|b| b.is_ascii_control() || b == b'/' || b == b'\\')
        {
            return Err(ContentError::InvalidSpec(format!(
                "unsafe pack name {name:?}"
            )));
        }
        if pak.size_bytes > MAX_PAK_SIZE {
            return Err(ContentError::InvalidSpec(format!("pack too large: {name}")));
        }
        if !names.insert(name.to_ascii_lowercase()) || !digests.insert(pak.sha256) {
            return Err(ContentError::InvalidSpec(format!("duplicate pack: {name}")));
        }
    }
    Ok(())
}
