// SPDX-License-Identifier: AGPL-3.0-only
//! FAT32 image construction and read-only parsing.
//!
//! These tests never mount the image, write a block device, or run `mkfs`.

use std::fs;

use ozma_usb::fat32::{
    build_fat32_image, fat32_image_from_directory, parse_fat32_boot_sector, parse_fat32_image,
    synthesize_directory_entries, verify_fat32_layout, Fat32ImageBuilder, Fat32Node, Fat32Options,
    FAT32_SECTOR_SIZE,
};

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[test]
fn builder_rejects_image_sizes_that_do_not_fit_usize() {
    if usize::BITS >= 64 {
        return;
    }
    let options = Fat32Options {
        max_image_bytes: u64::MAX,
        total_size_bytes: Some((usize::MAX as u64).saturating_add(1)),
        ..Default::default()
    };
    let error = Fat32ImageBuilder::new("OZMA")
        .with_options(options)
        .build()
        .expect_err("an image larger than usize must be rejected");
    assert!(error.to_string().contains("does not fit in usize"));
}

fn fat_entry(bytes: &[u8], cluster: u32) -> u32 {
    let reserved = read_u16(bytes, 14) as usize;
    let fat_offset = reserved * read_u16(bytes, 11) as usize;
    let offset = fat_offset + cluster as usize * 4;
    read_u32(bytes, offset) & 0x0FFF_FFFF
}

fn data_offset(bytes: &[u8]) -> usize {
    let reserved = read_u16(bytes, 14) as usize;
    let fats = bytes[16] as usize;
    let fat_sectors = read_u32(bytes, 36) as usize;
    (reserved + fats * fat_sectors) * read_u16(bytes, 11) as usize
}

fn fat_string(bytes: &[u8], offset: usize, length: usize) -> String {
    String::from_utf8_lossy(&bytes[offset..offset + length])
        .trim_end_matches([' ', '\0'])
        .to_owned()
}

#[test]
fn builds_a_valid_fat32_image_with_files_and_directories() {
    let image = build_fat32_image(vec![
        Fat32Node::file("hello.txt", b"hello from ozma".to_vec()),
        Fat32Node::file("empty.bin", Vec::new()),
        Fat32Node::directory(
            "docs",
            vec![Fat32Node::file("readme.md", b"# readme\n".to_vec())],
        ),
    ])
    .unwrap();

    // Boot sector / BPB.
    let bytes = image.as_bytes();
    assert_eq!(read_u16(bytes, 11), 512);
    assert_eq!(bytes[13], 1);
    assert_eq!(read_u16(bytes, 14), 32);
    assert_eq!(bytes[16], 2);
    assert_eq!(read_u16(bytes, 17), 0);
    assert_eq!(read_u16(bytes, 19), 0);
    assert_eq!(read_u16(bytes, 22), 0);
    assert_eq!(read_u32(bytes, 36), image.layout().fat_sectors);
    assert_eq!(read_u32(bytes, 44), 2);
    assert_eq!(&bytes[82..90], b"FAT32   ");
    assert_eq!(&bytes[510..512], &[0x55, 0xAA]);
    assert_eq!(&bytes[6 * 512..6 * 512 + 512], &bytes[..512]);
    assert_eq!(fat_string(bytes, 71, 11), "OZMA");

    // FAT32 geometry and chains.
    assert!(image.layout().total_clusters >= 65_525);
    assert_eq!(fat_entry(bytes, 0) & 0x0FFF_FFF8, 0x0FFF_FFF8);
    assert_eq!(fat_entry(bytes, 1), 0x0FFF_FFFF);
    assert_eq!(fat_entry(bytes, 2), 0x0FFF_FFFF);

    let info = image.info();
    assert_eq!(info.label, "OZMA");
    assert_eq!(info.bytes_per_sector, 512);
    assert_eq!(info.cluster_size, 512);
    assert_eq!(info.root_cluster, 2);

    let hello = image
        .entries()
        .iter()
        .find(|entry| entry.name == "hello.txt")
        .expect("hello.txt");
    assert!(!hello.is_dir);
    assert_eq!(hello.size_bytes, 15);
    assert!(hello.first_cluster >= 3);
    assert_eq!(hello.clusters, vec![hello.first_cluster]);
    assert_eq!(fat_entry(bytes, hello.first_cluster), 0x0FFF_FFFF);

    let start = data_offset(bytes) + (hello.first_cluster as usize - 2) * 512;
    assert_eq!(&bytes[start..start + 15], b"hello from ozma");

    let empty = image
        .entries()
        .iter()
        .find(|entry| entry.name == "empty.bin")
        .expect("empty.bin");
    assert_eq!(empty.size_bytes, 0);
    assert_eq!(empty.first_cluster, 0);
    assert!(empty.clusters.is_empty());

    let readme = image
        .entries()
        .iter()
        .find(|entry| entry.name == "docs/readme.md")
        .expect("docs/readme.md");
    let start = data_offset(bytes) + (readme.first_cluster as usize - 2) * 512;
    assert_eq!(&bytes[start..start + 9], b"# readme\n");

    // Root directory contains a volume label and at least one LFN entry for
    // the lowercase names. Files are marked read-only.
    let root = &bytes[data_offset(bytes)..data_offset(bytes) + 512];
    assert!(root[11] == 0x08 || root[11] == 0x0F);
    assert!((0..(root.len() / 32)).any(|idx| root[idx * 32 + 11] == 0x0F));
    assert!((0..(root.len() / 32))
        .any(|idx| root[idx * 32 + 11] & 0x01 != 0 && root[idx * 32 + 11] & 0x10 == 0));

    // Independent parser agrees with the builder.
    let parsed = parse_fat32_image(bytes).unwrap();
    assert_eq!(parsed, *info);
    assert!(image.is_read_only());
}

