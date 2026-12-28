use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use std::{
    cell::RefCell,
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path},
};

fn magic() -> String {
    format!("Marcel Linux backup 1 {}\n", std::env::consts::ARCH)
}

pub fn backup(root: &Path, mut file: impl Write) -> io::Result<()> {
    file.write_all(magic().as_bytes())?;
    let mut writer = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
    writer.follow_symlinks(false);
    writer.append_dir_all(".", root)?;
    writer.into_inner()?.finish()?.flush()
}

pub fn restore(root: &Path, mut file: impl Read) -> io::Result<()> {
    let header = magic();
    let mut read = vec![0u8; header.len()];
    file.read_exact(&mut read)?;
    if read != header.as_bytes() {
        return Err(io::Error::other(
            "请选择由同一处理器架构导出的 Marcel Linux 备份",
        ));
    }
    // The service publishes <uuid>.partial as <uuid> only after all links
    // have been repaired. Never resolve a link against the old installation.
    unpack(root, file, Some(&root.with_extension("")))
}

#[cfg(any(unix, test))]
pub(crate) fn guest_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

// PRoot's --link2symlink represents a hard link as two symlinks ending in
// .l2s.* files, both addressed by the original Android app's absolute path.
// The user profile and UUID can differ on restore. This also handles v1
// archives made before relocation was implemented.
#[cfg(any(unix, test))]
fn relocated_target(target: &Path, destination: &Path) -> Option<std::path::PathBuf> {
    if !target.has_root()
        || !target.file_name()?.as_encoded_bytes().starts_with(b".l2s.")
        || target.components().any(|c| c == Component::ParentDir)
    {
        return None;
    }
    let old_root = target.ancestors().find(|ancestor| {
        ancestor
            .parent()
            .is_some_and(|p| p.ends_with("com.marcel.ssh.linux/files/guests"))
            && ancestor
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(guest_id)
    })?;
    Some(destination.join(target.strip_prefix(old_root).ok()?))
}

#[cfg(unix)]
fn relocate_proot_links(staging: &Path, destination: &Path) -> io::Result<()> {
    let mut dirs = vec![staging.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(dir)? {
            let item = item?;
            let kind = item.file_type()?;
            if kind.is_dir() {
                dirs.push(item.path());
            } else if kind.is_symlink() {
                let link = item.path();
                if let Some(target) = relocated_target(&fs::read_link(&link)?, destination) {
                    fs::remove_file(&link)?;
                    std::os::unix::fs::symlink(target, link)?;
                }
            }
        }
    }
    Ok(())
}

pub fn install(root: &Path, file: &mut fs::File, offset: i64, length: i64) -> io::Result<()> {
    file.seek(SeekFrom::Start(
        offset.try_into().map_err(io::Error::other)?,
    ))?;
    unpack(
        root,
        file.take(length.try_into().map_err(io::Error::other)?),
        None,
    )
}

// Deferred tar directory entries borrow the archive. Keep the decoder accessible
// so we can verify the gzip footer before applying restrictive directory modes.
struct TarInput<'a, R>(&'a RefCell<R>);

impl<R: Read> Read for TarInput<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(buf)
    }
}

// The destination is always a fresh, private staging directory. No merging
// with an existing guest. Do not follow links when restoring or counting.
fn unpack(root: &Path, file: impl Read, _link_destination: Option<&Path>) -> io::Result<()> {
    fs::create_dir(root)?;
    let decoder = RefCell::new(GzDecoder::new(file));
    let mut archive = tar::Archive::new(TarInput(&decoder));
    let mut directories = Vec::new();
    for item in archive.entries()? {
        let mut entry = item?;
        let kind = entry.header().entry_type();
        // append_dir_all can encode a file with holes as GNUSparse on Android.
        if !(kind.is_file() || kind.is_gnu_sparse() || kind.is_dir() || kind.is_symlink()) {
            continue;
        }
        let path = entry.path()?;
        if path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(io::Error::other("备份中的路径无效"));
        }
        if path.components().all(|c| c == Component::CurDir) {
            continue;
        }
        // Like tar::Archive::unpack, let descendants create writable parents.
        // Keep unpack_in's destination checks for the directory entries too.
        if kind.is_dir() {
            directories.push((path.components().count(), entry));
        } else if !entry.unpack_in(root)? {
            return Err(io::Error::other("文件未能解压到新环境内"));
        }
    }
    // Tar EOF precedes the compressed checksum. Reject broken images while the
    // staging tree is still writable, before any link or directory fixups.
    io::copy(&mut *decoder.borrow_mut(), &mut io::sink())?;
    validate_guest(root)?;
    // Relocation also writes to parent directories. Finish it before restoring
    // the archived permissions, children first, including empty directories.
    #[cfg(unix)]
    if let Some(destination) = _link_destination {
        relocate_proot_links(root, destination)?;
    }
    directories.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
    for (_, mut directory) in directories {
        if !directory.unpack_in(root)? {
            return Err(io::Error::other("文件未能解压到新环境内"));
        }
    }
    // Keep the final check: the archive may have made usr inaccessible.
    validate_guest(root)
}

