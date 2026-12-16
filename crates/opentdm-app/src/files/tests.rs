use super::*;
use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(windows)]
use std::{os::windows::fs::OpenOptionsExt, process::Command};
use tempfile::TempDir;

/// 测试目录是实际本地临时目录，必须通过与产品相同的文件系统检查；Linux 须用 TMPDIR 指向 ext4／btrfs／xfs／ntfs3，tmpfs 会被拒绝，不静默跳过能力失败。
fn target() -> (TempDir, TargetDirectory) {
    let temp = tempfile::tempdir().unwrap();
    let directory = TargetDirectory::open(temp.path()).unwrap();
    (temp, directory)
}

/// 小文件计划不含真实来源或用户任务身份，所有内容写入由测试显式执行。
fn request(name: &str, size: u64) -> CreateWork {
    CreateWork {
        task_id: "test-task".into(),
        generation: 1,
        final_name: name.into(),
        expected_size: size,
    }
}

/// 检查真实 NTFS、乱序偏移写入、同步及不覆盖发布，发布后所有工作能力都失效。
#[test]
fn real_ntfs_write_sync_publish_and_revoke_work_operations() {
    let (temp, directory) = target();
    println!("实际文件卷：{:?}", directory.volume());
    let mut work = directory.create_work(request("结果.bin", 10)).unwrap();
    let recorded = work.record().clone();
    work.prepare_length().unwrap();
    assert_eq!(work.actual_length().unwrap(), 10);
    assert_eq!(work.publish(), Err(Error::NotSynced));
    work.write_at(5, b"world").unwrap();
    work.write_at(0, b"hello").unwrap();
    let mut bytes = [0u8; 10];
    assert_eq!(work.read_at(0, &mut bytes).unwrap(), 10);
    assert_eq!(&bytes, b"helloworld");
    work.sync_all().unwrap();
    let published = work.publish().unwrap();
    assert_eq!(published.file, recorded.file);
    assert_eq!(work.state(), WorkState::Published);
    assert_eq!(work.remove(), Err(Error::InvalidState));
    assert_eq!(work.write_at(0, b"X"), Err(Error::InvalidState));
    assert_eq!(work.sync_all(), Err(Error::InvalidState));
    assert_eq!(work.prepare_length(), Err(Error::InvalidState));
    assert_eq!(
        fs::read(temp.path().join("结果.bin")).unwrap(),
        b"helloworld"
    );
    assert!(!temp.path().join(&recorded.work_name).exists());
    assert!(directory.reopen_work(recorded).is_err());
}

/// 预先存在及写入完成后抢占的目标均保留，失败发布仍可明确清理自己的工作对象。
#[test]
fn destination_conflicts_never_overwrite_existing_content() {
    for occupied_early in [true, false] {
        let (temp, directory) = target();
        let destination = temp.path().join("result.bin");
        if occupied_early {
            fs::write(&destination, b"user-original").unwrap();
        }
        let mut work = directory.create_work(request("result.bin", 3)).unwrap();
        work.write_at(0, b"new").unwrap();
        work.sync_all().unwrap();
        if !occupied_early {
            fs::write(&destination, b"user-original").unwrap();
        }
        assert_eq!(work.publish(), Err(Error::TargetExists));
        assert_eq!(work.state(), WorkState::Working);
        work.remove().unwrap();
        assert_eq!(fs::read(destination).unwrap(), b"user-original");
    }
}

/// 两个真实工作对象同时发布同一目标，内核只允许一方成功，失败方清理不能影响胜者。
#[test]
fn concurrent_publication_has_exactly_one_winner() {
    let (temp, directory) = target();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut workers = Vec::new();
    for (task, bytes) in [("first", b"first"), ("other", b"other")] {
        let mut input = request("winner.bin", 5);
        input.task_id = task.into();
        let mut work = directory.create_work(input).unwrap();
        work.write_at(0, bytes).unwrap();
        work.sync_all().unwrap();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            let result = work.publish();
            if result.is_err() {
                assert_eq!(result, Err(Error::TargetExists));
                work.remove().unwrap();
            }
            (result.is_ok(), bytes)
        }));
    }
    barrier.wait();
    let results: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|(won, _)| *won).count(), 1);
    let winner = results.iter().find(|(won, _)| *won).unwrap().1;
    assert_eq!(fs::read(temp.path().join("winner.bin")).unwrap(), winner);
}

