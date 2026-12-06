use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    net::SocketAddr,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use clap::{ArgAction, Parser, ValueEnum};
use qf_content::{
    assets::AssetManager,
    bsp::{Bsp, read_pk3_bsp},
    sha256::{Sha256, format_hex, sha256_bytes},
    vfs::{MountedPak, Vfs},
};
use qf_protocol::{GametypeWire, S2CReliable, ServerFlags, SlotId, SpawnCount};
use qf_server::{
    KnockbackScales, ServerConfig, ServerMatch,
    bot::{PRACTICE_BOT_SCRIPT, RhaiBotHost},
    gametype::{BOMB_SCRIPT, FREEPLAY_SCRIPT, RhaiGametypeHost},
    http_content::{ContentIndex, HttpContentServer},
    net::{ActiveSessions, NetConfig, ServerCore, UdpServer},
    settings::MatchSettings,
};
use tracing_subscriber::{EnvFilter, prelude::*};

#[derive(Clone, Copy, Debug, ValueEnum)]
enum GameTypeArg {
    Bomb,
    Freeplay,
}

#[derive(Debug, Parser)]
#[command(name = "qf-server", version, about = "Run a QFusion dedicated server")]
struct Args {
    /// A raw BSP file or a PK3 containing one.
    map: PathBuf,
    #[arg(long, default_value = "0.0.0.0:27960")]
    bind: SocketAddr,
    #[arg(long)]
    entry: Option<String>,
    #[arg(long = "game-dir")]
    game_dirs: Vec<PathBuf>,
    #[arg(long, value_enum, default_value = "bomb")]
    gametype: GameTypeArg,
    #[arg(long)]
    gametype_script: Option<PathBuf>,
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=63))]
    bots: Option<u8>,
    #[arg(long, action = ArgAction::SetTrue)]
    enemy: bool,
    #[arg(long)]
    bot_script: Option<PathBuf>,
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
    max_clients: Option<u8>,
    #[arg(long, default_value_t = 125, value_parser = clap::value_parser!(u16).range(1..=125))]
    snapshot_hz: u16,
    #[arg(long)]
    password: Option<String>,
    /// Enable pure mode; MAP must be a PK3 archive.
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "no_pure")]
    pure: bool,
    /// Disable pure mode while still requiring a selected map PK3 on clients.
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "pure")]
    no_pure: bool,
    #[arg(long)]
    cheats: bool,
    #[arg(long)]
    instagib: bool,
    /// Legacy g_knockback_scale applied to all weapon impulses.
    #[arg(long = "g-knockback-scale", allow_negative_numbers = true)]
    knockback_scale: Option<f32>,
    /// Legacy g_self_knockback applied to eligible self-inflicted splash.
    #[arg(long = "g-self-knockback", allow_negative_numbers = true)]
    self_knockback: Option<f32>,
    /// Set a declared match-start cvar, e.g. --cvar g_bomb_roundtime=45.
    #[arg(long = "cvar", value_name = "KEY=VALUE")]
    cvars: Vec<String>,
    #[arg(long)]
    http_bind: Option<SocketAddr>,
    #[arg(long)]
    no_http_content: bool,
    #[arg(long)]
    content_base_url: Option<String>,
    #[arg(long)]
    exit_on_disconnect: bool,
    #[arg(long, default_value_t = 30_000)]
    idle_timeout_ms: u64,
    #[arg(long)]
    start_match: bool,
    #[arg(long, value_name = "FILE")]
    trace: Option<PathBuf>,
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    trace_ticks: Option<u64>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("qf-server: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args = Args::parse();
    validate_args(&args)?;
    let knockback = knockback_scales(&args)?;
    let settings = match_settings(&args, knockback)?;
    let bot_count = args.bots.unwrap_or(if args.enemy { 1 } else { 0 });
    let max_clients = effective_max_clients(args.max_clients, bot_count)?;
    let _trace_guard = init_tracing(args.trace.as_deref())?;

    let mut assets = AssetManager::new();
    mount_content_dirs(&mut assets, &default_game_dirs(), &args.game_dirs)?;

    let map_path = args
        .map
        .canonicalize()
        .map_err(|error| format!("cannot open map {}: {error}", args.map.display()))?;
    let map_is_pk3 = map_path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pk3"));
    let (bsp_bytes, map_entry, selected_map_pak) = if map_is_pk3 {
        let (entry, selected_bytes) = read_pk3_bsp(&map_path, args.entry.as_deref())
            .map_err(|error| format!("cannot read BSP from {}: {error}", map_path.display()))?;
        assets
            .mount_pk3(&map_path)
            .map_err(|error| format!("cannot mount map PK3 {}: {error}", map_path.display()))?;
        let selected_map_pak = assets
            .mounted_paks()
            .last()
            .cloned()
            .ok_or_else(|| "selected map PK3 was not mounted".to_owned())?;
        let (map_entry, bytes) = read_verified_map_entry(assets.vfs(), &entry, &selected_bytes)?;
        (bytes, map_entry, Some(selected_map_pak))
    } else {
        if args.entry.is_some() {
            return Err("--entry is only valid when MAP is a PK3 archive".into());
        }
        let bytes = fs::read(&map_path)
            .map_err(|error| format!("cannot read BSP {}: {error}", map_path.display()))?;
        let stem = map_path
            .file_stem()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| "MAP must have a nonempty stem".to_owned())?;
        let entry = validate_map_entry(&qf_content::assets::paths::map_bsp(stem))?;
        (bytes, entry, None)
    };
    if bsp_bytes.is_empty() {
        return Err("MAP contains an empty BSP".into());
    }
    let map_sha256 = {
        let mut hash = Sha256::new();
        hash.update(&bsp_bytes);
        hash.finalize()
    };
    let bsp = Arc::new(Bsp::parse(&bsp_bytes).map_err(|error| format!("invalid BSP: {error}"))?);
    let map_name = Path::new(&map_entry)
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .or_else(|| map_path.file_stem().and_then(|name| name.to_str()))
        .ok_or_else(|| "MAP must resolve to a nonempty map name".to_owned())?
        .to_owned();
    validate_ready_map_name(&map_name)?;

    let gametype_source = match &args.gametype_script {
        Some(path) => fs::read_to_string(path)
            .map_err(|error| format!("cannot read gametype script {}: {error}", path.display()))?,
        None => match args.gametype {
            GameTypeArg::Bomb => BOMB_SCRIPT.to_owned(),
            GameTypeArg::Freeplay => FREEPLAY_SCRIPT.to_owned(),
        },
    };
    let gametype = Box::new(
        RhaiGametypeHost::compile(&gametype_source)
            .map_err(|error| format!("cannot compile gametype script: {error}"))?,
    );
    let bot_source = if bot_count > 0 {
        match &args.bot_script {
            Some(path) => fs::read_to_string(path)
                .map_err(|error| format!("cannot read bot script {}: {error}", path.display()))?,
            None => PRACTICE_BOT_SCRIPT.to_owned(),
        }
    } else {
        String::new()
    };

    let pure = map_is_pk3 && (args.pure || !args.no_pure);
    let paks = distributable_paks(assets.mounted_paks(), selected_map_pak.as_ref());
    let allowed_paks: Vec<[u8; 32]> = paks.iter().map(|pak| pak.sha256).collect();
    let required_paks: HashSet<[u8; 32]> = selected_map_pak.iter().map(|pak| pak.sha256).collect();
    if pure {
        assets.set_pure_paks(Some(&allowed_paks));
    }
    let allowed: HashSet<[u8; 32]> = allowed_paks.iter().copied().collect();
    let content_index = Arc::new(
        ContentIndex::from_paks_with_required(&paks, &allowed, &required_paks)
            .map_err(|error| format!("cannot build content manifest: {error}"))?,
    );
    let content_manifest = if pure || selected_map_pak.is_some() {
        content_index.manifest()
    } else {
        Vec::new()
    };

    let mut seed_bytes = [0_u8; 8];
    getrandom::fill(&mut seed_bytes)
        .map_err(|error| format!("random seed unavailable: {error}"))?;
    let seed = u64::from_ne_bytes(seed_bytes);
    let mut game = ServerMatch::from_bsp_with_settings(
        ServerConfig {
            seed,
            max_clients,
            flags: ServerFlags {
                pure,
                cheats: args.cheats,
                instagib: args.instagib,
            },
        },
        bsp,
        gametype,
        settings,
    )
    .map_err(|error| format!("cannot initialize game: {error}"))?;

    for index in 0..bot_count {
        let slot = SlotId::new(index).map_err(|error| error.to_string())?;
        let bot = Box::new(
            RhaiBotHost::compile(&bot_source)
                .map_err(|error| format!("cannot compile bot script: {error}"))?,
        );
        game.add_bot(slot, format!("bot-{}", index + 1), bot)
            .map_err(|error| format!("cannot initialize bot {}: {error}", index + 1))?;
    }
    if args.start_match {
        game.start_match()
            .map_err(|error| format!("cannot start match: {error}"))?;
    }
    game.tick(&[])
        .map_err(|error| format!("initial game tick failed: {error}"))?;
    let options_schema = game
        .options_schema()
        .map_err(|error| format!("cannot read gametype options: {error}"))?;

    let mut spawn_bytes = [0_u8; 4];
    getrandom::fill(&mut spawn_bytes)
        .map_err(|error| format!("random spawn count unavailable: {error}"))?;
    let spawn_count = SpawnCount(NonZeroU32::new(u32::from_ne_bytes(spawn_bytes).max(1)).unwrap());
    let (cookie_secret, token_seed) = random_network_secrets()?;
    let sessions: ActiveSessions = Arc::default();
    let mut http_server = None;
    let mut builtin_http_listener = None;
    let mut ready_http = None;
    let content_http_url = if let Some(url) = args.content_base_url.as_deref() {
        let url = validate_base_url(url)?;
        ready_http = Some(url.clone());
        Some(url)
    } else if !args.no_http_content && !paks.is_empty() {
        let server = HttpContentServer::bind(
            args.http_bind
                .unwrap_or_else(|| SocketAddr::new(args.bind.ip(), 0)),
            Arc::clone(&content_index),
            Arc::clone(&sessions),
        )
        .map_err(|error| format!("HTTP content bind failed: {error}"))?;
        let local = server
            .local_addr()
            .map_err(|error| format!("cannot read HTTP content address: {error}"))?;
        builtin_http_listener = Some(local);
        if !local.ip().is_unspecified() {
            ready_http = Some(format!("http://{local}"));
        }
        http_server = Some(server);
        None
    } else {
        None
    };

    let gametype_wire = if let Some(script) = &args.gametype_script {
        let name = script
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("custom")
            .to_owned();
        GametypeWire::Custom(name)
    } else {
        match args.gametype {
            GameTypeArg::Bomb => GametypeWire::Bomb,
            GameTypeArg::Freeplay => GametypeWire::Freeplay,
        }
    };
    let map_sha256_hex = format_hex(&map_sha256);
    let server_data = S2CReliable::ServerData {
        spawn_count,
        gametype: gametype_wire,
        flags: game.flags(),
        map_name: map_name.clone(),
        map_entry,
        map_sha256,
        content_manifest,
        content_http_url,
        server_info: vec![
            (
                "protocol".into(),
                qf_protocol::types::PROTOCOL_VERSION.to_string(),
            ),
            ("map_sha256".into(), map_sha256_hex),
        ],
        max_clients,
        local_slot: SlotId::new(0).expect("zero is a valid slot"),
        options_schema,
    };
    let mut core = ServerCore::new(
        NetConfig {
            bind: args.bind,
            spawn_count,
            snapshot_hz: args.snapshot_hz,
            password: args.password,
            server_data,
            cookie_secret,
            token_seed,
        },
        game,
        sessions,
    )
    .map_err(|error| format!("cannot initialize network server: {error}"))?;
    if let Some(listener) = builtin_http_listener {
        core.set_builtin_content_listener(listener);
    }
    let mut server =
        UdpServer::bind(args.bind, core).map_err(|error| format!("UDP bind failed: {error}"))?;
    let udp_addr = server
        .local_addr()
        .map_err(|error| format!("cannot read UDP address: {error}"))?;
    print_ready(udp_addr, spawn_count, &map_name, ready_http.as_deref())?;
    let idle_timeout = Duration::from_millis(args.idle_timeout_ms);
    let result = if let Some(trace_ticks) = args.trace_ticks {
        server.run_trace_limited(args.exit_on_disconnect, idle_timeout, trace_ticks)
    } else {
        server.run(args.exit_on_disconnect, idle_timeout)
    }
    .map_err(|error| error.to_string());
    if let Some(http) = http_server {
        let _ = http.shutdown();
    }
    result.map_err(|error| format!("server stopped with an error: {error}"))
}

