//! The command line as the reference reads it: every word that is not one of
//! its options names a file (so `-main` is a file, and a mistyped option
//! is too), an option takes its values from whatever follows, the usage
//! text is the reference's, and unreadable inputs are reported in its words.

mod fixtures;

use fixtures::{copy, ours, sample};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(ours()).args(args).output().unwrap()
}

/// A copy of the binary under test named `patchelf-rust`, in a directory of
/// its own: `argv[0]`'s base name is what the program goes by, and this one
/// is exactly our own. Retried while the source is busy (a sibling test
/// executing it).
fn named_patchelf_rust() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-args-names");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("patchelf-rust");
    fixtures::retry_txtbusy(|| std::fs::copy(ours(), &p)).unwrap();
    p
}

fn quoted(o: &Output) -> String {
    format!(
        "[exit {}] out={:?} err={:?}",
        o.status.code().unwrap_or(0),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The usage text, on stderr, naming the program as itself: one bracketed
/// line per option, in the reference's order (completion scripts match the
/// names and argument placeholders), with this program's own descriptions.
/// Asked of the binary as cargo built it and of a copy named `patchelf-rust`:
/// the name follows `argv[0]`, and ours starts with the reference's.
#[test]
fn usage_is_on_stderr_and_lists_every_option() {
    for prog in [ours().to_path_buf(), named_patchelf_rust()] {
        for (args, code) in [(vec!["--help"], 0), (vec!["-h"], 0), (vec![], 1)] {
            let o = Command::new(&prog).args(&args).output().unwrap();
            assert_eq!(o.status.code(), Some(code), "{}", quoted(&o));
            assert_eq!(o.stdout, b"", "{}", quoted(&o));
            let err = String::from_utf8_lossy(&o.stderr);
            // Named for what it is: patchelf-rust, however its path is spelled.
            assert!(err.starts_with("syntax: patchelf-rust\n"), "{err}");
            // syntax, 32 options and the FILENAME line.
            assert_eq!(err.lines().count(), 34, "{err}");
            let lines: Vec<&str> = err.lines().collect();
            assert_eq!(lines.last(), Some(&"  FILENAME..."), "{err}");
            // Every option of the reference, with its argument placeholder, as
            // its own line; nothing else on the line's bracketed part.
            for (i, opt) in [
                "set-interpreter FILENAME",
                "set-entry-stub FILE",
                "page-size SIZE",
                "print-interpreter",
                "print-os-abi",
                "set-os-abi ABI",
                "print-soname",
                "set-soname SONAME",
                "set-rpath RPATH",
                "add-rpath RPATH",
                "remove-rpath",
                "shrink-rpath",
                "allowed-rpath-prefixes PREFIXES",
                "print-rpath",
                "force-rpath",
                "add-needed LIBRARY",
                "remove-needed LIBRARY",
                "replace-needed LIBRARY NEW_LIBRARY",
                "print-needed",
                "no-default-lib",
                "no-sort",
                "clear-symbol-version SYMBOL",
                "add-debug-tag",
                "build-resolution-cache",
                "print-execstack",
                "clear-execstack",
                "set-execstack",
                "rename-dynamic-symbols NAME_MAP_FILE",
                "no-clobber-old-sections",
                "output FILE",
                "debug",
                "version",
            ]
            .into_iter()
            .enumerate()
            {
                let line = lines[i + 1];
                assert!(
                    line.starts_with(&format!("  [--{opt}]")),
                    "line {}: {line:?}",
                    i + 1
                );
                assert!(
                    line.ends_with(']') || line[6 + opt.len()..].starts_with("  "),
                    "{line:?}"
                );
            }
        }
    }
    // --help and --version win over the rest of the command line.
    assert_eq!(run(&["--help", "--version"]).stdout, b"");
    assert_eq!(
        String::from_utf8_lossy(&run(&["--version", "nonexistent"]).stdout),
        "patchelf-rust 0.1.0\n"
    );
}

#[test]
fn unreadable_inputs_are_reported_in_the_references_words() {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-args");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let text = tmp.join("not-an-elf");
    std::fs::write(&text, b"hello").unwrap();

    // Missing files, whatever they look like.
    for name in ["-main", "--print-rpath=x", "--unknown", "--"] {
        let o = run(&["--print-rpath", name]);
        assert_eq!(
            quoted(&o),
            format!(
                "[exit 1] out=\"\" err=\"patchelf-rust: getting info about '{name}': No such file \
                     or directory\\n\""
            )
        );
    }
    // A directory opens but does not read.
    let dir = tmp.join("dir");
    std::fs::create_dir_all(&dir).unwrap();
    let o = run(&["--print-rpath", dir.to_str().unwrap()]);
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        format!(
            "patchelf-rust: reading '{}': Is a directory\n",
            dir.display()
        )
    );
    assert_eq!(o.status.code(), Some(1));

    // An @file that is not there.
    let missing = tmp.join("no-rpath-file");
    let o = run(&["--set-rpath", &format!("@{}", missing.display()), "x"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        format!(
            "patchelf-rust: getting info about '{}': No such file or directory\n",
            missing.display()
        )
    );

    // The error stops at the first file; what was printed before stays.
    if !fixtures::zig_available() {
        return;
    }
    let bin = copy("exe-dyn-le", "cli-args-src");
    let rpath = tmp.join("rpath");
    std::fs::write(&rpath, "/from/the/file").unwrap();
    let o = run(&[
        "--set-rpath",
        &format!("@{}", rpath.display()),
        "--print-rpath",
        bin.to_str().unwrap(),
        "no-such-file",
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "/from/the/file\n");
    assert!(String::from_utf8_lossy(&o.stderr).contains("getting info about 'no-such-file'"));

    // A file named like an option is patched: the zsh completion's `-main`.
    let dash = tmp.join("-main");
    std::fs::copy(sample("exe-dyn-le"), &dash).unwrap();
    let o = run(&["--set-rpath", "/x", "--print-rpath", dash.to_str().unwrap()]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "/x\n", "{}", quoted(&o));

    // Missing values, in the reference's words.
    assert_eq!(
        String::from_utf8_lossy(&run(&["x", "--set-rpath"]).stderr),
        "patchelf-rust: missing argument\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&run(&["x", "--replace-needed", "a"]).stderr),
        "patchelf-rust: missing argument(s)\n"
    );
}
