use super::*;

#[test]
fn knockback_scale_flags_use_legacy_defaults_and_validate_values() {
    let defaults = Args::try_parse_from(["qf-server", "map.bsp"]).unwrap();
    assert_eq!(
        knockback_scales(&defaults).unwrap(),
        KnockbackScales::default()
    );

    let configured = Args::try_parse_from([
        "qf-server",
        "map.bsp",
        "--g-knockback-scale",
        "0.5",
        "--g-self-knockback",
        "2.0",
    ])
    .unwrap();
    assert_eq!(
        knockback_scales(&configured).unwrap(),
        KnockbackScales::new(0.5, 2.0).unwrap()
    );

    let disabled = Args::try_parse_from([
        "qf-server",
        "map.bsp",
        "--g-knockback-scale",
        "-1",
        "--g-self-knockback",
        "-2",
    ])
    .unwrap();
    assert_eq!(
        knockback_scales(&disabled).unwrap(),
        KnockbackScales::new(-1.0, -2.0).unwrap()
    );

    let invalid =
        Args::try_parse_from(["qf-server", "map.bsp", "--g-knockback-scale=NaN"]).unwrap();
    assert!(
        knockback_scales(&invalid)
            .unwrap_err()
            .contains("g_knockback_scale")
    );
}

struct TestPk3(PathBuf);

impl TestPk3 {
    fn new(entries: &[(&str, &[u8])]) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            ".qf-server-map-test-{}-{}.pk3",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        write_test_pk3(&path, entries);
        Self(path)
    }
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            ".qf-server-content-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Drop for TestPk3 {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn write_test_pk3(path: &Path, entries: &[(&str, &[u8])]) {
    fn push_u16(bytes: &mut Vec<u8>, value: u16) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    fn push_u32(bytes: &mut Vec<u8>, value: u32) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (0_u32.wrapping_sub(crc & 1)));
            }
        }
        !crc
    }

    let mut archive = Vec::new();
    let mut central_directory = Vec::new();
    for (name, data) in entries {
        let name = name.as_bytes();
        let name_len = u16::try_from(name.len()).unwrap();
        let size = u32::try_from(data.len()).unwrap();
        let checksum = crc32(data);
        let local_offset = u32::try_from(archive.len()).unwrap();

        push_u32(&mut archive, 0x0403_4b50);
        push_u16(&mut archive, 20);
        push_u16(&mut archive, 0);
        push_u16(&mut archive, 0);
        push_u16(&mut archive, 0);
        push_u16(&mut archive, 0);
        push_u32(&mut archive, checksum);
        push_u32(&mut archive, size);
        push_u32(&mut archive, size);
        push_u16(&mut archive, name_len);
        push_u16(&mut archive, 0);
        archive.extend_from_slice(name);
        archive.extend_from_slice(data);

        push_u32(&mut central_directory, 0x0201_4b50);
        push_u16(&mut central_directory, 20);
        push_u16(&mut central_directory, 20);
        push_u16(&mut central_directory, 0);
        push_u16(&mut central_directory, 0);
        push_u16(&mut central_directory, 0);
        push_u16(&mut central_directory, 0);
        push_u32(&mut central_directory, checksum);
        push_u32(&mut central_directory, size);
        push_u32(&mut central_directory, size);
        push_u16(&mut central_directory, name_len);
        push_u16(&mut central_directory, 0);
        push_u16(&mut central_directory, 0);
        push_u16(&mut central_directory, 0);
        push_u16(&mut central_directory, 0);
        push_u32(&mut central_directory, 0);
        push_u32(&mut central_directory, local_offset);
        central_directory.extend_from_slice(name);
    }

    let central_offset = u32::try_from(archive.len()).unwrap();
    let central_size = u32::try_from(central_directory.len()).unwrap();
    let entry_count = u16::try_from(entries.len()).unwrap();
    archive.extend_from_slice(&central_directory);
    push_u32(&mut archive, 0x0605_4b50);
    push_u16(&mut archive, 0);
    push_u16(&mut archive, 0);
    push_u16(&mut archive, entry_count);
    push_u16(&mut archive, entry_count);
    push_u32(&mut archive, central_size);
    push_u32(&mut archive, central_offset);
    push_u16(&mut archive, 0);
    fs::write(path, archive).unwrap();
}