fn validate_ready_map_name(map_name: &str) -> Result<(), String> {
    if map_name.is_empty() {
        return Err("READY map name must be nonempty".into());
    }
    if map_name
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("READY map name cannot contain whitespace or control characters".into());
    }
    Ok(())
}

fn print_ready(
    udp_addr: SocketAddr,
    spawn_count: SpawnCount,
    map_name: &str,
    http_url: Option<&str>,
) -> Result<(), String> {
    validate_ready_map_name(map_name)?;
    let http_part = http_url
        .map(|url| format!(" http={url}"))
        .unwrap_or_default();
    println!(
        "READY {udp_addr} spawn_count={} map={map_name}{http_part}",
        spawn_count.get()
    );
    io::stdout()
        .flush()
        .map_err(|error| format!("cannot flush READY line: {error}"))
}

fn normalize_map_entry(entry: &str) -> String {
    entry
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_lowercase()
}

fn validate_map_entry(entry: &str) -> Result<String, String> {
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
        return Err(format!("unsafe map entry {entry:?}"));
    }
    Ok(normalized)
}

fn read_verified_map_entry(
    vfs: &Vfs,
    exact_entry: &str,
    selected_bytes: &[u8],
) -> Result<(String, Vec<u8>), String> {
    let map_entry = validate_map_entry(exact_entry)?;
    let vfs_bytes = vfs.read(&map_entry).map_err(|error| {
        format!(
            "cannot resolve selected map BSP entry {exact_entry:?} through normalized VFS key {map_entry:?}: {error}"
        )
    })?;
    let selected_sha256 = sha256_bytes(selected_bytes);
    let vfs_sha256 = sha256_bytes(&vfs_bytes);
    if vfs_bytes.as_slice() != selected_bytes || vfs_sha256 != selected_sha256 {
        return Err(format!(
            "normalized VFS resolution for selected map BSP entry {exact_entry:?} as {map_entry:?} differs from the exact selected entry (selected SHA-256 {}, VFS SHA-256 {})",
            format_hex(&selected_sha256),
            format_hex(&vfs_sha256),
        ));
    }
    Ok((map_entry, vfs_bytes))
}