#[test]
fn builds_from_a_host_directory_without_following_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("visible.txt"), b"visible").unwrap();
    fs::write(temp.path().join(".hidden"), b"hidden").unwrap();
    fs::create_dir(temp.path().join("nested")).unwrap();
    fs::write(temp.path().join("nested/inner.txt"), b"inner").unwrap();
    fs::write(temp.path().join("outside.txt"), b"outside").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            temp.path().join("outside.txt"),
            temp.path().join("nested/link.txt"),
        )
        .unwrap();
    }

    let image = fat32_image_from_directory(temp.path()).unwrap();
    let names = image
        .entries()
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"visible.txt"));
    assert!(names.contains(&"nested/inner.txt"));
    assert!(!names.contains(&".hidden"));
    assert!(!names.contains(&"nested/link.txt"));
}

#[test]
fn builder_enforces_size_file_count_and_name_bounds() {
    let mut options = Fat32Options::with_label("TEST");
    options.max_file_bytes = 4;
    let mut builder = Fat32ImageBuilder::new("TEST").with_options(options);
    assert_eq!(
        builder
            .add_file("too-big.bin", vec![0u8; 5])
            .unwrap_err()
            .kind(),
        "invalid-media"
    );

    let mut options = Fat32Options::with_label("TEST");
    options.max_files = 1;
    let mut builder = Fat32ImageBuilder::new("TEST").with_options(options);
    builder.add_file("one.txt", b"1".to_vec()).unwrap();
    assert_eq!(
        builder
            .add_file("two.txt", b"2".to_vec())
            .unwrap_err()
            .kind(),
        "invalid-media"
    );

    let mut builder = Fat32ImageBuilder::new("TEST");
    assert_eq!(
        builder
            .add_file("../escape", b"x".to_vec())
            .unwrap_err()
            .kind(),
        "invalid-media"
    );
    assert_eq!(
        builder
            .add_file("bad\0name", b"x".to_vec())
            .unwrap_err()
            .kind(),
        "invalid-media"
    );

    let mut options = Fat32Options::with_label("");
    options.label.clear();
    let mut builder = Fat32ImageBuilder::new("").with_options(options);
    assert_eq!(
        builder.add_file("x.txt", b"x".to_vec()).unwrap_err().kind(),
        "invalid-media"
    );
}

