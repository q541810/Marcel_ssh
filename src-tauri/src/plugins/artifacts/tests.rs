use std::io::{Cursor, SeekFrom, Write};

use image::ImageFormat;

use super::preview::MAX_AUTO_IMAGE_BYTES;
use super::*;

fn prepare(host: &PluginManager, name: &str, mime: &str, bytes: &[u8]) -> Result<PluginFile> {
    let mut temp = host.new_temp_file()?;
    temp.write_all(bytes).unwrap();
    PluginFile::finish(temp, name, mime)
}

fn picture(format: ImageFormat) -> Vec<u8> {
    let mut data = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 3)
        .write_to(&mut data, format)
        .unwrap();
    data.into_inner()
}

fn count(host: &PluginManager, folder: &str) -> usize {
    let path = if folder == "work" {
        host.active_work_dir().unwrap()
    } else {
        host.artifacts_dir.join(folder)
    };
    if path.exists() {
        fs::read_dir(path).unwrap().count()
    } else {
        0
    }
}

#[test]
fn list_preserves_missing_records_and_removal_clears_only_the_selected_one() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    assert!(host.list_artifacts().unwrap().is_empty());
    let first = prepare(&host, "a.txt", "", b"first").unwrap();
    let second = prepare(&host, "b.png", "", &picture(ImageFormat::Png)).unwrap();
    let items = host.publish_artifacts(vec![first, second]).unwrap();
    let (_, missing_path) = host.artifact(&items[1].id).unwrap();
    fs::remove_file(&missing_path).unwrap();
    fs::remove_dir(missing_path.parent().unwrap()).unwrap();
    assert_eq!(
        host.list_artifacts().unwrap(),
        vec![items[1].clone(), items[0].clone()]
    );
    assert!(host.artifact(&items[1].id).is_err());
    host.remove_artifact(&items[1].id).unwrap();
    assert_eq!(host.list_artifacts().unwrap(), vec![items[0].clone()]);
    let (_, present) = host.artifact(&items[0].id).unwrap();
    assert_eq!(fs::read(&present).unwrap(), b"first");
    fs::remove_file(present).unwrap();
    host.remove_artifact(&items[0].id).unwrap();
    assert!(host.list_artifacts().unwrap().is_empty());
}

#[test]
fn orphan_cleanup_preserves_other_instances_and_published_bytes() {
    let base = tempfile::tempdir().unwrap();
    let active = PluginManager::new(base.path());
    active.cleanup_artifact_work().unwrap();
    assert!(!active.artifacts_dir.exists());
    let input = prepare(&active, "a.txt", "", b"first").unwrap();
    let published = active.publish_artifacts(vec![input]).unwrap().remove(0);
    let live = prepare(&active, "open.txt", "", b"streaming").unwrap();
    let other = PluginManager::new(base.path());
    // 让临时路径在句柄关闭后留下，模拟应用被系统终止，没有调用 NamedTempFile 的析构。
    let (file, abandoned) = other.new_temp_file().unwrap().keep().unwrap();
    drop(file);
    let stale_dir = abandoned.parent().unwrap();
    let marker = stale_dir.with_extension("lock");
    assert_ne!(live.path().parent().unwrap(), stale_dir);
    active.cleanup_artifact_work().unwrap();
    assert!(abandoned.exists());
    drop(other);
    assert!(marker.exists());
    let restarted = PluginManager::new(base.path());
    restarted.cleanup_artifact_work().unwrap();
    assert!(!abandoned.exists());
    assert!(!stale_dir.exists());
    assert!(!marker.exists());
    assert_eq!(fs::read(live.path()).unwrap(), b"streaming");
    assert_eq!(
        fs::read(restarted.artifact(&published.id).unwrap().1).unwrap(),
        b"first"
    );
}

