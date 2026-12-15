//! The local disk through a symlinked folder, as the container links `storage/app/private/epg`
//! and the other data folders to the config volume (`start-container`). The framework's disk
//! follows them through `patches/laravel-rust-http`.

use futures_util::TryStreamExt;
use laravel::config::filesystems::DiskConfig;
use laravel::prelude::*;
use laravel::storage;
use std::path::PathBuf;

fn local_root() -> PathBuf {
    match laravel::config().filesystems.disks.get("local") {
        Some(DiskConfig::Local(disk)) => disk.root.clone(),
        _ => panic!("the local disk is a local directory"),
    }
}

#[laravel::test]
async fn the_local_disk_follows_a_folder_linked_outside_its_root(_app: Application) -> laravel::Result<()> {
    let outside = tempfile::tempdir()?;
    let root = local_root();
    std::fs::create_dir_all(&root)?;
    // The temporary directory's own name keeps the link's unique among parallel tests
    let unique = outside
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("folder");
    let name = format!("linked-{}", unique.trim_start_matches('.'));
    std::os::unix::fs::symlink(outside.path(), root.join(&name))?;
    let disk = storage::disk("local")?;

    disk.make_directory(&format!("{name}/guide")).await?;
    disk.put(&format!("{name}/guide/epg.xml"), "<tv/>").await?;
    assert_eq!(std::fs::read_to_string(outside.path().join("guide/epg.xml"))?, "<tv/>");
    assert_eq!(disk.get(&format!("{name}/guide/epg.xml")).await?.as_ref(), b"<tv/>");
    assert!(disk.exists(&format!("{name}/guide/epg.xml")).await?);
    assert!(disk.directory_exists(&name).await?);
    let files: Vec<String> = disk.all_files(&name).try_collect().await?;
    assert_eq!(files, [format!("{name}/guide/epg.xml")]);

    // A move into the link and back out of it
    disk.put(&format!("{name}-plain.txt"), "moved").await?;
    disk.move_to(&format!("{name}-plain.txt"), &format!("{name}/moved.txt"))
        .await?;
    assert!(outside.path().join("moved.txt").is_file());
    disk.move_to(&format!("{name}/moved.txt"), &format!("{name}-back.txt"))
        .await?;
    assert_eq!(disk.get(&format!("{name}-back.txt")).await?.as_ref(), b"moved");
    disk.delete(&format!("{name}-back.txt")).await?;

    // `..` still can't leave the disk, through the link or not
    assert!(disk.get(&format!("{name}/../../../../../../etc/hosts")).await.is_err());
    assert!(disk.get("../../../../../../etc/hosts").await.is_err());

    // Deleting the linked folder removes the link, not the folder it points to
    disk.delete_directory(&name).await?;
    assert!(!root.join(&name).exists());
    assert!(outside.path().join("guide/epg.xml").is_file());
    Ok(())
}