#[test]
fn long_names_and_short_name_collisions_stay_unique() {
    let image = build_fat32_image(vec![
        Fat32Node::file("averylongfilename1.txt", b"one".to_vec()),
        Fat32Node::file("averylongfilename2.txt", b"two".to_vec()),
    ])
    .unwrap();

    let names = image
        .entries()
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"averylongfilename1.txt"));
    assert!(names.contains(&"averylongfilename2.txt"));

    let bytes = image.as_bytes();
    let root = &bytes[data_offset(bytes)..data_offset(bytes) + 512];
    let mut short_names = Vec::new();
    for idx in 0..(root.len() / 32) {
        let entry = &root[idx * 32..(idx + 1) * 32];
        if entry[0] == 0 {
            break;
        }
        if entry[11] != 0x0F && entry[11] & 0x08 == 0 {
            short_names.push(entry[..11].to_vec());
        }
    }
    assert_eq!(short_names.len(), 2);
    assert_ne!(short_names[0], short_names[1]);
}

#[test]
fn parser_rejects_corrupt_boot_sectors() {
    let image = build_fat32_image(vec![Fat32Node::file("x.txt", b"x".to_vec())]).unwrap();
    let mut bytes = image.as_bytes().to_vec();

    bytes[510] = 0;
    bytes[511] = 0;
    assert_eq!(
        parse_fat32_image(&bytes).unwrap_err().kind(),
        "invalid-media"
    );

    let mut bytes = image.as_bytes().to_vec();
    bytes[82..90].copy_from_slice(b"FAT16   ");
    assert_eq!(
        parse_fat32_image(&bytes).unwrap_err().kind(),
        "invalid-media"
    );
}

#[test]
fn parser_rejects_overflowing_fat_region_geometry() {
    let image = build_fat32_image(vec![Fat32Node::file("x.txt", b"x".to_vec())]).unwrap();
    let mut bytes = image.as_bytes().to_vec();
    bytes[16] = u8::MAX;
    bytes[36..40].copy_from_slice(&u32::MAX.to_le_bytes());

    assert_eq!(
        parse_fat32_boot_sector(&bytes).unwrap_err().kind(),
        "invalid-media"
    );
}

#[test]
fn verify_fat32_layout_accepts_valid_multi_file_image() {
    let image = build_fat32_image(vec![
        Fat32Node::file("alpha.txt", b"alpha".to_vec()),
        Fat32Node::file("beta.bin", vec![0xAB; 1024]),
        Fat32Node::directory("sub", vec![Fat32Node::file("gamma.log", b"gamma".to_vec())]),
    ])
    .unwrap();

    let summary = verify_fat32_layout(image.as_bytes()).unwrap();
    assert_eq!(summary.label, "OZMA");
    assert_eq!(summary.bytes_per_sector, 512);
    assert_eq!(summary.sectors_per_cluster, 1);
    assert_eq!(summary.cluster_size, 512);
    assert_eq!(summary.reserved_sectors, 32);
    assert_eq!(summary.num_fats, 2);
    assert_eq!(summary.fat_sectors, image.layout().fat_sectors);
    assert_eq!(summary.total_sectors, image.layout().total_sectors);
    assert_eq!(summary.total_clusters, image.layout().total_clusters);
    assert_eq!(summary.root_cluster, 2);
    assert_eq!(summary.data_start_sector, image.layout().data_start_sector);
    assert_eq!(summary.total_bytes, image.layout().total_bytes());
    assert_eq!(summary.root_entries, 3);
    assert!(summary.fats_consistent);
}

