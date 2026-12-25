use super::*;

#[test]
fn only_a_program_inside_the_mounted_image_counts() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let mount = root.join("image");
    std::fs::create_dir(&mount).unwrap();
    let inside = mount.join("usr/lib/cortana-desktop/cortana");
    assert!(is_inside_appimage(&inside, Some(&mount)));
    #[cfg(unix)]
    {
        let link = root.join("link");
        std::os::unix::fs::symlink(&mount, &link).unwrap();
        assert!(is_inside_appimage(&inside, Some(&link)));
    }
    // Recognised without the variable, as after `--appimage-mount`.
    for path in [
        "/tmp/.mount_CortanAbc/usr/lib/cortana",
        "/tmp/appimage_extracted_0a/usr/lib/cortana",
    ] {
        assert!(is_inside_appimage(Path::new(path), None), "{path}");
    }

    let installed = Path::new("/usr/lib/cortana-desktop/cortana");
    for mount in [
        None,
        Some(mount.as_path()),
        Some(Path::new("/")),
        Some(Path::new("")),
        Some(Path::new("usr")),
        Some(Path::new("/no/such/mount")),
    ] {
        assert!(!is_inside_appimage(installed, mount), "{mount:?}");
    }
    assert!(!is_inside_appimage(
        &root.join("image-2/cortana"),
        Some(&mount)
    ));
}

fn written_version(program: &Path) -> Option<semver::Version> {
    semver::Version::parse(std::fs::read_to_string(program).ok()?.lines().next()?).ok()
}

#[test]
fn a_copy_is_compared_replaced_and_removed_with_its_folder() {
    let root = tempfile::tempdir().unwrap();
    let copy = ServiceProgram::within(root.path());
    let source = root.path().join("source");
    std::fs::write(&source, VERSION).unwrap();
    let state = || copy.state(&source, &written_version).unwrap();

    assert_eq!(state(), CopyState::Missing);
    copy.replace(&source, &written_version).unwrap();
    assert_eq!(state(), CopyState::Current);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = copy.path().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    for (contents, expected) in [
        (format!("{VERSION}\nanother build"), CopyState::Outdated),
        (format!("{VERSION}-daily.1"), CopyState::Outdated),
        ("0.0.1".into(), CopyState::Outdated),
        ("damaged".into(), CopyState::Outdated),
        ("9999.0.0".into(), CopyState::Newer),
    ] {
        std::fs::write(copy.path(), &contents).unwrap();
        assert_eq!(state(), expected, "{contents}");
    }

    copy.remove().unwrap();
    assert!(!copy.directory().exists());
    copy.remove().unwrap();
}

#[test]
fn files_of_one_size_are_compared_to_the_end() {
    let root = tempfile::tempdir().unwrap();
    let (left, right) = (root.path().join("left"), root.path().join("right"));
    let mut contents = vec![7; 600 * 1024];
    std::fs::write(&left, &contents).unwrap();
    std::fs::write(&right, &contents).unwrap();
    assert!(same_contents(&left, &right).unwrap());
    *contents.last_mut().unwrap() = 8;
    std::fs::write(&right, &contents).unwrap();
    assert!(!same_contents(&left, &right).unwrap());
}

#[test]
fn services_from_an_appimage_never_start_or_serve_inside_it() {
    let copy = ServiceProgram::within(Path::new("/home/synthetic user/.local/share"));
    let options = |web_dir, no_web, working_directory| InstallOptions {
        config: Path::new("/home/synthetic user/config.toml"),
        web_dir,
        no_web,
        working_directory,
        sync_seconds: 0,
        backup_seconds: 0,
        install_embedding: false,
        install_sync: false,
        install_vault: false,
        vault_output: None,
        vault_workspaces: &[],
        vault_seconds: 0,
    };
    let inside = Path::new("/tmp/.mount_CortanAbc/usr/lib/cortana-desktop/bin");
    let outside = Path::new("/home/synthetic user");
    let folder = |options: &InstallOptions<'_>| appimage_working_directory(options, &copy);
    if cfg!(target_os = "linux") {
        assert_eq!(
            folder(&options(None, true, inside)).unwrap(),
            copy.directory()
        );
        let error = folder(&options(Some(inside), false, outside)).unwrap_err();
        assert!(error.to_string().contains("--no-web"), "{error}");
    }
    assert_eq!(
        folder(&options(Some(outside), false, outside)).unwrap(),
        outside
    );
}
