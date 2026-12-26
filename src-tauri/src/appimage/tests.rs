use super::*;

fn fixture(dir: &Path) -> Launcher {
    let source = dir.join("download.AppImage");
    fs::write(&source, b"verified image").unwrap();
    let data = dir.join("user data");
    Launcher {
        source,
        home: dir.into(),
        root: data.join("com.carter.pax/appimage"),
        data,
        version: Version::new(1, 2, 3),
        system: None,
    }
}
fn ready(image: &Path) -> io::Result<Box<dyn Write>> {
    assert_eq!(fs::read(image)?, b"verified image");
    assert_ne!(fs::metadata(image)?.mode() & 0o100, 0);
    Ok(Box::new(io::sink()))
}
fn write(path: &Path, s: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, s).unwrap()
}
fn installed(dir: &Path) -> Launcher {
    let mut l = fixture(dir);
    let p = l.preview().unwrap();
    assert!(p.ask && p.current.is_none());
    assert!(l.install(&p, None, ready).unwrap());
    assert!(!l.source.exists());
    l.source = l.image();
    let p = l.preview().unwrap();
    assert_eq!(p.mode, "installed");
    assert!(!p.ask && p.owned_entry);
    l
}

#[test]
fn move_repair_uninstall_preserves_user_data() {
    let dir = tempfile::tempdir().unwrap();
    let l = installed(dir.path());
    write(&l.root.join("account"), "private");
    fs::remove_file(l.desktop()).unwrap();
    assert!(!l.install(&l.preview().unwrap(), None, ready).unwrap());
    assert!(l.desktop().exists());
    l.uninstall(&l.preview().unwrap()).unwrap();
    assert!(!l.image().exists() && !l.desktop().exists() && !l.icon().exists());
    assert!(l.root.join("account").exists());
}
#[test]
fn old_portable_choice_does_not_hide_installer() {
    let dir = tempfile::tempdir().unwrap();
    let l = fixture(dir.path());
    let key = Sha256::digest(l.source.as_os_str().as_encoded_bytes());
    write(&l.root.join(format!("portable-{key:x}-{}", l.version)), "");
    assert!(l.preview().unwrap().ask);
    assert!(l.source.exists() && !l.image().exists() && !l.desktop().exists());
}

#[test]
fn duplicate_opens_managed_copy_then_deletes_only_installer() {
    let dir = tempfile::tempdir().unwrap();
    let l = installed(dir.path());
    let other = fixture(dir.path());
    let p = other.preview().unwrap();
    assert_eq!(p.mode, "same");
    other
        .open_installed(&p, true, |path| {
            assert!(other.source.exists());
            assert_eq!(path, l.image());
            ready(path)
        })
        .unwrap();
    assert!(!other.source.exists());
    assert_eq!(fs::read(l.image()).unwrap(), b"verified image");
    assert!(l.preview().unwrap().owned_entry);
}

#[test]
fn failed_launch_or_handoff_preserves_download_and_installed_file() {
    let dir = tempfile::tempdir().unwrap();
    let l = installed(dir.path());
    let other = fixture(dir.path());
    let p = other.preview().unwrap();
    assert!(other
        .open_installed(&p, true, |_| Err(io::Error::other("cannot start")))
        .is_err());
    assert!(other
        .open_installed(&p, true, |_| Ok(Box::new(io::Cursor::new(&mut [][..]))))
        .is_err());
    assert_eq!(other.preview().unwrap(), p);
    other.open_installed(&p, false, ready).unwrap();
    assert!(other.source.exists() && l.image().exists());
    assert!(other
        .open_installed(&p, true, |path| {
            write(&other.source, "different");
            ready(path)
        })
        .is_err());
    assert_eq!(fs::read(&other.source).unwrap(), b"different");
}

#[test]
fn same_version_can_reinstall_and_uninstall_preserves_installer() {
    let dir = tempfile::tempdir().unwrap();
    let l = installed(dir.path());
    let other = fixture(dir.path());
    write(&other.source, "rebuilt version");
    other
        .install(&other.preview().unwrap(), None, |_| {
            Ok(Box::new(io::sink()))
        })
        .unwrap();
    assert_eq!(fs::read(l.image()).unwrap(), b"rebuilt version");
    assert!(!other.source.exists());
    let installer = fixture(dir.path());
    write(&l.root.join("account"), "unchanged");
    installer.uninstall(&installer.preview().unwrap()).unwrap();
    assert!(installer.source.exists() && l.root.join("account").exists());
    assert!(!l.image().exists() && !l.desktop().exists());
}

#[test]
fn alias_of_managed_app_is_never_a_disposable_installer() {
    let dir = tempfile::tempdir().unwrap();
    let mut l = installed(dir.path());
    l.source = dir.path().join("alias");
    fs::hard_link(l.image(), &l.source).unwrap();
    let p = l.preview().unwrap();
    assert_eq!(p.mode, "installed");
    assert!(l.open_installed(&p, true, ready).is_err());
    assert!(l.image().exists() && l.source.exists());
}