#[test]
fn interrupted_delivery_reclaims_only_uncommitted_matching_bytes() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let data = picture(ImageFormat::Png);
    let input = prepare(&host, "committed.png", "", &data).unwrap();
    let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
    let (_, committed) = host.artifact(&item.id).unwrap();
    let work = host.active_work_dir().unwrap();
    let hash: [u8; 32] = Sha256::digest(&data).into();
    let mark = |path: &Path| {
        work::delivery_marker(&work, path, &hash)
            .unwrap()
            .keep()
            .unwrap()
    };
    // 模拟提交后、移入后、移入前这三个退出时刻，以及被替换的同名文件。
    let committed_marker = mark(&committed);
    let candidate = || committed.with_file_name(format!("{}.png", Uuid::new_v4()));
    let moved = candidate();
    let moved_marker = mark(&moved);
    fs::write(&moved, &data).unwrap();
    let before_move = mark(&candidate());
    let replaced = candidate();
    let replaced_marker = mark(&replaced);
    fs::write(&replaced, b"not the original").unwrap();
    drop(host);
    let restarted = PluginManager::new(base.path());
    restarted.cleanup_artifact_work().unwrap();
    assert!(!committed_marker.exists());
    assert!(!moved_marker.exists());
    assert!(!before_move.exists());
    assert!(!moved.exists());
    assert_eq!(fs::read(&committed).unwrap(), data);
    assert_eq!(restarted.artifact(&item.id).unwrap().0, item);
    assert!(replaced_marker.exists());
    assert_eq!(fs::read(&replaced).unwrap(), b"not the original");
}

#[test]
fn cleanup_never_recurses_or_assumes_unmarked_files_are_ours() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let (file, abandoned) = host.new_temp_file().unwrap().keep().unwrap();
    drop(file);
    let dir = abandoned.parent().unwrap();
    let unknown = dir.join("user.txt");
    let nested = dir.join("subdirectory");
    fs::write(&unknown, b"unrelated").unwrap();
    fs::create_dir(&nested).unwrap();
    let unmarked = dir.parent().unwrap().join(Uuid::new_v4().to_string());
    fs::create_dir(&unmarked).unwrap();
    let private = unmarked.join(abandoned.file_name().unwrap());
    fs::write(&private, b"preserved").unwrap();
    drop(host);
    // 首次创建新工作文件也会触发回收，无需等待手动清理。
    let restarted = PluginManager::new(base.path());
    drop(restarted.new_temp_file().unwrap());
    assert!(!abandoned.exists());
    assert!(nested.is_dir());
    assert_eq!(fs::read(&unknown).unwrap(), b"unrelated");
    assert_eq!(fs::read(&private).unwrap(), b"preserved");
}

#[test]
fn checks_name_and_type_before_request() {
    for name in [
        "",
        ".",
        "..",
        "../a",
        "a/b",
        r"..\a",
        "tail.",
        "tail ",
        "a\tb",
        "bad\0name",
        "bad\u{202e}gpj.exe",
        "x\u{2066}",
        "Nul.jpg",
        "cOn",
        "AUX .txt",
        "conout$",
        "COM1.foo.png",
        "lpt³.txt",
        "file:secret",
        "*.txt",
        "bad|name",
        "<x>",
        "a?b",
        "a\"b",
    ] {
        assert!(check_output(name, "").is_err(), "{name:?}");
    }
    for mime in [
        "*/*",
        "text",
        "image /png",
        "audio/wav\r\nx:1",
        "image//png",
        "text/plain;\n",
    ] {
        assert!(check_output("safe", mime).is_err(), "{mime:?}");
    }
    assert!(check_output("note.txt", "text/plain; charset=UTF-8").is_ok());
    assert!(check_output("绘图 👩‍💻.PNG", "IMAGE/PNG").is_ok());
    assert!(check_output("COM10", "").is_ok());
    assert!(check_output("file.svg", "image/png").is_err());
    assert!(check_output("file.mp4", "text/html").is_err());
    assert!(check_output("file.jpg", "image/png").is_err());
    assert!(check_output("file.exe", "image/jpeg").is_err());
}

#[test]
fn local_handles_hide_paths_and_cleanup_at_last_drop() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let file = prepare(&host, "a.txt", "text/plain; charset=utf-8", b"abc").unwrap();
    let path = file.path().to_owned();
    let clone = file.clone();
    assert_eq!(
        file.descriptor(),
        json!({"id":file.id,"name":"a.txt","mime":"text/plain","size":3})
    );
    assert!(host.artifact(&file.id).is_err());
    drop(file);
    assert_eq!(fs::read(&path).unwrap(), b"abc");
    drop(clone);
    assert!(!path.exists());
    let huge = host.new_temp_file().unwrap();
    huge.as_file().set_len(MAX_PLUGIN_FILE_BYTES + 1).unwrap();
    assert!(matches!(
        PluginFile::finish(huge, "large.bin", ""),
        Err(PluginError::Limit(_))
    ));
    assert_eq!(count(&host, "work"), 0);
}

