//! The name the program goes by follows `argv[0]`: under the reference's
//! name it is the drop-in (its name in the usage, its version line with
//! ours in parentheses, its name before every message); under its own it is
//! patchelf-rust, our own name starting with `patchelf-` included. The owner's
//! rule for a fork that must pass for the original.

mod fixtures;

use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: impl AsRef<Path>) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// The copies a test makes, removed when the test is over (also when it
/// panics), so repeated runs do not pile them up.
#[derive(Default)]
struct Scratch(Vec<PathBuf>);

impl Drop for Scratch {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Scratch {
    /// A copy of the binary under test named `name`, in a directory of its
    /// own: a running executable cannot be overwritten, and the two tests
    /// run in parallel. The copy is retried while the source is busy (a
    /// sibling copy being written or executed).
    fn named(&mut self, name: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = tmp(format!("identity-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        self.0.push(dir.clone());
        let p = dir.join(name);
        fixtures::retry_txtbusy(|| std::fs::copy(fixtures::ours(), &p)).unwrap();
        p
    }
}

/// What `prog` prints for `args`: (exit code, stdout, stderr). `prog` is a
/// fresh copy, which a parallel writer or executor of a sibling copy can
/// leave busy for a moment; the spawn is retried meanwhile.
fn run(prog: &Path, args: &[&str]) -> (i32, String, String) {
    let o = fixtures::retry_txtbusy(|| Command::new(prog).args(args).output()).unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

#[test]
fn under_the_references_name_it_answers_as_patchelf() {
    let version = env!("CARGO_PKG_VERSION");
    for name in ["patchelf", "patchelf-0.19.3"] {
        let mut scratch = Scratch::default();
        let prog = scratch.named(name);
        let (code, out, err) = run(&prog, &["--version"]);
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (
                0,
                format!("patchelf 0.19.3-compatible (patchelf-rust {version})\n").as_str(),
                ""
            )
        );
        for args in [&["--help"][..], &["-h"][..], &[][..]] {
            let (code, out, err) = run(&prog, args);
            assert_eq!(out, "");
            assert!(
                err.starts_with("syntax: patchelf\n"),
                "{name} {args:?}: {err}"
            );
            assert_eq!(
                code,
                i32::from(args.is_empty()),
                "usage exits 1 without arguments"
            );
        }
        // Messages too, in the reference's words.
        let (code, _, err) = run(&prog, &["--print-rpath", "/nonexistent/file"]);
        assert_eq!(code, 1);
        assert_eq!(
            err,
            "patchelf: getting info about '/nonexistent/file': No such file or directory\n"
        );
        let (code, out, err) = run(&prog, &["--version", "extra"]);
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (
                0,
                format!("patchelf 0.19.3-compatible (patchelf-rust {version})\n").as_str(),
                ""
            )
        );
    }
}

/// Under our own name, which starts with `patchelf-` like a versioned install
/// of the reference: the dash and a word behind it do not make it the
/// reference's, a digit does.
#[test]
fn under_its_own_name_it_is_patchelf_rust() {
    let version = env!("CARGO_PKG_VERSION");
    for name in [
        "patchelf-rust",
        "patchelf-rust-0.1.0",
        "patchelf-rust-dev",
        "elftool",
    ] {
        let mut scratch = Scratch::default();
        let prog = scratch.named(name);
        let (code, out, _) = run(&prog, &["--version"]);
        assert_eq!(
            (code, out.as_str()),
            (0, format!("patchelf-rust {version}\n").as_str()),
            "{name}"
        );
        let (_, out, err) = run(&prog, &["--help"]);
        assert_eq!(out, "");
        assert!(err.starts_with("syntax: patchelf-rust\n"), "{name}: {err}");
        let (code, _, err) = run(&prog, &["--print-rpath", "/nonexistent/file"]);
        assert_eq!(code, 1);
        assert_eq!(
            err,
            "patchelf-rust: getting info about '/nonexistent/file': No such file or directory\n"
        );
    }
    // The binary under test itself, however cargo named its path.
    let me = fixtures::ours().to_path_buf();
    let (_, out, _) = run(&me, &["--version"]);
    assert!(out.starts_with("patchelf-rust "), "{out}");
}
