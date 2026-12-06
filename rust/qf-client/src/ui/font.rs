use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use ab_glyph::Font;

const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
const ADEM_FONT: &str = "fonts/DroidSans.ttf";

pub(crate) struct UiFont {
    pub bytes: Vec<u8>,
    pub bold: Option<Vec<u8>>,
    pub warning: Option<String>,
}

pub(crate) struct FontWorker {
    result: Receiver<Result<UiFont, String>>,
}

impl FontWorker {
    pub fn start(game_dirs: Vec<PathBuf>) -> Result<Self, String> {
        let (sender, result) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("qf-client-ui-font".into())
            .spawn(move || {
                let _ = sender.send(resolve(&game_dirs));
            })
            .map_err(|error| format!("Cannot start UI font lookup: {error}"))?;
        Ok(Self { result })
    }

    pub fn try_take(&self) -> Option<Result<UiFont, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("UI font lookup terminated".into())),
        }
    }
}

fn valid_font(bytes: &[u8]) -> bool {
    ab_glyph::FontArc::try_from_vec(bytes.to_vec()).is_ok_and(|font| {
        ['A', 'a', '0', '?']
            .into_iter()
            .all(|character| font.glyph_id(character).0 != 0)
    })
}

fn resolve(game_dirs: &[PathBuf]) -> Result<UiFont, String> {
    let mut roots = crate::content::default_game_dirs();
    roots.extend_from_slice(game_dirs);
    resolve_from(&roots, system_font_candidates)
}

fn resolve_from(
    roots: &[PathBuf],
    fallback_candidates: impl FnOnce() -> Vec<PathBuf>,
) -> Result<UiFont, String> {
    for root in roots.iter().rev() {
        match std::fs::metadata(root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                tracing::warn!(directory = %root.display(), %error, "cannot inspect font directory");
                continue;
            }
        }
        let loose = root.join("fonts").join("DroidSans.ttf");
        if let Some(bytes) = read_font(&loose) {
            let bold = read_font(&root.join("fonts").join("DroidSans-Bold.ttf"));
            let warning = bold
                .is_none()
                .then(|| "Adem bold font unavailable; using the regular face".into());
            return Ok(UiFont {
                bytes,
                bold,
                warning,
            });
        }
        let mut archives = match std::fs::read_dir(root) {
            Ok(entries) => entries
                .filter_map(|entry| match entry {
                    Ok(entry) => Some(entry.path()),
                    Err(error) => {
                        tracing::warn!(directory = %root.display(), %error, "cannot inspect font source");
                        None
                    }
                })
                .filter(|path| {
                    path.is_file()
                        && path
                            .extension()
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("pk3"))
                })
                .collect::<Vec<_>>(),
            Err(error) => {
                tracing::warn!(directory = %root.display(), %error, "cannot inspect font directory");
                continue;
            }
        };
        archives.sort_by_key(|path| path.file_name().map(|name| name.to_ascii_lowercase()));
        for archive in archives.iter().rev() {
            match qf_content::bsp::find_pk3_entry(archive, ADEM_FONT, MAX_FONT_BYTES) {
                Ok(Some(bytes)) if valid_font(&bytes) => {
                    let bold = match qf_content::bsp::find_pk3_entry(
                        archive,
                        "fonts/DroidSans-Bold.ttf",
                        MAX_FONT_BYTES,
                    ) {
                        Ok(Some(bytes)) if valid_font(&bytes) => Some(bytes),
                        Ok(Some(_)) => {
                            tracing::warn!(path = %archive.display(), "invalid bold Adem font");
                            None
                        }
                        Ok(None) => None,
                        Err(error) => {
                            tracing::warn!(path = %archive.display(), %error, "cannot read bold Adem font");
                            None
                        }
                    };
                    let warning = bold
                        .is_none()
                        .then(|| "Adem bold font unavailable; using the regular face".into());
                    return Ok(UiFont {
                        bytes,
                        bold,
                        warning,
                    });
                }
                Ok(Some(_)) => tracing::warn!(path = %archive.display(), "invalid Adem font"),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(path = %archive.display(), %error, "cannot inspect font archive")
                }
            }
        }
    }

    let candidates = fallback_candidates();
    for path in candidates {
        if let Some(bytes) = read_font(&path) {
            return Ok(UiFont {
                bytes,
                bold: None,
                warning: Some("Adem font unavailable; using a system font".into()),
            });
        }
    }
    Err("No usable UI font found in game content or system fonts".into())
}