#[test]
fn migration_and_autostart() {
    let dir = tempfile::tempdir().unwrap();
    let l = fixture(dir.path());
    write(&l.legacy(), "previous");
    write(
        &l.desktop(),
        &entry(&l.legacy(), &l.root.join("pax.png")).unwrap(),
    );
    write(
        &l.startup(),
        &format!("Comment=paxstartup script\nExec={} ", l.legacy().display()),
    );
    let p = l.preview().unwrap();
    assert_eq!(p.mode, "migrate");
    l.install(&p, None, ready).unwrap();
    assert!(!l.source.exists() && !l.legacy().exists());
    assert!(read(&l.startup())
        .unwrap()
        .unwrap()
        .contains(&quoted(&l.image()).unwrap()));
}
#[test]
fn detect_versions_and_rollback_failed_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let l = installed(dir.path());
    let mut other = fixture(dir.path());
    for (patch, mode) in [(2, "downgrade"), (3, "same"), (4, "update")] {
        other.version.patch = patch;
        assert_eq!(other.preview().unwrap().mode, mode)
    }
    fs::write(&other.source, b"updated").unwrap();
    let p = other.preview().unwrap();
    assert!(other
        .install(&p, None, |_| Err(io::Error::other("launch failed")))
        .is_err());
    assert_eq!(other.preview().unwrap(), p);
    assert_eq!(fs::read(l.image()).unwrap(), b"verified image");
    assert_eq!(fs::read(other.source).unwrap(), b"updated");
}
#[test]
fn protect_changed_launchers_and_unknown_targets() {
    let dir = tempfile::tempdir().unwrap();
    let l = fixture(dir.path());
    write(&l.desktop(), "custom");
    let p = l.preview().unwrap();
    assert_eq!(p.current.as_deref(), Some("custom"));
    write(&l.desktop(), "modified");
    assert!(l.install(&p, None, ready).is_err());
    assert_eq!(read(&l.desktop()).unwrap().as_deref(), Some("modified"));
    write(&l.image(), "unknown");
    let conflict = l.preview().unwrap();
    assert_eq!(conflict.mode, "conflict");
    assert!(l.install(&conflict, None, ready).is_err());
    assert_eq!(fs::read(l.image()).unwrap(), b"unknown");
}
#[test]
fn existing_manager_and_custom_launcher_are_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let l = installed(dir.path());
    let other = fixture(dir.path());
    write(&l.desktop(), "edited by user");
    let manager = l.desktop().with_file_name("appimagekit-pax.desktop");
    write(&manager, &format!("Exec=\"{}\" %U", other.source.display()));
    let p = other.preview().unwrap();
    assert!(!p.ask && p.mode == "external");
    assert!(other.install(&p, None, ready).is_err());
    l.uninstall(&l.preview().unwrap()).unwrap();
    assert_eq!(
        read(&l.desktop()).unwrap().as_deref(),
        Some("edited by user")
    );
    assert!(manager.exists());
}

#[test]
fn handoff_child() {
    if std::env::var_os("PAX_INSTALL_HANDOFF").is_some() {
        wait_for_installer();
        fs::write(std::env::var_os("PAX_TEST_RESULT").unwrap(), "ok").unwrap();
    }
}

#[test]
fn handoff_waits_for_commit() {
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("test.AppImage");
    let marker = dir.path().join("started");
    write(&executable,&format!("#!/bin/sh\nexport PAX_TEST_RESULT='{}'\nexec '{}' --exact appimage::tests::handoff_child\n",marker.display(),std::env::current_exe().unwrap().display()));
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = handoff::start(&executable).unwrap();
    assert!(!marker.exists());
    child.write_all(&0u32.to_le_bytes()).unwrap();
    for _ in 0..100 {
        if marker.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("second process did not resume")
}

#[test]
fn package_migration_is_opt_in_and_followup_requires_installed_image() {
    let dir = tempfile::tempdir().unwrap();
    let mut l = fixture(dir.path());
    let pkg = package::Package {
        manager: package::ManagerKind::Debian,
        version: "1.0".into(),
        desktop: "Exec=pax".into(),
    };
    l.system = Some(pkg.clone());
    write(
        &l.startup(),
        "Comment=paxstartup script\nExec=/usr/bin/pax ",
    );
    let preview = l.preview().unwrap();
    assert!(preview.ask && !preview.offer_removal);
    assert!(preview.startup.is_some());
    write(&l.kept(&pkg), "");
    assert!(l
        .install(&preview, Some(PackageChoice::Remove), |_| Err(
            io::Error::other("handoff failed")
        ))
        .is_err());
    assert!(l.kept(&pkg).exists());
    l.install(&preview, Some(PackageChoice::Remove), ready)
        .unwrap();
    l.source = l.image();
    assert!(read(&l.startup())
        .unwrap()
        .unwrap()
        .contains(&quoted(&l.image()).unwrap()));
    let installed = l.preview().unwrap();
    assert!(installed.ask && installed.offer_removal);
    write(&l.kept(&pkg), "");
    assert!(!l.preview().unwrap().ask);
    assert!(l.check(&installed).is_err());
}

#[test]
fn keeping_system_package_skips_removal_after_switch() {
    let dir = tempfile::tempdir().unwrap();
    let mut l = fixture(dir.path());
    l.system = Some(package::Package {
        manager: package::ManagerKind::Debian,
        version: "0.1.0".into(),
        desktop: "Exec=pax".into(),
    });
    let preview = l.preview().unwrap();
    assert!(l.install(&preview, None, ready).is_err());
    assert!(l.source.exists() && !l.image().exists());
    l.install(&preview, Some(PackageChoice::Keep), ready)
        .unwrap();
    l.source = l.image();
    let installed = l.preview().unwrap();
    assert!(!installed.ask && !installed.offer_removal);
    assert!(installed.system.is_some());
}
