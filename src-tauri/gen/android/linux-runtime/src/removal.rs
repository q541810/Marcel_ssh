//! Only LinuxService's delete/failed-restore paths, after the guest has stopped.
use std::{
    ffi::CString,
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::PermissionsExt,
    },
    path::{Component, Path, PathBuf},
};

// As in SharedFiles, every child operation starts from an open parent and a
// single name. O_PATH also pins directories without owner read permission.
fn open_dir(path: &Path) -> io::Result<fs::File> {
    // std::fs::OpenOptions masks out O_PATH. Do not reopen by name to chmod.
    let name = CString::new(path.as_os_str().as_encoded_bytes())?;
    let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: name lives through open. No create flags, no mode argument.
    let fd = unsafe { libc::open(name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful open returned a new, exclusively owned descriptor.
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

fn pinned(dir: &fs::File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

// The service derives these private roots from Context and its UUID registry.
// Never apply the permissions fallback to a user path or to the storage root.
fn parent_dir(root: &Path) -> io::Result<(fs::File, &str)> {
    let invalid = || io::Error::other("无效的环境删除路径");
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(invalid)?;
    let parent = root.parent().ok_or_else(invalid)?;
    let (base, storage, id) = if parent.ends_with("com.marcel.ssh.linux/files/guests") {
        (
            "files",
            "guests",
            name.strip_suffix(".partial").unwrap_or(name),
        )
    } else if parent.ends_with("com.marcel.ssh.linux/cache/proot") {
        ("cache", "proot", name)
    } else {
        return Err(invalid());
    };
    if !root.is_absolute()
        || root.components().any(|c| c == Component::ParentDir)
        || !crate::image::guest_id(id)
    {
        return Err(invalid());
    }
    let app = open_dir(parent.ancestors().nth(2).ok_or_else(invalid)?)?;
    let base = open_dir(&pinned(&app).join(base))?;
    Ok((open_dir(&pinned(&base).join(storage))?, name))
}

pub(crate) fn remove(root: &Path) -> io::Result<()> {
    let (parent, name) = match parent_dir(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let target = pinned(&parent).join(name);
    match fs::remove_dir_all(&target) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => remove_protected(target),
        result => result,
    }
}

struct Directory {
    handle: fs::File,
    restore: Option<fs::Permissions>,
}

impl Drop for Directory {
    fn drop(&mut self) {
        if let Some(original) = self.restore.take() {
            let _ = fs::set_permissions(pinned(&self.handle), original);
        }
    }
}

fn enter(path: PathBuf) -> io::Result<(PathBuf, Directory, fs::ReadDir)> {
    let handle = open_dir(&path)?;
    let original = handle.metadata()?.permissions();
    let current = pinned(&handle);
    let mut dir = Directory {
        handle,
        restore: None,
    };
    // Only owner access on a pinned directory. Never chmod a regular file:
    // it may have other hard links. Restore the old mode if deletion fails.
    if original.mode() & 0o700 != 0o700 {
        fs::set_permissions(&current, fs::Permissions::from_mode(0o700))?;
        dir.restore = Some(original);
    }
    Ok((path, dir, fs::read_dir(current)?))
}

fn remove_protected(target: PathBuf) -> io::Result<()> {
    let mut stack = vec![enter(target)?];
    while let Some((path, dir, entries)) = stack.last_mut() {
        if let Some(entry) = entries.next() {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                stack.push(enter(entry.path())?);
            } else {
                fs::remove_file(entry.path())?;
            }
        } else {
            fs::remove_dir(path)?;
            dir.restore = None;
            stack.pop();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const ID: &str = "789e91aa-8a0d-4316-b9ce-7bef0e76a7d2";

    #[test]
    fn reject_unrelated_paths_and_replaced_storage_parents() {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("com.marcel.ssh.linux");
        let guests = app.join("files/guests");
        let outside = temp.path().join("other");
        fs::create_dir_all(guests.parent().unwrap()).unwrap();
        fs::create_dir_all(outside.join(ID)).unwrap();
        symlink(&outside, &guests).unwrap();
        for path in [
            guests.join(ID),
            guests.clone(),
            guests.join("not-an-id"),
            outside.join(ID),
            app.join("cache/proot").join(ID).with_extension("partial"),
        ] {
            assert!(remove(&path).is_err(), "{}", path.display());
        }
        assert!(outside.join(ID).is_dir());
    }

    #[test]
    fn failed_removal_restores_directory_permissions_for_retry() {
        let temp = tempfile::tempdir().unwrap();
        let guests = temp.path().join("com.marcel.ssh.linux/files/guests");
        let root = guests.join(ID);
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&guests, fs::Permissions::from_mode(0o500)).unwrap();
        let result = remove(&root);
        fs::set_permissions(&guests, fs::Permissions::from_mode(0o700)).unwrap();
        // A privileged test runner may have bypassed the parent's permissions.
        if root.exists() {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o555);
            remove(&root).unwrap();
        }
        assert!(!root.exists());
    }

    #[test]
    fn remove_read_only_guests_and_staging_never_changes_link_targets() {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("com.marcel.ssh.linux");
        let other = app.join("files/guests/abce91aa-8a0d-4316-b9ce-7bef0e76a7d3");
        fs::create_dir_all(&other).unwrap();
        let file = other.join("data");
        fs::write(&file, b"untouched").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o500)).unwrap();
        let guest = app.join("files/guests").join(ID);
        let cache = app.join("cache/proot").join(ID);
        for root in [&guest, &guest.with_extension("partial"), &cache] {
            remove(root).unwrap();
            let locked = root.join("locked/nested");
            fs::create_dir_all(&locked).unwrap();
            symlink(&other, locked.join("outside")).unwrap();
            symlink(&file, locked.join("file")).unwrap();
            fs::hard_link(&file, locked.join("hardlink")).unwrap();
            fs::write(locked.join("own"), b"guest").unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0)).unwrap();
            fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
            remove(root).unwrap();
            assert!(!root.exists());
            remove(root).unwrap();
        }
        symlink(&other, &guest).unwrap();
        remove(&guest).unwrap();
        assert!(guest.symlink_metadata().is_err());
        assert_eq!(fs::read(&file).unwrap(), b"untouched");
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o400);
        assert_eq!(
            other.metadata().unwrap().permissions().mode() & 0o777,
            0o500
        );
        fs::set_permissions(other, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