fn effective_max_clients(requested: Option<u8>, bot_count: u8) -> Result<u8, String> {
    if let Some(max_clients) = requested {
        if bot_count >= max_clients {
            return Err(format!(
                "bot count ({bot_count}) must be less than --max-clients ({max_clients}) to leave a human slot"
            ));
        }
        return Ok(max_clients);
    }
    Ok(16_u8.max(bot_count + 1).min(64))
}

fn default_game_dirs() -> Vec<PathBuf> {
    let appdata = std::env::var_os("APPDATA");
    let home = std::env::var_os("HOME");
    let downloads = managed_download_dir();
    default_game_dirs_for(
        cfg!(windows),
        appdata.as_deref(),
        home.as_deref(),
        downloads,
    )
}

fn managed_download_dir() -> Option<PathBuf> {
    let config_dir = if cfg!(windows) {
        std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("qfusion"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|base| base.join("qfusion"))
    };
    config_dir.map(|dir| dir.join("downloads").join("basewsw"))
}

fn default_game_dirs_for(
    is_windows: bool,
    appdata: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    managed_cache: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut dirs = if is_windows {
        vec![PathBuf::from(r"C:\Program Files (x86)\Warsow 2.1\basewsw")]
    } else {
        vec![
            PathBuf::from("/usr/share/games/warsow/basewsw"),
            PathBuf::from("/usr/local/share/games/warsow/basewsw"),
        ]
    };

    if let Some(appdata) = appdata {
        let user_warsow = PathBuf::from(appdata).join("Warsow 2.1");
        dirs.push(user_warsow.join("basewsw"));
        dirs.push(user_warsow.join("downloads").join("basewsw"));
    }

    if !is_windows && let Some(home) = home {
        let user_warsow = PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("warsow-2.1");
        dirs.push(user_warsow.join("basewsw"));
        dirs.push(user_warsow.join("downloads").join("basewsw"));
    }

    if let Some(managed_cache) = managed_cache {
        dirs.push(managed_cache);
    }
    dirs
}