/// 清理只触及登记对象，名称看似内部工作文件的邻居和最终文件都不会被扫描删除。
#[test]
fn cleanup_preserves_unknown_neighbors_and_final_files() {
    let (temp, directory) = target();
    let unknown = temp.path().join(".opentdm-unknown-1.partial");
    let final_file = temp.path().join("user-final.bin");
    fs::write(&unknown, b"unknown").unwrap();
    fs::write(&final_file, b"final").unwrap();
    let mut work = directory.create_work(request("user-final.bin", 3)).unwrap();
    let record = work.record().clone();
    work.write_at(0, b"tmp").unwrap();
    work.remove().unwrap();
    assert!(!temp.path().join(record.work_name).exists());
    assert_eq!(fs::read(unknown).unwrap(), b"unknown");
    assert_eq!(fs::read(final_file).unwrap(), b"final");
}

/// 测试内替换为同对象只读句柄制造真实权限失败，验证保存／清理失败不谎报成功或丢文件。
#[cfg(windows)]
#[test]
fn real_handle_permission_failure_preserves_work_and_dirty_state() {
    let (temp, directory) = target();
    let mut work = directory.create_work(request("result.bin", 4)).unwrap();
    work.write_at(0, b"safe").unwrap();
    work.sync_all().unwrap();
    let record = work.record().clone();
    // 只有测试可访问私有句柄；产品入口永远使用固定权限的唯一所有者。
    drop(work.file.take());
    work.file = Some(
        OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(temp.path().join(&record.work_name))
            .unwrap(),
    );
    assert!(matches!(
        work.write_at(0, b"fail"),
        Err(Error::Io {
            operation: Operation::Write,
            ..
        })
    ));
    assert!(matches!(
        work.sync_all(),
        Err(Error::Io {
            operation: Operation::Sync,
            ..
        })
    ));
    assert_eq!(work.publish(), Err(Error::NotSynced));
    assert!(matches!(
        work.remove(),
        Err(Error::Io {
            operation: Operation::Remove,
            ..
        })
    ));
    assert_eq!(work.state(), WorkState::Working);
    drop(work);
    assert_eq!(
        fs::read(temp.path().join(&record.work_name)).unwrap(),
        b"safe"
    );
    directory.reopen_work(record).unwrap().remove().unwrap();
}

/// 普通 Drop 不删除；同名独占创建失败不会接管遗留文件，恢复仅接受原登记身份。
#[test]
fn drop_preserves_work_and_exclusive_create_rejects_existing_name() {
    let (temp, directory) = target();
    let mut work = directory.create_work(request("result.bin", 4)).unwrap();
    work.write_at(0, b"data").unwrap();
    work.sync_all().unwrap();
    let record = work.record().clone();
    drop(work);
    assert_eq!(
        fs::read(temp.path().join(&record.work_name)).unwrap(),
        b"data"
    );
    assert!(directory.create_work(request("result.bin", 4)).is_err());
    let mut reopened = directory.reopen_work(record.clone()).unwrap();
    assert_eq!(reopened.publish(), Err(Error::NotSynced));
    reopened.remove().unwrap();
    assert_eq!(reopened.state(), WorkState::Removed);
    assert_eq!(reopened.remove(), Err(Error::InvalidState));
    assert!(!temp.path().join(record.work_name).exists());
}

/// 恢复前同路径被替换时，新文件保留，旧登记不能据同名同大小取得写入或清理权。
#[test]
fn replaced_file_and_wrong_directory_or_volume_identity_are_rejected() {
    let (temp, directory) = target();
    let work = directory.create_work(request("result.bin", 4)).unwrap();
    let record = work.record().clone();
    drop(work);
    let path = temp.path().join(&record.work_name);
    fs::rename(&path, temp.path().join("original-retained")).unwrap();
    fs::write(&path, b"user").unwrap();
    assert!(matches!(
        directory.reopen_work(record.clone()),
        Err(Error::IdentityMismatch)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"user");
    let mut changed = record.clone();
    changed.directory.object.volume_serial ^= 1;
    assert!(matches!(
        directory.reopen_work(changed),
        Err(Error::IdentityMismatch)
    ));
    let (_other, other_directory) = target();
    assert!(matches!(
        other_directory.reopen_work(record),
        Err(Error::IdentityMismatch)
    ));
}

/// 排他文件句柄阻止第三方读写和路径替换，父目录句柄同时固定祖先目录名称。
#[cfg(windows)]
#[test]
fn held_handles_block_replacement_and_competing_writers() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("parent");
    let folder = parent.join("downloads");
    fs::create_dir_all(&folder).unwrap();
    let directory = TargetDirectory::open(&folder).unwrap();
    let work = directory.create_work(request("result.bin", 4)).unwrap();
    let path = folder.join(&work.record().work_name);
    assert!(OpenOptions::new().write(true).open(&path).is_err());
    assert!(fs::rename(&path, folder.join("stolen")).is_err());
    assert!(fs::rename(&folder, parent.join("moved")).is_err());
    assert!(fs::rename(&parent, temp.path().join("moved-parent")).is_err());
    let record = work.record().clone();
    drop(work);
    // 外部不允许删除共享的读句柄也阻止恢复；必须保留并等待用户解除占用。
    let blocker = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(directory.reopen_work(record.clone()).is_err());
    drop(blocker);
    directory.reopen_work(record).unwrap().remove().unwrap();
}