#[test]
fn readers_do_not_share_offsets_or_accept_changed_lengths() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let file = prepare(&host, "data", "", b"snapshotted").unwrap();
    let mut left = file.reopen().unwrap();
    left.seek(SeekFrom::Start(4)).unwrap();
    let mut right = file.clone().reopen().unwrap();
    assert_eq!(right.stream_position().unwrap(), 0);
    assert_eq!(left.stream_position().unwrap(), 4);
    fs::write(file.path(), b"changed").unwrap();
    assert!(file.reopen().is_err());
    assert!(host.publish_artifacts(vec![file]).is_err());
}

#[test]
fn delivers_checked_images_to_preview_only_by_new_id() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    for (format, name, mime, ext) in [
        (ImageFormat::Png, "生成图.PNG", "image/png", "png"),
        (ImageFormat::Jpeg, "画布.jpeg", "image/jpeg", "jpg"),
        (ImageFormat::Gif, "照片.gif", "image/gif", "gif"),
        (ImageFormat::WebP, "涂鸦.webp", "image/webp", "webp"),
    ] {
        let data = picture(format);
        let input = prepare(&host, name, "", &data).unwrap();
        assert_eq!(input.mime, mime);
        let id = input.id.clone();
        let work = input.path().to_owned();
        let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
        assert_ne!(item.id, id);
        assert_eq!(item.kind, "image");
        assert_eq!(item.name, name);
        assert!(!work.exists());
        assert!(host.artifact(&id).is_err());
        let (stored, output, mut file) = host.open_artifact(&item.id).unwrap();
        assert_eq!(stored, item);
        assert_eq!(
            output,
            host.artifacts_dir
                .join("preview")
                .join(format!("{}.{ext}", item.id))
        );
        let mut exported = Vec::new();
        file.read_to_end(&mut exported).unwrap();
        assert_eq!(exported, data);
        drop(file);
        host.remove_artifact(&item.id).unwrap();
        assert!(!output.exists());
        assert!(host.artifact(&item.id).is_err());
    }
    assert_eq!(count(&host, "work"), 0);
}

#[test]
fn huge_camera_image_stays_exportable_but_outside_preview_scope() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    // 只改测试图片的 SOF 尺寸，避免单测本身占用一整张高分辨率位图的内存。
    let mut jpeg = picture(ImageFormat::Jpeg);
    let frame = jpeg.windows(2).position(|s| s == b"\xff\xc0").unwrap();
    jpeg[frame + 5..frame + 9].copy_from_slice(&[0x18, 0, 0x20, 0]);
    let input = prepare(&host, "photo.jpg", "image/jpeg", &jpeg).unwrap();
    let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
    assert_eq!(item.kind, "file");
    let (metadata, path) = host.artifact(&item.id).unwrap();
    assert_eq!(metadata, item);
    assert_eq!(metadata.mime, "image/jpeg");
    assert_eq!(fs::read(path).unwrap(), jpeg);
    assert_eq!(count(&host, "preview"), 0);
}

#[test]
fn oversized_encoded_image_reopens_as_an_ordinary_file_after_restart() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    // 有效的 GIF 注释块使文件超过自动加载预算，画面本身仍只有 2 × 3 像素。
    let mut gif = picture(ImageFormat::Gif);
    assert_eq!(gif.pop(), Some(b';'));
    let mut temp = host.new_temp_file().unwrap();
    {
        let mut writer = std::io::BufWriter::new(&mut temp);
        writer.write_all(&gif).unwrap();
        writer.write_all(b"\x21\xfe").unwrap();
        let mut block = [b'a'; 256];
        block[0] = 255;
        for _ in 0..MAX_AUTO_IMAGE_BYTES / 256 {
            writer.write_all(&block).unwrap();
        }
        writer.write_all(b"\0;").unwrap();
        writer.flush().unwrap();
    }
    let input = PluginFile::finish(temp, "动态.gif", "image/gif").unwrap();
    assert!(input.size > MAX_AUTO_IMAGE_BYTES);
    let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
    assert_eq!(item.kind, "file");
    assert_eq!(count(&host, "preview"), 0);
    drop(host);
    let host = PluginManager::new(base.path());
    let (info, path, mut source) = host.open_artifact(&item.id).unwrap();
    assert_eq!(info, item);
    assert!(path.starts_with(host.artifacts_dir.join("files")));
    assert_eq!(io::copy(&mut source, &mut io::sink()).unwrap(), info.size);
    drop(source);
    host.remove_artifact(&item.id).unwrap();
    assert!(!path.exists());
}