fn mount_content_dirs(
    assets: &mut AssetManager,
    defaults: &[PathBuf],
    explicit: &[PathBuf],
) -> Result<(), String> {
    for directory in defaults.iter().filter(|directory| directory.is_dir()) {
        match assets.mount_pk3_dir(directory) {
            Ok(packs) => {
                tracing::info!(packs, directory = %directory.display(), "default content packs mounted")
            }
            Err(error) => {
                tracing::warn!(directory = %directory.display(), %error, "cannot mount default content directory")
            }
        }
        assets.mount_dir(directory);
    }
    for directory in explicit.iter().filter(|directory| directory.is_dir()) {
        assets
            .mount_pk3_dir(directory)
            .map_err(|error| format!("cannot mount PK3s in {}: {error}", directory.display()))?;
        assets.mount_dir(directory);
    }
    Ok(())
}
fn validate_args(args: &Args) -> Result<(), String> {
    validate_pure_map(
        args.pure,
        args.map
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pk3")),
    )?;
    if args.idle_timeout_ms == 0 {
        return Err("--idle-timeout-ms must be greater than zero".into());
    }
    if let Some(url) = args.content_base_url.as_deref() {
        validate_base_url(url)?;
    }
    if args.trace_ticks.is_some() && args.trace.is_none() {
        return Err("--trace-ticks requires --trace FILE".into());
    }
    #[cfg(not(feature = "profile"))]
    if args.trace.is_some() {
        return Err("--trace requires building qf-server with --features profile".into());
    }
    Ok(())
}