/// 同一对象出现硬链接后拒绝认领，避免写入或删除影响另一用户可见别名。
#[test]
fn hard_link_alias_prevents_work_recovery() {
    let (temp, directory) = target();
    let work = directory.create_work(request("result.bin", 4)).unwrap();
    let record = work.record().clone();
    drop(work);
    let original = temp.path().join(&record.work_name);
    let alias = temp.path().join("user-alias");
    fs::hard_link(&original, &alias).unwrap();
    assert!(matches!(
        directory.reopen_work(record),
        Err(Error::MultipleLinks)
    ));
    assert!(original.exists());
    assert!(alias.exists());
}

/// 真实 junction 在目标、祖先及工作路径均被拒绝，不顺着链接操作无关目录内容。
#[cfg(windows)]
#[test]
fn junctions_never_redirect_target_or_work_operations() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real");
    let link = temp.path().join("link");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("user-file"), b"preserve").unwrap();
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&real)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(matches!(
        TargetDirectory::open(&link),
        Err(Error::ReparsePoint)
    ));
    assert!(TargetDirectory::open(&link.join("nested")).is_err());
    fs::remove_dir(&link).unwrap();
    assert_eq!(fs::read(real.join("user-file")).unwrap(), b"preserve");
    let directory = TargetDirectory::open(temp.path()).unwrap();
    let work = directory.create_work(request("result.bin", 0)).unwrap();
    let record = work.record().clone();
    drop(work);
    let work_path = temp.path().join(&record.work_name);
    fs::rename(&work_path, temp.path().join("retained-work")).unwrap();
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&work_path)
        .arg(&real)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(directory.reopen_work(record).is_err());
    fs::remove_dir(work_path).unwrap();
    assert_eq!(fs::read(real.join("user-file")).unwrap(), b"preserve");
}

/// 边界错误发生在实际写入前；预设长度不产生已保存进度，错误不得改变其他字节。
#[test]
fn write_bounds_and_zero_length_file() {
    let (temp, directory) = target();
    let mut work = directory.create_work(request("empty.bin", 0)).unwrap();
    work.prepare_length().unwrap();
    assert_eq!(work.write_at(0, b"x"), Err(Error::Bounds));
    work.sync_all().unwrap();
    work.publish().unwrap();
    assert_eq!(
        fs::metadata(temp.path().join("empty.bin")).unwrap().len(),
        0
    );
    let mut next = request("small.bin", 4);
    next.generation = 2;
    let mut work = directory.create_work(next).unwrap();
    work.write_at(0, b"safe").unwrap();
    assert_eq!(work.write_at(3, b"bad"), Err(Error::Bounds));
    assert_eq!(work.write_at(u64::MAX, b"bad"), Err(Error::Bounds));
    let mut bytes = [0; 4];
    work.read_at(0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"safe");
}