fn validate_guest(root: &Path) -> io::Result<()> {
    let canonical = root.canonicalize()?;
    for path in ["usr/bin/bash", "usr/lib/openssh/sftp-server"] {
        if !root
            .join(path)
            .canonicalize()
            .is_ok_and(|path| path.starts_with(&canonical) && path.is_file())
        {
            return Err(io::Error::other("环境不完整，缺少终端或文件服务"));
        }
    }
    Ok(())
}

pub fn size(root: &Path) -> u64 {
    measure(root).0
}

pub fn measure(root: &Path) -> (u64, bool) {
    let mut bytes = 0u64;
    let mut partial = false;
    let mut stack = vec![root.to_owned()];
    while let Some(path) = stack.pop() {
        let stat = match path.symlink_metadata() {
            Ok(stat) => stat,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                partial = true;
                continue;
            }
        };
        if stat.is_dir() {
            match path.read_dir() {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(child) => stack.push(child.path()),
                            Err(_) => partial = true,
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => partial = true,
            }
        } else {
            bytes = bytes.saturating_add(stat.len());
        }
    }
    (bytes, partial)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(dir: &Path) -> Vec<u8> {
        let base = dir.join("source");
        fs::create_dir_all(base.join("usr/bin")).unwrap();
        fs::create_dir_all(base.join("usr/lib/openssh")).unwrap();
        fs::create_dir_all(base.join("root/Downloads")).unwrap();
        fs::write(base.join("usr/bin/bash"), b"shell").unwrap();
        fs::write(base.join("usr/lib/openssh/sftp-server"), b"sftp").unwrap();
        fs::write(base.join("root/Downloads/中文.txt"), "资料").unwrap();
        let mut data = Vec::new();
        backup(&base, &mut data).unwrap();
        data
    }

    #[cfg(unix)]
    #[test]
    fn measuring_guest_files_does_not_follow_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let guest = temp.path().join("guest");
        let phone = temp.path().join("phone");
        fs::create_dir(&guest).unwrap();
        fs::create_dir(&phone).unwrap();
        fs::write(guest.join("guest-file"), [0; 7]).unwrap();
        fs::write(phone.join("phone-file"), [0; 1000]).unwrap();
        let link = guest.join("phone");
        std::os::unix::fs::symlink(&phone, &link).unwrap();
        assert_eq!(
            measure(&guest),
            (7 + link.symlink_metadata().unwrap().len(), false)
        );
        assert_eq!(measure(&guest.join("missing")), (0, false));
    }

    #[test]
    fn restored_copy_is_independent_and_cannot_replace_an_existing_environment() {
        let temp = tempfile::tempdir().unwrap();
        let original = sample(temp.path());
        let output = temp.path().join("restored");
        restore(&output, &original[..]).unwrap();
        assert_eq!(size(&output), size(&temp.path().join("source")));
        let file = output.join("root/Downloads/中文.txt");
        assert_eq!(fs::read_to_string(&file).unwrap(), "资料");
        fs::write(&file, "已修改").unwrap();
        assert!(restore(&output, &original[..]).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "已修改");
        assert_eq!(
            fs::read_to_string(temp.path().join("source/root/Downloads/中文.txt")).unwrap(),
            "资料"
        );
    }

    #[test]
    fn restore_keeps_gnu_sparse_files_and_the_data_after_a_hole() {
        let temp = tempfile::tempdir().unwrap();
        let mut data = magic().into_bytes();
        let mut tar = tar::Builder::new(GzEncoder::new(&mut data, Compression::fast()));

        // Android's tar builder detects holes, but the Windows test host does not.
        // Write the GNU header explicitly so the fixture is sparse on every host.
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o600);
        h.set_entry_type(tar::EntryType::GNUSparse);
        h.set_size(4);
        let gnu = h.as_gnu_mut().unwrap();
        gnu.set_real_size(8196);
        gnu.sparse[0].set_offset(8192);
        gnu.sparse[0].set_length(4);
        tar.append_data(&mut h, "root/disk.img", &b"TAIL"[..])
            .unwrap();
        for path in [
            "usr/bin/bash",
            "usr/lib/openssh/sftp-server",
            "root/normal.bin",
        ] {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o755);
            h.set_size(2);
            tar.append_data(&mut h, path, &b"ok"[..]).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();

        let output = temp.path().join("restored");
        restore(&output, &data[..]).unwrap();
        assert_eq!(fs::read(output.join("root/normal.bin")).unwrap(), b"ok");
        let disk = fs::read(output.join("root/disk.img")).unwrap();
        assert_eq!(disk.len(), 8196);
        assert!(disk[..8192].iter().all(|&byte| byte == 0));
        assert_eq!(&disk[8192..], b"TAIL");
    }

    #[test]
    fn proot_links_relocate_both_hops_but_leave_normal_symlinks_unchanged() {
        let old = Path::new(
            "/data/user/11/com.marcel.ssh.linux/files/guests/789e91aa-8a0d-4316-b9ce-7bef0e76a7d2",
        );
        let new = Path::new("/new/guest");
        for path in ["root/下载/.l2s..文件0001", "root/下载/.l2s..文件0001.0001"] {
            assert_eq!(relocated_target(&old.join(path), new), Some(new.join(path)));
        }
        for path in [
            old.join("root/normal"),
            old.join("../.l2s.bad"),
            "/bin/bash".into(),
            "root/.l2s.local".into(),
            "/tmp/.l2s.unrelated".into(),
        ] {
            assert_eq!(relocated_target(&path, new), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn restore_populates_read_only_directories_and_repairs_links_before_applying_modes() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let temp = tempfile::tempdir().unwrap();
        sample(temp.path());
        let original = temp.path().join("source");
        let parent = original.join("root");
        let child = parent.join("Downloads");
        let old = Path::new(
            "/data/user/11/com.marcel.ssh.linux/files/guests/789e91aa-8a0d-4316-b9ce-7bef0e76a7d2",
        );
        fs::create_dir(child.join("empty")).unwrap();
        fs::write(child.join(".l2s.data"), b"body").unwrap();
        symlink(old.join("root/Downloads/.l2s.data"), child.join("data")).unwrap();
        fs::set_permissions(&child, fs::Permissions::from_mode(0o500)).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();
        let mut data = Vec::new();
        backup(&original, &mut data).unwrap();
        for path in [parent, child] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }

        let copy = temp.path().join("new");
        let staging = copy.with_extension("partial");
        restore(&staging, &data[..]).unwrap();
        fs::rename(staging, &copy).unwrap();
        let parent = copy.join("root");
        let child = parent.join("Downloads");
        assert_eq!(fs::read(child.join("data")).unwrap(), b"body");
        assert_eq!(fs::read_to_string(child.join("中文.txt")).unwrap(), "资料");
        assert!(child.join("empty").is_dir());
        for (path, mode) in [(parent, 0o555), (child, 0o500)] {
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, mode);
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn deferred_directory_cannot_follow_a_link_outside_the_guest() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        sample(temp.path());
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let mode = outside.metadata().unwrap().permissions().mode();
        for path in ["alias", "alias/subdir"] {
            let mut data = magic().into_bytes();
            let mut tar = tar::Builder::new(GzEncoder::new(&mut data, Compression::fast()));
            tar.append_dir_all(".", temp.path().join("source")).unwrap();
            let mut dir = tar::Header::new_gnu();
            dir.set_entry_type(tar::EntryType::Directory);
            dir.set_mode(0o555);
            dir.set_size(0);
            tar.append_data(&mut dir, path, io::empty()).unwrap();
            let mut link = tar::Header::new_gnu();
            link.set_entry_type(tar::EntryType::Symlink);
            link.set_size(0);
            tar.append_link(&mut link, "alias", &outside).unwrap();
            tar.into_inner().unwrap().finish().unwrap();

            let staging = temp.path().join(path.replace('/', "-"));
            assert!(restore(&staging, &data[..]).is_err());
            assert_eq!(outside.metadata().unwrap().permissions().mode(), mode);
            assert!(!outside.join("subdir").exists());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reject_corruption_before_locking_the_tree_then_clean_up_retry_and_delete() {
        use crate::removal::remove;
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        sample(temp.path());
        let original = temp.path().join("source");
        let dir = original.join("root/Downloads");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let mut valid = Vec::new();
        backup(&original, &mut valid).unwrap();
        let mut corrupt = valid.clone();
        corrupt[valid.len() - 8] ^= 0xff; // gzip CRC
        fs::remove_file(original.join("usr/lib/openssh/sftp-server")).unwrap();
        let mut incomplete = Vec::new();
        backup(&original, &mut incomplete).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();

        let guests = temp.path().join("com.marcel.ssh.linux/files/guests");
        fs::create_dir_all(&guests).unwrap();
        let guest = guests.join("789e91aa-8a0d-4316-b9ce-7bef0e76a7d2");
        let staging = guest.with_extension("partial");
        for broken in [corrupt, incomplete] {
            assert!(restore(&staging, &broken[..]).is_err());
            let dir = staging.join("root/Downloads");
            assert_ne!(dir.metadata().unwrap().permissions().mode() & 0o200, 0);
            remove(&staging).unwrap();
            assert!(!staging.exists());
        }
        restore(&staging, &valid[..]).unwrap();
        fs::rename(&staging, &guest).unwrap();
        let dir = guest.join("root/Downloads");
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o555);
        assert_eq!(fs::read_to_string(dir.join("中文.txt")).unwrap(), "资料");
        remove(&guest).unwrap();
        assert!(!guest.exists());
    }

    #[cfg(unix)]
    #[test]
    fn restored_link_survives_removal_of_its_original_guest() {
        let temp = tempfile::tempdir().unwrap();
        sample(temp.path());
        let guests = temp.path().join("com.marcel.ssh.linux/files/guests");
        fs::create_dir_all(&guests).unwrap();
        let original = guests.join("789e91aa-8a0d-4316-b9ce-7bef0e76a7d2");
        fs::rename(temp.path().join("source"), &original).unwrap();
        let file = original.join("root/data");
        let first = original.join("root/.l2s.data0001");
        let second = original.join("root/.l2s.data0001.0001");
        fs::write(&second, b"original").unwrap();
        std::os::unix::fs::symlink(&second, &first).unwrap();
        std::os::unix::fs::symlink(&first, &file).unwrap();
        let mut data = Vec::new();
        backup(&original, &mut data).unwrap();
        let copy = guests.join("new");
        let staging = copy.with_extension("partial");
        restore(&staging, &data[..]).unwrap();
        fs::rename(&staging, &copy).unwrap();
        fs::write(copy.join("root/data"), b"copy").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"original");
        fs::remove_dir_all(original).unwrap();
        assert_eq!(fs::read(copy.join("root/data")).unwrap(), b"copy");
    }

    #[test]
    fn interrupted_or_wrong_architecture_export_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let mut data = sample(temp.path());
        assert!(restore(&temp.path().join("cut"), &data[..data.len() - 4]).is_err());
        data[magic().len() - 2] = b'x';
        let other = temp.path().join("other");
        assert!(restore(&other, &data[..]).is_err());
        assert!(!other.exists());
    }

    #[test]
    fn reject_entries_outside_staging_or_missing_the_terminal() {
        let temp = tempfile::tempdir().unwrap();
        for (filename, subdir) in [("../escaped", "escaping"), ("a.txt", "incomplete")] {
            let mut data = magic().into_bytes();
            let mut tar = tar::Builder::new(GzEncoder::new(&mut data, Compression::fast()));
            let mut h = tar::Header::new_gnu();
            h.as_mut_bytes()[..filename.len()].copy_from_slice(filename.as_bytes());
            h.set_mode(0o600);
            h.set_size(1);
            h.set_cksum();
            tar.append(&h, &b"a"[..]).unwrap();
            tar.into_inner().unwrap().finish().unwrap();
            let result = restore(&temp.path().join(subdir), &data[..]);
            assert!(result.is_err());
            assert!(!temp.path().join("escaped").exists());
        }
    }

    #[test]
    fn bundled_image_reads_only_the_apk_asset() {
        let temp = tempfile::tempdir().unwrap();
        let data = sample(temp.path());
        let compressed = &data[magic().len()..];
        let mut apk = tempfile::tempfile().unwrap();
        apk.write_all(b"prefix").unwrap();
        apk.write_all(compressed).unwrap();
        apk.write_all(b"suffix").unwrap();
        let root = temp.path().join("guest");
        install(&root, &mut apk, 6, compressed.len() as i64).unwrap();
        assert!(root.join("usr/bin/bash").is_file());
    }
}