#[test]
fn default_roots_match_the_client_search_order() {
    let appdata = PathBuf::from(r"C:\Users\Tester\AppData\Roaming");
    let home = PathBuf::from(r"C:\Users\Tester");
    let managed = PathBuf::from(r"C:\Users\Tester\AppData\Roaming\qfusion\downloads\basewsw");

    assert_eq!(
        default_game_dirs_for(
            true,
            Some(appdata.as_os_str()),
            Some(home.as_os_str()),
            Some(managed.clone()),
        ),
        vec![
            PathBuf::from(r"C:\Program Files (x86)\Warsow 2.1\basewsw"),
            appdata.join("Warsow 2.1").join("basewsw"),
            appdata.join("Warsow 2.1").join("downloads").join("basewsw"),
            managed,
        ]
    );
}

#[test]
fn effective_capacity_leaves_a_human_slot_and_honors_explicit_limits() {
    for (bots, expected) in [(0, 16), (15, 16), (16, 17), (63, 64)] {
        assert_eq!(effective_max_clients(None, bots), Ok(expected));
    }
    assert_eq!(effective_max_clients(Some(2), 1), Ok(2));
    let error = effective_max_clients(Some(2), 2).unwrap_err();
    assert!(error.contains("must be less than --max-clients"));
}

#[test]
fn content_roots_skip_missing_paths_keep_precedence_and_leave_map_last() {
    let fixture = TestDirectory::new();
    let defaults = fixture.0.join("defaults");
    let explicit = fixture.0.join("explicit");
    fs::create_dir_all(&defaults).unwrap();
    fs::create_dir_all(&explicit).unwrap();
    write_test_pk3(
        &defaults.join("shared.pk3"),
        &[("priority.txt", b"default"), ("loose.txt", b"default")],
    );
    write_test_pk3(
        &explicit.join("shared.pk3"),
        &[("priority.txt", b"explicit")],
    );
    fs::write(explicit.join("loose.txt"), b"explicit loose").unwrap();
    let map = fixture.0.join("map.pk3");
    write_test_pk3(&map, &[("priority.txt", b"selected map")]);
    let missing = fixture.0.join("missing");

    let mut assets = AssetManager::new();
    mount_content_dirs(
        &mut assets,
        &[missing.clone(), defaults],
        &[missing, explicit],
    )
    .unwrap();
    assert_eq!(assets.read("priority.txt").unwrap(), b"explicit");
    assert_eq!(assets.read("loose.txt").unwrap(), b"explicit loose");

    assets.mount_pk3(&map).unwrap();
    assert_eq!(assets.read("priority.txt").unwrap(), b"selected map");
    assert_eq!(assets.read("loose.txt").unwrap(), b"explicit loose");
    assert_eq!(
        assets.mounted_paks().last().unwrap().path,
        map.canonicalize().unwrap()
    );
}
#[test]
fn unsafe_pk3_entries_are_rejected_for_explicit_and_auto_selection_in_both_purity_modes() {
    let cases = [
        (Some("models/arena.bsp"), "models/arena.bsp"),
        (None, "maps//arena.bsp"),
        (None, "maps/../arena.bsp"),
    ];
    for pure in [false, true] {
        validate_pure_map(pure, true).unwrap();
        for &(requested_entry, archive_entry) in &cases {
            let fixture = TestPk3::new(&[(archive_entry, b"invalid map BSP bytes")]);
            let (exact_entry, exact_bytes) = read_pk3_bsp(&fixture.0, requested_entry).unwrap();

            assert_eq!(exact_entry, archive_entry);

            let mut vfs = Vfs::new();
            vfs.mount_pk3(&fixture.0).unwrap();
            let allowed = [vfs.mounted_paks()[0].sha256];
            vfs.set_pure_paks(if pure { Some(&allowed) } else { None });
            let error = read_verified_map_entry(&vfs, &exact_entry, &exact_bytes).unwrap_err();
            assert!(error.contains("unsafe map entry"), "{error}");
        }
    }
}

#[test]
fn loose_map_stems_must_be_safe_after_entry_synthesis() {
    for stem in ["", ".", "..", "arena level", "bad\u{0001}map"] {
        let entry = qf_content::assets::paths::map_bsp(stem);
        let error = validate_map_entry(&entry).unwrap_err();
        assert!(error.contains("unsafe map entry"), "{error}");
    }
}

