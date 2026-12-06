/// Reads one named entry from a PK3/ZIP archive into memory.
///
/// `pk3` is a filesystem path to a PK3/ZIP file.  `entry` is the exact archive
/// name, such as `maps/wbomb1.bsp`; archive-name matching is the ZIP library's
/// exact-name lookup and does not apply filesystem or game-name case folding.
///
/// The returned bytes are fully decompressed and do not retain a streaming
/// handle.  The function returns a string for file-open, archive-open,
/// entry lookup, allocation/read, or decompression failures; it does not parse
/// or validate the entry as a BSP.
///
/// # Errors
///
/// Returns a human-readable string if the file cannot be opened, the archive
/// cannot be initialized, `entry` is absent, or the entry cannot be read.
pub fn read_pk3_entry(pk3: &std::path::Path, entry: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(pk3).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut f = z.by_name(entry).map_err(|e| format!("{entry}: {e}"))?;
    let mut buf = Vec::with_capacity(f.size() as usize);
    f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

/// Reads the last case-insensitive PK3 entry up to `max_bytes`, returning `None` when absent.
pub fn find_pk3_entry(
    pk3: &std::path::Path,
    entry: &str,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    let file = std::fs::File::open(pk3).map_err(|error| error.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
    let mut matched = None;
    for index in 0..archive.len() {
        let file = archive
            .by_index_raw(index)
            .map_err(|error| error.to_string())?;
        if file
            .name()
            .replace('\\', "/")
            .trim_start_matches('/')
            .eq_ignore_ascii_case(entry.trim_start_matches('/'))
        {
            matched = Some(index);
        }
    }
    let Some(index) = matched else {
        return Ok(None);
    };
    let file = archive
        .by_index(index)
        .map_err(|error| format!("{entry}: {error}"))?;
    if file.size() > max_bytes as u64 {
        return Err(format!("{entry} exceeds the {max_bytes}-byte limit"));
    }
    let mut data = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|error| error.to_string())?;
    if data.len() > max_bytes {
        return Err(format!("{entry} exceeds the {max_bytes}-byte limit"));
    }
    Ok(Some(data))
}

/// Lists map entries in a PK3, retaining their exact archive spelling.
pub fn list_pk3_bsp_entries(pk3: &std::path::Path) -> Result<Vec<String>, String> {
    let file = std::fs::File::open(pk3).map_err(|error| error.to_string())?;
    let archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
    Ok(map_entries(archive.file_names()))
}

/// Reads a requested BSP entry, or selects the sole `maps/*.bsp` entry.
///
/// If `entry` is `Some(name)`, that exact ZIP entry name is opened.  If it is
/// `None`, archive file names are filtered case-insensitively for a prefix
/// `maps/` and suffix `.bsp`.  Exactly one match is required.  No match and
/// multiple matches are separate string-error cases.
///
/// On success, returns `(archive_entry_name, decompressed_bytes)`.  The bytes
/// have not yet been passed to [`crate::bsp::Bsp::parse`].
///
/// # Errors
///
/// Returns a human-readable string for file-open/archive-open failures,
/// missing or ambiguous automatic entries, exact-entry lookup failures, and
/// decompression/read failures.
pub fn read_pk3_bsp(
    pk3: &std::path::Path,
    entry: Option<&str>,
) -> Result<(String, Vec<u8>), String> {
    use std::io::Read;

    let file = std::fs::File::open(pk3).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let entry = match entry {
        Some(entry) => entry.to_owned(),
        None => detect_bsp_entry(archive.file_names())?,
    };
    let mut file = archive
        .by_name(&entry)
        .map_err(|e| format!("{entry}: {e}"))?;
    let mut data = Vec::with_capacity(file.size() as usize);
    file.read_to_end(&mut data).map_err(|e| e.to_string())?;
    Ok((entry, data))
}

fn detect_bsp_entry<'a>(entries: impl Iterator<Item = &'a str>) -> Result<String, String> {
    let candidates = map_entries(entries);

    match candidates.as_slice() {
        [entry] => Ok(entry.clone()),
        [] => Err("pk3 contains no maps/*.bsp entry; specify one with --entry".into()),
        _ => Err(format!(
            "pk3 contains multiple BSP entries ({}); specify one with --entry",
            candidates.join(", ")
        )),
    }
}

fn map_entries<'a>(entries: impl Iterator<Item = &'a str>) -> Vec<String> {
    entries
        .filter(|entry| {
            entry.len() > "maps/.bsp".len()
                && entry
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("maps/"))
                && entry
                    .get(entry.len().saturating_sub(4)..)
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".bsp"))
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{detect_bsp_entry, find_pk3_entry, list_pk3_bsp_entries};

    #[test]
    fn detects_the_only_maps_bsp() {
        let entries = ["maps/", "textures/wall.tga", "maps/cocaine_b2.bsp"];
        assert_eq!(
            detect_bsp_entry(entries.into_iter()).unwrap(),
            "maps/cocaine_b2.bsp"
        );
    }

    #[test]
    fn ignores_non_map_bsp_files() {
        let entries = ["models/test.bsp", "maps/emsummer.bsp"];
        assert_eq!(
            detect_bsp_entry(entries.into_iter()).unwrap(),
            "maps/emsummer.bsp"
        );
    }

    #[test]
    fn reports_ambiguous_bsp_entries() {
        let entries = ["maps/one.bsp", "maps/two.bsp"];
        let error = detect_bsp_entry(entries.into_iter()).unwrap_err();
        assert!(error.contains("maps/one.bsp, maps/two.bsp"));
        assert!(error.contains("--entry"));
    }

    #[test]
    fn archive_catalog_retains_exact_names_and_bounds_optional_reads() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!(
            "qf-pk3-catalog-{}-{}.pk3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for name in [
            "Maps/Arena.BSP",
            "maps/second.bsp",
            "models/other.bsp",
            "FONTS\\DROIDSANS.TTF",
        ] {
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(b"map").unwrap();
        }
        archive.finish().unwrap();
        assert_eq!(
            list_pk3_bsp_entries(&path).unwrap(),
            ["Maps/Arena.BSP", "maps/second.bsp"]
        );
        assert_eq!(
            find_pk3_entry(&path, "maps/arena.bsp", 3).unwrap(),
            Some(b"map".to_vec())
        );
        assert!(find_pk3_entry(&path, "Maps/Arena.BSP", 2).is_err());
        assert_eq!(
            find_pk3_entry(&path, "fonts/DroidSans.ttf", 3).unwrap(),
            Some(b"map".to_vec())
        );
        assert_eq!(find_pk3_entry(&path, "missing", 3).unwrap(), None);
        std::fs::remove_file(path).unwrap();
    }
}
