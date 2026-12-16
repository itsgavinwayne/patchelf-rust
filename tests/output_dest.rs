//! `--output DEST` for a DEST that already exists: the result is written into
//! it, as the reference writes it, so the file keeps its inode, its mode, its
//! hard links and any symlink to it, and a device stays a device (upstream's
//! invalid-elf.sh sends a valid file to /dev/null).

mod fixtures;

use fixtures::{copy, guard, ours, out, sample};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("output-dest")
        .join(name)
}

fn prepare(name: &str, mode: u32) -> PathBuf {
    let path = tmp(name);
    let _ = std::fs::remove_file(&path);
    std::fs::copy(sample("exe-dyn-le"), &path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path
}

fn same_file(a: &Path, b: &Path) -> bool {
    let (a, b) = (std::fs::metadata(a).unwrap(), std::fs::metadata(b).unwrap());
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn write_to(bin: &Path, dest: &Path, input: &Path) -> std::process::ExitStatus {
    Command::new(bin)
        .args(["--set-rpath", "/a/new/runpath", "--output"])
        .arg(dest)
        .arg(input)
        .status()
        .unwrap()
}

#[test]
fn an_existing_destination_is_written_into() {
    let dir = tmp("");
    std::fs::create_dir_all(&dir).unwrap();
    let input = copy("exe-dyn-le", "dest-input");
    let before = std::fs::metadata(&input).unwrap().permissions().mode();
    for bin in [Some(ours().to_path_buf()), guard()].into_iter().flatten() {
        let dest = prepare("existing", 0o755);
        let hard = tmp("existing.hard");
        let _ = std::fs::remove_file(&hard);
        std::fs::hard_link(&dest, &hard).unwrap();
        let inode = std::fs::metadata(&dest).unwrap().ino();
        assert!(write_to(&bin, &dest, &input).success(), "{}", bin.display());

        let meta = std::fs::metadata(&dest).unwrap();
        assert_eq!(
            meta.ino(),
            inode,
            "{}: a new file replaced DEST",
            bin.display()
        );
        assert_eq!(
            meta.permissions().mode() & 0o777,
            0o755,
            "DEST keeps its mode"
        );
        assert_eq!(out(&bin, "--print-rpath", &dest).trim(), "/a/new/runpath");
        // The hard link is still the same file.
        assert_eq!(out(&bin, "--print-rpath", &hard).trim(), "/a/new/runpath");
    }
    assert_eq!(
        std::fs::metadata(&input).unwrap().permissions().mode(),
        before,
        "the input is not touched"
    );
}

#[test]
fn a_symlink_destination_is_followed() {
    let dir = tmp("");
    std::fs::create_dir_all(&dir).unwrap();
    let input = copy("exe-dyn-le", "symlink-input");
    for bin in [Some(ours().to_path_buf()), guard()].into_iter().flatten() {
        let real = prepare("real", 0o755);
        let link = tmp("link");
        let _ = std::fs::remove_file(&link);
        symlink(&real, &link).unwrap();
        assert!(write_to(&bin, &link, &input).success());
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{}: DEST stopped being a symlink",
            bin.display()
        );
        assert_eq!(out(&bin, "--print-rpath", &real).trim(), "/a/new/runpath");
    }
}

#[test]
fn a_device_destination_stays_a_device() {
    let dir = tmp("");
    std::fs::create_dir_all(&dir).unwrap();
    let input = copy("exe-dyn-le", "device-input");
    let null = Path::new("/dev/null");
    // A host whose /dev/null an earlier build of this program replaced by a
    // file (tests/invalid_inputs.rs sends valid files there) has nothing to
    // check here.
    if !std::fs::metadata(null)
        .unwrap()
        .file_type()
        .is_char_device()
    {
        eprintln!("skipping: /dev/null is not a device on this host");
        return;
    }
    assert!(write_to(ours(), null, &input).success());
    assert!(
        std::fs::metadata(null)
            .unwrap()
            .file_type()
            .is_char_device(),
        "/dev/null was replaced by a regular file"
    );
    assert_eq!(
        out(ours(), "--print-rpath", &input).trim(),
        "/opt/custom/lib"
    );
}

#[test]
fn a_new_destination_gets_the_input_mode() {
    let dir = tmp("");
    std::fs::create_dir_all(&dir).unwrap();
    let input = copy("exe-dyn-le", "new-input");
    let dest = tmp("created");
    let _ = std::fs::remove_file(&dest);
    assert!(write_to(ours(), &dest, &input).success());
    assert_eq!(
        std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(out(ours(), "--print-rpath", &dest).trim(), "/a/new/runpath");
    assert!(!same_file(&dest, &input));
}

#[test]
fn the_input_as_its_own_destination() {
    let dir = tmp("");
    std::fs::create_dir_all(&dir).unwrap();
    let input = copy("exe-dyn-le", "self-input");
    assert!(write_to(ours(), &input, &input).success());
    assert_eq!(
        out(ours(), "--print-rpath", &input).trim(),
        "/a/new/runpath"
    );
    assert_eq!(
        std::fs::metadata(&input).unwrap().permissions().mode() & 0o777,
        0o755
    );
    // The reference does the same with the same file.
    if let Some(reference) = guard() {
        let input = copy("exe-dyn-le", "self-input-ref");
        assert!(write_to(&reference, &input, &input).success());
        assert_eq!(
            out(&reference, "--print-rpath", &input).trim(),
            "/a/new/runpath"
        );
    }
}