fn knockback_scales(args: &Args) -> Result<KnockbackScales, String> {
    let defaults = KnockbackScales::default();
    KnockbackScales::new(
        args.knockback_scale.unwrap_or(defaults.global()),
        args.self_knockback.unwrap_or(defaults.self_knockback()),
    )
    .map_err(str::to_owned)
}

fn match_settings(args: &Args, knockback: KnockbackScales) -> Result<MatchSettings, String> {
    let mut settings = MatchSettings::with_knockback(knockback);
    if args.instagib {
        settings.set("g_instagib", "1").map_err(|e| e.to_string())?;
    }
    if let Some(value) = args.knockback_scale {
        settings
            .set("g_knockback_scale", format!("{value:?}"))
            .map_err(|e| e.to_string())?;
    }
    if let Some(value) = args.self_knockback {
        settings
            .set("g_self_knockback", format!("{value:?}"))
            .map_err(|e| e.to_string())?;
    }
    for pair in &args.cvars {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("--cvar requires KEY=VALUE, got `{pair}`"))?;
        settings.set(key, value).map_err(|e| e.to_string())?;
    }
    Ok(settings)
}

fn validate_pure_map(pure: bool, map_is_pk3: bool) -> Result<(), String> {
    if pure && !map_is_pk3 {
        return Err("--pure requires MAP to be a .pk3 archive; loose BSP maps cannot be served in pure mode".into());
    }
    Ok(())
}