fn read_font(path: &Path) -> Option<Vec<u8>> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot inspect UI font");
            return None;
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_FONT_BYTES as u64 {
        tracing::warn!(path = %path.display(), "UI font is not a regular file or is too large");
        return None;
    }
    match std::fs::read(path) {
        Ok(bytes) if valid_font(&bytes) => Some(bytes),
        Ok(_) => {
            tracing::warn!(path = %path.display(), "invalid UI font");
            None
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot read UI font");
            None
        }
    }
}

pub(crate) fn quick_system_font() -> Option<UiFont> {
    known_system_fonts().into_iter().find_map(|path| {
        read_font(&path).map(|bytes| UiFont {
            bytes,
            bold: None,
            warning: Some("Loading Adem font...".into()),
        })
    })
}

fn known_system_fonts() -> Vec<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("WINDIR").map_or_else(Vec::new, |windows| {
            let fonts = PathBuf::from(windows).join("Fonts");
            vec![fonts.join("segoeui.ttf"), fonts.join("arial.ttf")]
        })
    } else if cfg!(target_os = "macos") {
        vec![PathBuf::from(
            "/System/Library/Fonts/Supplemental/Arial.ttf",
        )]
    } else {
        vec![
            PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
            PathBuf::from("/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf"),
            PathBuf::from("/usr/share/fonts/TTF/DejaVuSans.ttf"),
        ]
    }
}

fn system_font_candidates() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut preferred = known_system_fonts();
    let mut other = Vec::new();
    if cfg!(windows) {
        if let Some(windows) = std::env::var_os("WINDIR") {
            let fonts = PathBuf::from(windows).join("Fonts");
            roots.push(fonts);
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            roots.push(
                PathBuf::from(local)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts"),
            );
        }
    } else if cfg!(target_os = "macos") {
        let fonts = PathBuf::from("/System/Library/Fonts");
        roots.extend([fonts, PathBuf::from("/Library/Fonts")]);
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Library").join("Fonts"));
        }
    } else {
        roots.extend([
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
        ]);
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(
                PathBuf::from(&home)
                    .join(".local")
                    .join("share")
                    .join("fonts"),
            );
            roots.push(PathBuf::from(home).join(".fonts"));
        }
        if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(data).join("fonts"));
        }
    }
    for root in roots {
        collect_system_fonts(&root, 0, &mut preferred, &mut other);
    }
    preferred.extend(other);
    preferred
}

fn collect_system_fonts(
    root: &Path,
    depth: usize,
    preferred: &mut Vec<PathBuf>,
    other: &mut Vec<PathBuf>,
) {
    if depth > 4 {
        return;
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(directory = %root.display(), %error, "cannot inspect system fonts");
            return;
        }
    };
    let mut paths = entries
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry.path()),
            Err(error) => {
                tracing::warn!(directory = %root.display(), %error, "cannot inspect system font entry");
                None
            }
        })
        .collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_system_fonts(&path, depth + 1, preferred, other);
        } else if path.extension().is_some_and(|extension| {
            ["ttf", "otf", "ttc"]
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        }) {
            if path
                .file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    let name = name.to_ascii_lowercase();
                    name.contains("sans") || name.contains("arial") || name.contains("segoe")
                })
            {
                preferred.push(path);
            } else {
                other.push(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_font_precedes_system_fallback_and_missing_fonts_are_reported() {
        let Some(system_font) = system_font_candidates()
            .into_iter()
            .find(|path| read_font(path).is_some())
        else {
            eprintln!("SKIPPED: font fallback test requires a system font");
            return;
        };
        let root = std::env::temp_dir().join(format!(
            "qf-ui-font-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("fonts")).unwrap();
        let installed = root.join("fonts").join("DroidSans.ttf");
        let bold = root.join("fonts").join("DroidSans-Bold.ttf");
        std::fs::copy(&system_font, &installed).unwrap();
        std::fs::copy(&system_font, &bold).unwrap();
        let game = resolve_from(std::slice::from_ref(&root), || vec![system_font.clone()]).unwrap();
        assert!(game.warning.is_none());
        std::fs::remove_file(bold).unwrap();
        let regular_only =
            resolve_from(std::slice::from_ref(&root), || vec![system_font.clone()]).unwrap();
        assert!(regular_only.warning.is_some());
        std::fs::remove_file(installed).unwrap();
        let fallback =
            resolve_from(std::slice::from_ref(&root), || vec![system_font.clone()]).unwrap();
        assert!(fallback.warning.is_some());
        assert!(resolve_from(std::slice::from_ref(&root), Vec::new).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