#[test]
fn uppercase_maps_entry_is_normalized_and_verified_in_both_vfs_modes() {
    let selected_bytes = b"uppercase map BSP bytes";
    let fixture = TestPk3::new(&[("MAPS/arena.BSP", selected_bytes)]);
    let (exact_entry, exact_bytes) = read_pk3_bsp(&fixture.0, None).unwrap();
    assert_eq!(exact_entry, "MAPS/arena.BSP");
    assert_eq!(normalize_map_entry(r"\MAPS\arena.BSP"), "maps/arena.bsp");

    let mut vfs = Vfs::new();
    vfs.mount_pk3(&fixture.0).unwrap();
    let allowed = [vfs.mounted_paks()[0].sha256];
    for pure in [false, true] {
        vfs.set_pure_paks(if pure { Some(&allowed) } else { None });
        let (map_entry, vfs_bytes) =
            read_verified_map_entry(&vfs, &exact_entry, &exact_bytes).unwrap();
        assert_eq!(map_entry, "maps/arena.bsp");
        assert_eq!(vfs_bytes, exact_bytes);
        assert_eq!(sha256_bytes(&vfs_bytes), sha256_bytes(&exact_bytes));
    }
}

#[test]
fn colliding_normalized_case_variants_fail_in_pure_and_non_pure_modes() {
    let selected_bytes = b"selected map BSP bytes";
    let fixture = TestPk3::new(&[
        ("MAPS/arena.BSP", selected_bytes),
        ("maps/arena.bsp", b"colliding map BSP bytes"),
    ]);
    let (exact_entry, exact_bytes) = read_pk3_bsp(&fixture.0, Some("MAPS/arena.BSP")).unwrap();
    let mut vfs = Vfs::new();
    vfs.mount_pk3(&fixture.0).unwrap();
    let allowed = [vfs.mounted_paks()[0].sha256];

    for pure in [false, true] {
        vfs.set_pure_paks(if pure { Some(&allowed) } else { None });
        let error = read_verified_map_entry(&vfs, &exact_entry, &exact_bytes).unwrap_err();
        assert!(error.contains("normalized VFS resolution"));
        assert!(error.contains("MAPS/arena.BSP"));
        assert!(error.contains("SHA-256"));
    }
}

fn mounted_pak(pak_name: &str, path: &str, sha256: [u8; 32]) -> MountedPak {
    MountedPak {
        pak_name: pak_name.to_owned(),
        path: PathBuf::from(path),
        size_bytes: 1,
        sha256,
    }
}

#[test]
fn explicit_pure_requires_a_pk3_map() {
    let error = validate_pure_map(true, false).unwrap_err();
    assert!(error.contains("--pure"));
    assert!(error.contains("loose BSP"));
    assert!(validate_pure_map(false, false).is_ok());
    assert!(validate_pure_map(true, true).is_ok());
}

#[test]
fn distributable_paks_keep_the_selected_map_last_and_unambiguous() {
    let earlier = mounted_pak("map.pk3", "earlier/map.pk3", [1; 32]);
    let other = mounted_pak("base.pk3", "base/base.pk3", [2; 32]);
    let selected_map = mounted_pak("MAP.PK3", "selected/MAP.PK3", [3; 32]);
    let mounted = [earlier, other, selected_map.clone()];

    let paks = distributable_paks(&mounted, Some(&selected_map));

    assert_eq!(paks.last(), Some(&selected_map));
    assert_eq!(paks.len(), 2);
    assert_eq!(paks[0].pak_name, "base.pk3");
    assert_eq!(paks[1].sha256, [3; 32]);
    assert_eq!(
        paks.iter()
            .filter(|pak| pak.pak_name.eq_ignore_ascii_case("map.pk3"))
            .count(),
        1
    );
}

#[test]
fn ready_map_name_rejects_invalid_tokens() {
    assert!(validate_ready_map_name("wbomb1").is_ok());
    assert!(validate_ready_map_name("").is_err());
    assert!(validate_ready_map_name("two words").is_err());
    assert!(validate_ready_map_name(" leading").is_err());
    assert!(validate_ready_map_name("trailing ").is_err());
    assert!(validate_ready_map_name("bad\rmap").is_err());
}

#[test]
fn content_base_url_rejects_https() {
    assert!(validate_base_url("https://example.invalid/paks").is_err());
    assert!(validate_base_url("http://example.invalid/paks").is_ok());
}

#[test]
fn content_base_url_is_preserved_verbatim() {
    let url = "http://content.example.invalid/qf/paks/?channel=stable";
    assert_eq!(validate_base_url(url).unwrap(), url);
}