fn distributable_paks(
    mounted: &[MountedPak],
    selected_map: Option<&MountedPak>,
) -> Vec<MountedPak> {
    let mut names = HashSet::new();
    let mut digests = HashSet::new();
    if let Some(map) = selected_map {
        names.insert(map.pak_name.to_ascii_lowercase());
        digests.insert(map.sha256);
    }
    let mut selected = Vec::new();
    for pak in mounted.iter().rev() {
        let name = pak.pak_name.to_ascii_lowercase();
        if selected_map.is_some_and(|map| map.sha256 == pak.sha256) {
            continue;
        }
        if names.contains(&name) || digests.contains(&pak.sha256) {
            continue;
        }
        names.insert(name);
        digests.insert(pak.sha256);
        selected.push(pak.clone());
    }
    selected.reverse();
    if let Some(map) = selected_map {
        selected.push(map.clone());
    }
    selected
}

fn random_network_secrets() -> Result<([u8; 16], [u8; 32]), String> {
    let mut cookie_secret = [0_u8; 16];
    let mut token_seed = [0_u8; 32];
    getrandom::fill(&mut cookie_secret)
        .map_err(|error| format!("random source unavailable: {error}"))?;
    getrandom::fill(&mut token_seed)
        .map_err(|error| format!("random source unavailable: {error}"))?;
    Ok((cookie_secret, token_seed))
}

fn validate_base_url(url: &str) -> Result<String, String> {
    let rest = if let Some(rest) = url.strip_prefix("http://") {
        rest
    } else if url.starts_with("https://") {
        return Err(
            "--content-base-url supports only http://; HTTPS mirrors are not supported".into(),
        );
    } else {
        return Err("--content-base-url must use http://".into());
    };
    if url
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err("--content-base-url cannot contain whitespace or control characters".into());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("--content-base-url must contain a host and cannot contain user-info".into());
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if host.is_empty() || host == "0.0.0.0" || host == "::" {
        return Err("--content-base-url must not advertise an unspecified address".into());
    }
    Ok(url.to_owned())
}

#[cfg(feature = "profile")]
type TraceGuard = tracing_chrome::FlushGuard;
#[cfg(not(feature = "profile"))]
type TraceGuard = ();

fn init_tracing(trace_path: Option<&Path>) -> Result<Option<TraceGuard>, String> {
    let filter = match std::env::var("RUST_LOG") {
        Ok(value) => EnvFilter::try_new(value)
            .map_err(|error| format!("invalid RUST_LOG filter: {error}"))?,
        Err(std::env::VarError::NotPresent) => EnvFilter::new("info"),
        Err(error) => return Err(format!("cannot read RUST_LOG: {error}")),
    };
    #[cfg(feature = "profile")]
    if let Some(path) = trace_path {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "cannot create trace directory {}: {error}",
                    parent.display()
                )
            })?;
        }
        let file = fs::File::create(path)
            .map_err(|error| format!("cannot create trace file {}: {error}", path.display()))?;
        let (chrome, guard) =
            tracing_chrome::ChromeLayerBuilder::<tracing_subscriber::Registry>::new()
                .writer(file)
                .include_args(true)
                .include_locations(true)
                .build();
        tracing_subscriber::registry()
            .with(chrome)
            .with(filter)
            .with(tracing_subscriber::fmt::layer())
            .try_init()
            .map_err(|error| format!("cannot initialize tracing subscriber: {error}"))?;
        return Ok(Some(guard));
    }
    #[cfg(not(feature = "profile"))]
    let _ = trace_path;
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .try_init()
        .map_err(|error| format!("cannot initialize tracing subscriber: {error}"))?;
    Ok(None)
}

#[cfg(test)]
#[path = "qf-server/binary_tests.rs"]
mod binary_tests;
