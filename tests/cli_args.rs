//! The command line as the reference reads it: every word that is not one of
//! its options names a file (so `-main` is a file, and a mistyped option
//! is too), an option takes its values from whatever follows, the usage
//! text is the reference's, and unreadable inputs are reported in its words.

mod fixtures;

use fixtures::{copy, ours, sample};
use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(ours()).args(args).output().unwrap()
}

fn quoted(o: &Output) -> String {
    format!(
        "[exit {}] out={:?} err={:?}",
        o.status.code().unwrap_or(0),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The usage text, on stderr, naming the program as itself.
#[test]
fn usage_is_the_references_on_stderr() {
    for (args, code) in [(vec!["--help"], 0), (vec!["-h"], 0), (vec![], 1)] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(code), "{}", quoted(&o));
        assert!(o.stdout.is_empty(), "{}", quoted(&o));
        let err = String::from_utf8_lossy(&o.stderr);
        // Named for what it is: formatelf, however cargo spelled its path.
        assert!(err.starts_with("syntax: formatelf\n"), "{err}");
        assert!(err.ends_with("  [--version]\n  FILENAME...\n"), "{err}");
        // The reference's wording, tabs included, for the entries it describes.
        for line in [
            "  [--print-os-abi]\t\tPrints 'EI_OSABI' field of ELF header",
            "  [--set-os-abi ABI]\t\tSets 'EI_OSABI' field of ELF header to ABI.",
            "  [--no-sort]\t\tDo not sort program+section headers; useful for debugging patchelf.",
            "  [--allowed-rpath-prefixes PREFIXES]\t\tWith '--shrink-rpath', reject rpath entries \
             not starting with the allowed prefix",
            "  [--print-execstack]\t\tPrints whether the object requests an executable stack",
        ] {
            assert!(
                err.contains(&format!("{line}\n")),
                "{line:?} missing from {err}"
            );
        }
        // syntax, 32 options and the FILENAME line.
        assert_eq!(err.lines().count(), 34, "{err}");
    }
    // --help and --version win over the rest of the command line.
    assert_eq!(run(&["--help", "--version"]).stdout, b"");
    assert_eq!(
        String::from_utf8_lossy(&run(&["--version", "nonexistent"]).stdout),
        "formatelf 0.2.2\n"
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
                "[exit 1] out=\"\" err=\"formatelf: getting info about '{name}': No such file \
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
        format!("formatelf: reading '{}': Is a directory\n", dir.display())
    );
    assert_eq!(o.status.code(), Some(1));

    // An @file that is not there.
    let missing = tmp.join("no-rpath-file");
    let o = run(&["--set-rpath", &format!("@{}", missing.display()), "x"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        format!(
            "formatelf: getting info about '{}': No such file or directory\n",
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
        "formatelf: missing argument\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&run(&["x", "--replace-needed", "a"]).stderr),
        "formatelf: missing argument(s)\n"
    );
}