#[test]
fn selected_files_need_no_decoder_but_preview_still_checks_content() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let mut temp = host.new_temp_file().unwrap();
    let body = b"<html>not a photo</html>";
    temp.write_all(body).unwrap();
    let selected = PluginFile::from_selection(temp, "photo.jpg").unwrap();
    let mut observed = Vec::new();
    selected
        .reopen()
        .unwrap()
        .read_to_end(&mut observed)
        .unwrap();
    assert_eq!(observed, body);
    let item = host.publish_artifacts(vec![selected]).unwrap().remove(0);
    assert_eq!(item.kind, "file");
    assert_eq!(count(&host, "preview"), 0);
    assert!(prepare(&host, "photo.jpg", "image/jpeg", body).is_err());
}

#[test]
fn documents_and_active_content_never_enter_asset_scope() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    for (name, mime) in [
        ("a.html", "text/html"),
        ("a.svg", "image/svg+xml"),
        ("a.pdf", "application/pdf"),
        ("a.txt", "text/plain"),
    ] {
        let input = prepare(&host, name, "", b"<script>alert(1)</script>").unwrap();
        assert_eq!(input.mime, mime);
        let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
        assert_eq!(item.kind, "file");
        let (_, path) = host.artifact(&item.id).unwrap();
        assert!(path.starts_with(host.artifacts_dir.join("files")));
        assert_eq!(path.extension().unwrap(), "bin");
    }
    assert_eq!(count(&host, "preview"), 0);
}

#[test]
fn fake_or_truncated_media_cannot_be_previewed() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    for (mime, exts) in PREVIEWS {
        let name = format!("image.{}", exts[0]);
        assert!(
            prepare(&host, &name, mime, b"<script>alert()</script>").is_err(),
            "{mime}"
        );
    }
    let mut png = picture(ImageFormat::Png);
    assert!(prepare(&host, "x.jpg", "image/jpeg", &png).is_err());
    assert_eq!(
        prepare(&host, "x.bin", BINARY, &png).unwrap().mime,
        "image/png"
    );
    png.pop();
    assert!(prepare(&host, "x.png", "", &png).is_err());
    assert_eq!(
        prepare(&host, "raw.bin", BINARY, &png).unwrap().mime,
        BINARY
    );
    assert!(prepare(&host, "x.mp4", "", b"\0\0\0\x18ftypisom\0\0\0\0isomiso2").is_err());
    assert!(prepare(&host, "x.wav", "", b"RIFF\x04\0\0\0WAVE").is_err());
    assert!(prepare(
        &host,
        "x.webm",
        "",
        b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xffignored"
    )
    .is_err());
    assert!(prepare(
        &host,
        "x.mp3",
        "",
        b"\xff\xfb\x90\0not an MPEG frame, only a fake header"
    )
    .is_err());
    assert!(prepare(
        &host,
        "x.ogg",
        "",
        b"OggS\0\x02\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\x13OpusHead"
    )
    .is_err());
    assert_eq!(count(&host, "work"), 0);
}

#[test]
fn audio_requires_a_format_and_nonempty_payload() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let pcm = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0";
    let file = prepare(&host, "test.wav", "audio/x-wav", pcm).unwrap();
    assert_eq!(file.mime, "audio/wav");
    let item = host.publish_artifacts(vec![file]).unwrap().remove(0);
    assert_eq!(item.kind, "audio");
    assert_eq!(fs::read(host.artifact(&item.id).unwrap().1).unwrap(), pcm);
    assert!(prepare(&host, "test.wav", "", &pcm[..44]).is_err());
}

