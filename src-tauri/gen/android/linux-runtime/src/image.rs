use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use std::{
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
    unpack(root, file)?;
    // The service publishes <uuid>.partial as <uuid> only after all links
    // have been repaired. Never resolve a link against the old installation.
    #[cfg(unix)]
    relocate_proot_links(root, &root.with_extension(""))?;
    Ok(())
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
                .is_some_and(|id| {
                    id.len() == 36
                        && id.bytes().enumerate().all(|(i, c)| {
                            if matches!(i, 8 | 13 | 18 | 23) {
                                c == b'-'
                            } else {
                                c.is_ascii_hexdigit()
                            }
                        })
                })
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
    )
}

// The destination is always a fresh, private staging directory. No merging
// with an existing guest. Do not follow links when restoring or counting.
fn unpack(root: &Path, file: impl Read) -> io::Result<()> {
    fs::create_dir(root)?;
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    for item in archive.entries()? {
        let mut entry = item?;
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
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
        if !entry.unpack_in(root)? {
            return Err(io::Error::other("文件未能解压到新环境内"));
        }
    }
    // Validate the gzip footer too: tar EOF precedes the compressed checksum.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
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