/// 短写和中断保持偏移连续；零字节写入及部分写后的错误不能伪装成完整成功。
#[test]
fn short_write_loop_preserves_offsets_and_reports_failures() {
    let mut result = Vec::new();
    let mut calls = 0;
    write_all_at(7, b"abcdef", |offset, bytes| {
        calls += 1;
        if calls == 1 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        assert_eq!(offset, 7 + result.len() as u64);
        let size = bytes.len().min(2);
        result.extend_from_slice(&bytes[..size]);
        Ok(size)
    })
    .unwrap();
    assert_eq!(&result, b"abcdef");
    assert_eq!(
        write_all_at(0, b"x", |_, _| Ok(0)).unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
    let mut calls = 0;
    assert!(write_all_at(0, b"abc", |_, _| {
        calls += 1;
        if calls == 1 {
            Ok(1)
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    })
    .is_err());
}

/// 文件系统和设备分类使用受控输入；这些断言不声称实际连接过移动盘或网络盘。
#[cfg(windows)]
#[test]
fn unsupported_file_systems_and_unavailable_devices_are_explicit() {
    for drive in [2, 3] {
        assert!(types::classify_volume(&VolumeInfo {
            guid: "test".into(),
            file_system: "NTFS".into(),
            drive_type: drive
        })
        .is_ok());
    }
    for fs in ["exFAT", "FAT32", "ReFS"] {
        assert_eq!(
            types::classify_volume(&VolumeInfo {
                guid: "test".into(),
                file_system: fs.into(),
                drive_type: 3
            }),
            Err(Error::UnsupportedFileSystem)
        );
    }
    for drive in [0, 1, 4, 5, 6] {
        assert_eq!(
            types::classify_volume(&VolumeInfo {
                guid: "test".into(),
                file_system: "NTFS".into(),
                drive_type: drive
            }),
            Err(Error::UnsupportedLocation)
        );
    }
    assert!(matches!(
        types::io_error(Operation::Write, io::Error::from_raw_os_error(1167)),
        Error::Unavailable {
            operation: Operation::Write,
            code: 1167
        }
    ));
}

/// 原始路径和名称不能通过流、设备、回退组件或内部文件名绕开文件所有权。
#[cfg(windows)]
#[test]
fn paths_and_names_reject_aliasing_and_escape() {
    for name in [
        "",
        "..",
        "a/b",
        "a\\b",
        "file:stream",
        "x.",
        "x ",
        "CON.txt",
        "LPT¹",
        "NUL",
        ".opentdm-fake.partial",
    ] {
        assert!(types::validate_final_name(name).is_err(), "{name}");
    }
    for path in [
        r"relative",
        r"C:relative",
        r"\\server\share",
        r"\\?\C:\x",
        r"C:\a\..\b",
        r"C:\a\.\b",
        r"C:\a\b:stream",
    ] {
        assert!(
            platform::directory_components(Path::new(path)).is_err(),
            "{path}"
        );
    }
    let (temp, directory) = target();
    let work = directory.create_work(request("result.bin", 0)).unwrap();
    let mut record = work.record().clone();
    drop(work);
    record.work_name = "user-file".into();
    fs::write(temp.path().join("user-file"), b"user").unwrap();
    assert!(matches!(
        directory.reopen_work(record),
        Err(Error::InvalidRecord)
    ));
    assert_eq!(fs::read(temp.path().join("user-file")).unwrap(), b"user");
}

#[cfg(unix)]
mod unix_specific {
    use super::*;

    /// 第二个持有者不能认领已被 flock 锁定的工作文件，释放后才可恢复。
    #[test]
    fn flock_blocks_competing_writer_until_released() {
        let (_temp, directory) = target();
        let work = directory.create_work(request("result.bin", 4)).unwrap();
        let record = work.record().clone();
        assert!(directory.reopen_work(record.clone()).is_err());
        drop(work);
        directory.reopen_work(record).unwrap().remove().unwrap();
    }

    /// 指向无关目录的符号链接在目标和工作路径上都被拒绝，不改动被指向的内容。
    #[test]
    fn symlinks_never_redirect_target_or_work_operations() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        let link = temp.path().join("link");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("user-file"), b"preserve").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(TargetDirectory::open(&link).is_err());
        assert!(TargetDirectory::open(&link.join("nested")).is_err());
        assert_eq!(fs::read(real.join("user-file")).unwrap(), b"preserve");
        let directory = TargetDirectory::open(temp.path()).unwrap();
        let work = directory.create_work(request("result.bin", 0)).unwrap();
        let record = work.record().clone();
        drop(work);
        let work_path = temp.path().join(&record.work_name);
        fs::rename(&work_path, temp.path().join("retained-work")).unwrap();
        std::os::unix::fs::symlink(&real, &work_path).unwrap();
        assert!(directory.reopen_work(record).is_err());
        assert_eq!(fs::read(real.join("user-file")).unwrap(), b"preserve");
        assert!(directory.ensure_target_available("link").is_err());
    }

    /// 目标名字被符号链接占用时视为已占用，发布不能顺着链接写到别处。
    #[test]
    fn symlink_at_final_name_is_never_replaced_or_followed() {
        let (temp, directory) = target();
        let outside = temp.path().join("outside");
        fs::write(&outside, b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, temp.path().join("result.bin")).unwrap();
        assert_eq!(
            directory.ensure_target_available("result.bin"),
            Err(Error::TargetExists)
        );
        let mut work = directory.create_work(request("result.bin", 1)).unwrap();
        work.write_at(0, b"x").unwrap();
        work.sync_all().unwrap();
        assert_eq!(work.publish(), Err(Error::TargetExists));
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
    }

    /// 原生文件系统接受 Windows 会拒绝的名字，但仍拒绝分隔符、点目录和超长名字。
    #[test]
    fn native_names_are_permissive_but_never_escape() {
        let (_temp, directory) = target();
        assert!(directory.ensure_target_available("a:b?.bin").is_ok());
        for bad in ["", ".", "..", "a/b", "a\0b"] {
            assert!(directory.ensure_target_available(bad).is_err(), "{bad:?}");
        }
        assert!(directory.ensure_target_available(&"x".repeat(256)).is_err());
        assert!(directory.ensure_target_available(".opentdm-x").is_err());
    }

    /// 相对路径、回退段与当前目录段在以句柄打开之前即被拒绝。
    #[test]
    fn directory_paths_reject_aliasing() {
        for path in ["relative", "/a/../b", "/a/./b", ""] {
            assert!(
                platform::directory_components(Path::new(path)).is_err(),
                "{path}"
            );
        }
        assert_eq!(
            platform::directory_components(Path::new("/a/b")).unwrap(),
            vec!["/", "a", "b"]
        );
    }

    /// 网络、FUSE 与 tmpfs 不属于受支持位置或文件系统，分类结果明确而不降级。
    #[test]
    fn file_system_classification_is_explicit() {
        let info = |name: &str| VolumeInfo {
            guid: "uuid:test".into(),
            file_system: name.into(),
            drive_type: 0,
        };
        #[cfg(target_os = "linux")]
        let supported = ["ext4", "btrfs", "xfs", "ntfs3"];
        #[cfg(target_os = "macos")]
        let supported = ["apfs"];
        for ok in supported {
            assert!(types::classify_volume(&info(ok)).is_ok(), "{ok}");
        }
        for remote in ["nfs", "smb", "fuse", "9p"] {
            assert_eq!(
                types::classify_volume(&info(remote)),
                Err(Error::UnsupportedLocation)
            );
        }
        for other in ["tmpfs", "other"] {
            assert_eq!(
                types::classify_volume(&info(other)),
                Err(Error::UnsupportedFileSystem)
            );
        }
    }

    /// 重新打开同一目录得到相同的目录与文件身份，持久化的身份可以跨打开比较。
    #[test]
    fn identities_are_stable_across_reopen() {
        let (temp, first) = target();
        let second = TargetDirectory::open(temp.path()).unwrap();
        assert_eq!(first.identity(), second.identity());
        assert!(
            first.identity().volume_guid.starts_with("uuid:")
                || first.identity().volume_guid.starts_with("fsid:")
        );
        let work = first.create_work(request("result.bin", 0)).unwrap();
        let record = work.record().clone();
        drop(work);
        let mut reopened = second.reopen_work(record.clone()).unwrap();
        assert_eq!(reopened.record().file, record.file);
        reopened.remove().unwrap();
    }

    /// fallocate 预分配后文件长度等于计划大小，且不超过边界。
    #[test]
    fn prepare_length_allocates_planned_size() {
        let (_temp, directory) = target();
        let mut work = directory.create_work(request("big.bin", 1 << 20)).unwrap();
        work.prepare_length().unwrap();
        assert_eq!(work.actual_length().unwrap(), 1 << 20);
        work.remove().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn publish_refuses_a_replaced_source_before_rename() {
    let (temp, dir) = target();
    let mut work = dir.create_work(request("result", 0)).unwrap();
    work.sync_all().unwrap();
    let path = temp.path().join(&work.record().work_name);
    fs::rename(&path, temp.path().join("original")).unwrap();
    fs::write(&path, b"neighbor").unwrap();
    assert_eq!(work.publish(), Err(Error::IdentityMismatch));
    assert_eq!(fs::read(path).unwrap(), b"neighbor");
    assert!(!temp.path().join("result").exists());
}