#[test]
fn handles_are_local_and_published_files_survive_restart() {
    let base = tempfile::tempdir().unwrap();
    let other_base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let other = PluginManager::new(other_base.path());
    let input = prepare(&host, "text.txt", "", b"original").unwrap();
    let reader = input.clone();
    let old_path = input.path().to_owned();
    let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
    assert_eq!(fs::read(reader.path()).unwrap(), b"original");
    assert!(other.publish_artifacts(vec![reader]).is_err());
    assert!(!old_path.exists());
    assert!(other.artifact(&item.id).is_err());
    drop(host);
    let restarted = PluginManager::new(base.path());
    let (_, path) = restarted.artifact(&item.id).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"original");
    for id in [
        "",
        "..",
        "../secrets",
        path.to_str().unwrap(),
        &format!("{}:other", item.id),
        &Uuid::new_v4().to_string(),
    ] {
        assert!(restarted.artifact(id).is_err());
        assert!(restarted.remove_artifact(id).is_err());
    }
    assert!(path.exists());
}

#[test]
fn duplicate_or_modified_work_items_leave_no_partial_delivery() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let a = prepare(&host, "a.txt", "", b"first").unwrap();
    assert!(host.publish_artifacts(vec![a.clone(), a]).is_err());
    let first = prepare(&host, "a.txt", "", b"first").unwrap();
    let mut other = prepare(&host, "b.txt", "", b"second").unwrap();
    other.size = MAX_PLUGIN_FILE_BYTES;
    assert!(matches!(
        host.publish_artifacts(vec![first, other]),
        Err(PluginError::Limit(_))
    ));
    let first = prepare(&host, "a.txt", "", b"first").unwrap();
    let mut second = prepare(&host, "b.txt", "", b"second").unwrap();
    second.name = "../private".into();
    assert!(host.publish_artifacts(vec![first, second]).is_err());
    assert_eq!(count(&host, "files"), 0);
    assert_eq!(count(&host, "work"), 0);
}

#[test]
fn failed_database_write_rolls_back_whole_batch() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    host.registry
        .with_db(|db| {
            db.execute_batch(
                "CREATE TRIGGER fail_second BEFORE INSERT ON plugin_artifacts
                            WHEN new.name = 'b.txt' BEGIN SELECT RAISE(ABORT, 'test'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let first = prepare(&host, "a.png", "", &picture(ImageFormat::Png)).unwrap();
    let second = prepare(&host, "b.txt", "", b"hello").unwrap();
    assert!(host.publish_artifacts(vec![first, second]).is_err());
    for folder in ["work", "files", "preview"] {
        assert_eq!(count(&host, folder), 0, "{folder}");
    }
    host.registry
        .with_db(|db| {
            let rows: u64 = db.query_row("SELECT COUNT(*) FROM plugin_artifacts", [], |row| {
                row.get(0)
            })?;
            assert_eq!(rows, 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn open_export_keeps_the_checked_original_across_path_replacement() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let input = prepare(&host, "safe.txt", "", b"original").unwrap();
    let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
    let (_, path, mut source) = host.open_artifact(&item.id).unwrap();
    fs::rename(&path, base.path().join("moved")).unwrap();
    fs::write(&path, b"switched").unwrap();
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"original");
    assert!(host.open_artifact(&item.id).is_err());
}

#[test]
fn changed_content_and_links_are_not_exported() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let input = prepare(&host, "visible.txt", "", b"public").unwrap();
    let item = host.publish_artifacts(vec![input]).unwrap().remove(0);
    let (_, path) = host.artifact(&item.id).unwrap();
    let outside = base.path().join("secret");
    fs::write(&outside, b"secret").unwrap();
    fs::write(&path, b"update").unwrap();
    assert!(host.open_artifact(&item.id).is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&outside, &path).unwrap();
    assert!(host.open_artifact(&item.id).is_err());
    fs::remove_file(&path).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    #[cfg(windows)]
    if std::os::windows::fs::symlink_file(&outside, &path).is_err() {
        return; // 未启用开发者模式的 Windows 可能不允许创建符号链接。
    }
    assert!(host.artifact(&item.id).is_err());
    assert!(host.remove_artifact(&item.id).is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"secret");
}

#[test]
fn linked_folder_is_rejected_for_work_preview_and_export() {
    let base = tempfile::tempdir().unwrap();
    let host = PluginManager::new(base.path());
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(host.artifacts_dir.as_path()).unwrap();
    for name in ["work", "files", "preview"] {
        let path = host.artifacts_dir.join(name);
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), &path).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(outside.path(), &path).is_err() {
            return;
        }
        assert!(host.artifact_dir(name, true).is_err());
        assert!(host.artifact_dir(name, false).is_err());
    }
    assert!(host.new_temp_file().is_err());
    assert_eq!(outside.path().read_dir().unwrap().count(), 0);
}