#[test]
fn verify_fat32_layout_rejects_corrupt_bpb_root_cluster_and_fat_mirrors() {
    let image = build_fat32_image(vec![
        Fat32Node::file("one.txt", b"one".to_vec()),
        Fat32Node::file("two.txt", b"two".to_vec()),
    ])
    .unwrap();

    // Corrupt 0xAA55 boot signature.
    let mut bad_sig = image.as_bytes().to_vec();
    bad_sig[510] = 0x00;
    bad_sig[511] = 0x00;
    assert_eq!(
        verify_fat32_layout(&bad_sig).unwrap_err().kind(),
        "invalid-media"
    );

    // Unsupported bytes-per-sector (e.g. 513).
    let mut bad_bps = image.as_bytes().to_vec();
    bad_bps[11..13].copy_from_slice(&513u16.to_le_bytes());
    assert_eq!(
        verify_fat32_layout(&bad_bps).unwrap_err().kind(),
        "invalid-media"
    );

    // Non-power-of-two sectors-per-cluster.
    let mut bad_spc = image.as_bytes().to_vec();
    bad_spc[13] = 3;
    assert_eq!(
        verify_fat32_layout(&bad_spc).unwrap_err().kind(),
        "invalid-media"
    );

    // Root cluster below 2.
    let mut low_root = image.as_bytes().to_vec();
    low_root[44..48].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(
        verify_fat32_layout(&low_root).unwrap_err().kind(),
        "invalid-media"
    );

    // Root cluster outside data region.
    let mut high_root = image.as_bytes().to_vec();
    let oob_cluster = image.layout().total_clusters + 10;
    high_root[44..48].copy_from_slice(&oob_cluster.to_le_bytes());
    assert_eq!(
        verify_fat32_layout(&high_root).unwrap_err().kind(),
        "invalid-media"
    );

    // Divergent second FAT copy (mirror inconsistency).
    let mut bad_mirror = image.as_bytes().to_vec();
    let fat2_offset = (image.layout().reserved_sectors as usize
        + image.layout().fat_sectors as usize)
        * FAT32_SECTOR_SIZE;
    bad_mirror[fat2_offset + 12] ^= 0xFF;
    assert_eq!(
        verify_fat32_layout(&bad_mirror).unwrap_err().kind(),
        "invalid-media"
    );

    // Corrupt FAT[0] media descriptor in both copies.
    let mut bad_fat0 = image.as_bytes().to_vec();
    let fat1_offset = image.layout().reserved_sectors as usize * FAT32_SECTOR_SIZE;
    bad_fat0[fat1_offset..fat1_offset + 4].copy_from_slice(&0u32.to_le_bytes());
    bad_fat0[fat2_offset..fat2_offset + 4].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(
        verify_fat32_layout(&bad_fat0).unwrap_err().kind(),
        "invalid-media"
    );
}

#[test]
fn synthesize_directory_entries_encodes_multiple_files_and_directories() {
    let raw = synthesize_directory_entries(&[
        Fat32Node::file("ALPHA.TXT", b"alpha".to_vec()),
        Fat32Node::file("long-file-name.bin", vec![1u8; 600]),
        Fat32Node::file("empty.dat", Vec::new()),
        Fat32Node::directory(
            "nested",
            vec![Fat32Node::file("inner.txt", b"inner".to_vec())],
        ),
    ])
    .unwrap();

    assert!(raw.len() >= FAT32_SECTOR_SIZE);
    assert_eq!(raw.len() % FAT32_SECTOR_SIZE, 0);

    let mut short_entries = Vec::new();
    let mut lfn_count = 0usize;
    let mut saw_terminator = false;
    for idx in 0..(raw.len() / 32) {
        let entry = &raw[idx * 32..(idx + 1) * 32];
        if entry[0] == 0x00 {
            saw_terminator = true;
            break;
        }
        if entry[11] == 0x0F {
            lfn_count += 1;
            continue;
        }
        let name = fat_string(entry, 0, 11);
        let attr = entry[11];
        let cluster = ((u32::from(read_u16(entry, 20))) << 16) | u32::from(read_u16(entry, 26));
        let size = read_u32(entry, 28);
        short_entries.push((name, attr, cluster, size));
    }

    assert!(saw_terminator);
    assert!(lfn_count > 0);
    assert_eq!(short_entries.len(), 4);
    assert!(short_entries
        .iter()
        .any(|(name, attr, cluster, size)| name.starts_with("ALPHA")
            && (*attr & 0x01) != 0
            && *cluster >= 2
            && *size == 5));
    assert!(short_entries
        .iter()
        .any(|(_, attr, cluster, size)| (*attr & 0x01) != 0 && *cluster == 0 && *size == 0));
    assert!(short_entries
        .iter()
        .any(|(_, attr, cluster, size)| (*attr & 0x10) != 0 && *cluster >= 2 && *size == 0));

    // Invalid names are rejected.
    assert_eq!(
        synthesize_directory_entries(&[Fat32Node::file("bad\0name", b"x".to_vec())])
            .unwrap_err()
            .kind(),
        "invalid-media"
    );
}

#[test]
fn rejects_file_size_bounds_that_do_not_fit_fat32_directory_entries() {
    let options = Fat32Options {
        max_file_bytes: u64::from(u32::MAX) + 1,
        ..Default::default()
    };
    let error = options
        .validate()
        .expect_err("oversized file bound must be rejected");
    assert!(error.to_string().contains("32-bit file-size field"));
}
