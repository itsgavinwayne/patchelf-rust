use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::PathBuf;

use crate::error::{Error, Result};

/// One requested mutation. Pure data: parsing never touches an ELF file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    SetInterpreter(String),
    PrintInterpreter,
    PrintOsAbi,
    SetOsAbi(String),
    PrintSoname,
    SetSoname(String),
    SetRpath(String),
    AddRpath(String),
    RemoveRpath,
    ShrinkRpath,
    AllowedRpathPrefixes(String),
    PrintRpath,
    ForceRpath,
    AddNeeded(String),
    RemoveNeeded(String),
    ReplaceNeeded { old: String, new: String },
    PrintNeeded,
    NoDefaultLib,
    ClearSymbolVersion(String),
    AddDebugTag,
    BuildResolutionCache,
    PrintExecstack,
    ClearExecstack,
    SetExecstack,
    RenameDynamicSymbols(PathBuf),
    SetEntryStub(PathBuf),
}

/// Global flags plus the ordered operation list and target files.
#[derive(Debug, Default, Clone)]
pub struct Args {
    pub ops: Vec<Operation>,
    pub files: Vec<PathBuf>,
    pub page_size: Option<u64>,
    pub no_clobber_old_sections: bool,
    pub output: Option<PathBuf>,
    pub debug: bool,
}

#[derive(Debug)]
pub enum Parsed {
    Run(Args),
    Help,
    Version,
}

/// What a long option does once matched; see [`parse`].
enum Kind {
    /// No value; the operation it stands for.
    Op(Operation),
    /// No value; sets a flag.
    Flag(fn(&mut Args)),
    /// One string value (an `@file` reads the value from the file).
    Str(fn(&mut Args, String)),
    /// One path value, kept as the raw OS string.
    Path(fn(&mut Args, PathBuf)),
    PageSize,
    ReplaceNeeded,
    Help,
    Version,
}
/// The long options, by name: the ones the reference spells. Anything else on
/// the command line, `-main`, `--`, `--print-rpath=x` or a mistyped option,
/// names a file, as it does there; `-h` alone is the one short option.
fn option(name: &str) -> Option<Kind> {
    Some(match name {
        "set-interpreter" | "interpreter" => {
            Kind::Str(|a, v| a.ops.push(Operation::SetInterpreter(v)))
        }
        "page-size" => Kind::PageSize,
        "print-interpreter" => Kind::Op(Operation::PrintInterpreter),
        "print-os-abi" => Kind::Op(Operation::PrintOsAbi),
        "set-os-abi" => Kind::Str(|a, v| a.ops.push(Operation::SetOsAbi(v))),
        "print-soname" => Kind::Op(Operation::PrintSoname),
        "set-soname" => Kind::Str(|a, v| a.ops.push(Operation::SetSoname(v))),
        "set-rpath" => Kind::Str(|a, v| a.ops.push(Operation::SetRpath(v))),
        "add-rpath" => Kind::Str(|a, v| a.ops.push(Operation::AddRpath(v))),
        "remove-rpath" => Kind::Op(Operation::RemoveRpath),
        "shrink-rpath" => Kind::Op(Operation::ShrinkRpath),
        "allowed-rpath-prefixes" => {
            Kind::Str(|a, v| a.ops.push(Operation::AllowedRpathPrefixes(v)))
        }
        "print-rpath" => Kind::Op(Operation::PrintRpath),
        "force-rpath" => Kind::Op(Operation::ForceRpath),
        "add-needed" => Kind::Str(|a, v| a.ops.push(Operation::AddNeeded(v))),
        "remove-needed" => Kind::Str(|a, v| a.ops.push(Operation::RemoveNeeded(v))),
        "replace-needed" => Kind::ReplaceNeeded,
        "print-needed" => Kind::Op(Operation::PrintNeeded),
        "no-default-lib" => Kind::Op(Operation::NoDefaultLib),
        // We never reorder program or section headers (new entries are
        // appended in place), which is exactly what --no-sort requests, so
        // it is accepted as a no-op.
        "no-sort" => Kind::Flag(|_| {}),
        "clear-symbol-version" => Kind::Str(|a, v| a.ops.push(Operation::ClearSymbolVersion(v))),
        "add-debug-tag" => Kind::Op(Operation::AddDebugTag),
        "set-entry-stub" => Kind::Path(|a, v| a.ops.push(Operation::SetEntryStub(v))),
        "build-resolution-cache" => Kind::Op(Operation::BuildResolutionCache),
        "print-execstack" => Kind::Op(Operation::PrintExecstack),
        "clear-execstack" => Kind::Op(Operation::ClearExecstack),
        "set-execstack" => Kind::Op(Operation::SetExecstack),
        "rename-dynamic-symbols" => {
            Kind::Path(|a, v| a.ops.push(Operation::RenameDynamicSymbols(v)))
        }
        "no-clobber-old-sections" => Kind::Flag(|a| a.no_clobber_old_sections = true),
        "output" => Kind::Path(|a, v| a.output = Some(v)),
        "debug" => Kind::Flag(|a| a.debug = true),
        "help" => Kind::Help,
        "version" => Kind::Version,
        _ => return None,
    })
}

/// `@file` indirection: the value is read verbatim from the named file.
fn resolve(arg: &OsStr) -> Result<String> {
    let s = arg.to_string_lossy();
    let Some(path) = s.strip_prefix('@') else {
        return arg
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Cli("argument is not valid UTF-8".into()));
    };
    let bytes = fs::read(path).map_err(|source| {
        if is_dir(&source) {
            Error::Reading {
                path: PathBuf::from(path),
                source: source.into(),
            }
        } else {
            Error::GettingInfo {
                path: PathBuf::from(path),
                source: source.into(),
            }
        }
    })?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether an I/O error is `EISDIR`, in the words of the C library.
fn is_dir(e: &std::io::Error) -> bool {
    rustix::io::Errno::from_io_error(e) == Some(rustix::io::Errno::ISDIR)
}

/// Parse the command line (`argv`, `argv[0]` included) the way the reference
/// does: a `--name` spelled exactly as one of its options is that option and
/// takes its value(s) from the words that follow, whatever they look like;
/// `-h` asks for help; every other word names a file. `--help` and
/// `--version` win wherever they appear.
///
/// # Errors
/// An option without its value(s), one whose value is not valid UTF-8, or a
/// `--page-size` that is not a page size.
pub fn parse<I>(raw: I) -> Result<Parsed>
where
    I: IntoIterator<Item = OsString>,
{
    let mut words = raw.into_iter();
    let _argv0 = words.next();
    let words: Vec<OsString> = words.collect();
    let mut args = Args::default();
    let mut i = 0;
    while let Some(word) = words.get(i) {
        i += 1;
        let kind = word.to_str().and_then(|w| {
            if w == "-h" {
                option("help")
            } else {
                w.strip_prefix("--").and_then(option)
            }
        });
        let Some(kind) = kind else {
            args.files.push(PathBuf::from(word));
            continue;
        };
        let value = |i: &mut usize| -> Result<OsString> {
            let v = words
                .get(*i)
                .cloned()
                .ok_or_else(|| Error::Cli("missing argument".into()))?;
            *i += 1;
            Ok(v)
        };
        match kind {
            Kind::Op(o) => args.ops.push(o),
            Kind::Flag(set) => set(&mut args),
            Kind::Help => return Ok(Parsed::Help),
            Kind::Version => return Ok(Parsed::Version),
            Kind::Str(set) => set(&mut args, resolve(&value(&mut i)?)?),
            Kind::Path(set) => set(&mut args, PathBuf::from(value(&mut i)?)),
            Kind::PageSize => {
                let s = resolve(&value(&mut i)?)?;
                let n: u64 = s.parse().map_err(|_| {
                    Error::Cli("invalid argument to --page-size: not a number".into())
                })?;
                if !crate::layout::page_size_valid(n) {
                    return Err(Error::Cli(format!(
                        "invalid argument to --page-size {n}: the target machine's page size, a \
                         power of two between 4096 and 2097152"
                    )));
                }
                args.page_size = Some(n);
            }
            Kind::ReplaceNeeded => {
                let old = resolve(&value(&mut i)?)?;
                let new = resolve(
                    words
                        .get(i)
                        .ok_or_else(|| Error::Cli("missing argument(s)".into()))?,
                )?;
                i += 1;
                args.ops.push(Operation::ReplaceNeeded { old, new });
            }
        }
    }

    if args.ops.contains(&Operation::ForceRpath)
        && args.ops.contains(&Operation::BuildResolutionCache)
    {
        return Err(Error::Cli(
            "--build-resolution-cache cannot be combined with --force-rpath".into(),
        ));
    }
    Ok(Parsed::Run(args))
}

/// The usage text, for a program going by `name`: one line per option, in
/// the order the reference lists them (completion scripts match the names
/// and argument placeholders), each described in this program's words, with
/// our own `--set-entry-stub` after `--set-interpreter`.
#[must_use]
pub fn help(name: &str) -> String {
    let mut s = format!("syntax: {name}\n");
    // The widest option with its brackets and indentation, plus a gap.
    let column = OPTIONS
        .iter()
        .map(|(opt, _)| opt.len() + 6)
        .max()
        .unwrap_or(0)
        + 2;
    for (opt, text) in OPTIONS {
        let line = format!("  [--{opt}]");
        s.push_str(&line);
        if !text.is_empty() {
            s.extend(std::iter::repeat_n(' ', column - line.len()));
            s.push_str(text);
        }
        s.push('\n');
    }
    s.push_str("  FILENAME...\n");
    s
}

/// `(option with its argument placeholder, what it does)`, in the
/// reference's order.
const OPTIONS: &[(&str, &str)] = &[
    (
        "set-interpreter FILENAME",
        "Sets the ELF interpreter, the dynamic loader the kernel starts the program with",
    ),
    (
        "set-entry-stub FILE",
        "Makes the position-independent code in FILE the program's entry point",
    ),
    (
        "page-size SIZE",
        "Page size of the target machine, a power of two from 4096 to 2097152 (default: the \
         input's architecture)",
    ),
    ("print-interpreter", "Prints the interpreter path"),
    ("print-os-abi", "Prints the EI_OSABI byte of the ELF header"),
    (
        "set-os-abi ABI",
        "Sets EI_OSABI to the named ABI (sysv, hp-ux, netbsd, linux, gnu, freebsd, ...)",
    ),
    ("print-soname", "Prints DT_SONAME, if the object has one"),
    (
        "set-soname SONAME",
        "Sets or adds DT_SONAME on a shared object",
    ),
    (
        "set-rpath RPATH",
        "Replaces the run path with RPATH, a colon-separated list of directories (DT_RPATH \
         rather than DT_RUNPATH with --force-rpath)",
    ),
    ("add-rpath RPATH", "Appends RPATH to the run path"),
    ("remove-rpath", "Deletes DT_RPATH and DT_RUNPATH"),
    (
        "shrink-rpath",
        "Drops the run path directories that hold none of the needed libraries",
    ),
    (
        "allowed-rpath-prefixes PREFIXES",
        "With --shrink-rpath, also drops the run path entries that start with none of the \
         colon-separated PREFIXES",
    ),
    (
        "print-rpath",
        "Prints DT_RUNPATH, or DT_RPATH when there is no DT_RUNPATH",
    ),
    (
        "force-rpath",
        "Uses the obsolete DT_RPATH rather than DT_RUNPATH",
    ),
    ("add-needed LIBRARY", "Adds LIBRARY as a DT_NEEDED entry"),
    (
        "remove-needed LIBRARY",
        "Removes the DT_NEEDED entry naming LIBRARY",
    ),
    (
        "replace-needed LIBRARY NEW_LIBRARY",
        "Repoints the DT_NEEDED entry for LIBRARY, and its version-need record, to \
         NEW_LIBRARY",
    ),
    ("print-needed", "Prints the DT_NEEDED entries, one per line"),
    (
        "no-default-lib",
        "Marks the object so the loader skips its default library search paths (DF_1_NODEFLIB)",
    ),
    (
        "no-sort",
        "Accepted for compatibility: headers are never reordered",
    ),
    (
        "clear-symbol-version SYMBOL",
        "Makes the dynamic symbol SYMBOL unversioned",
    ),
    (
        "add-debug-tag",
        "Adds DT_DEBUG when the dynamic section lacks it",
    ),
    (
        "build-resolution-cache",
        "Records where the run path resolves each needed library in a .note.nixos.ldcache \
         note",
    ),
    (
        "print-execstack",
        "Prints the executable-stack request of PT_GNU_STACK (X, - or ? without the header)",
    ),
    (
        "clear-execstack",
        "Clears the executable-stack flag of PT_GNU_STACK, adding the header if needed",
    ),
    (
        "set-execstack",
        "Sets the executable-stack flag of PT_GNU_STACK, adding the header if needed",
    ),
    (
        "rename-dynamic-symbols NAME_MAP_FILE",
        "Renames dynamic symbols as NAME_MAP_FILE says, one \"old new\" pair per line",
    ),
    (
        "no-clobber-old-sections",
        "Keeps the bytes of moved sections where they were instead of zeroing them",
    ),
    (
        "output FILE",
        "Writes the result to FILE rather than in place",
    ),
    ("debug", "Explains the relayout on stderr"),
    ("version", "Prints the version"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn os(args: &[&str]) -> Vec<OsString> {
        std::iter::once(OsString::from("patchelf-rust"))
            .chain(args.iter().map(OsString::from))
            .collect()
    }

    fn run(args: &[&str]) -> Args {
        match parse(os(args)).unwrap() {
            Parsed::Run(a) => a,
            _ => panic!("expected Run"),
        }
    }

    #[test]
    fn preserves_operation_order() {
        let a = run(&["--add-rpath", "/a", "--set-soname", "libx.so", "main"]);
        assert_eq!(
            a.ops,
            vec![
                Operation::AddRpath("/a".into()),
                Operation::SetSoname("libx.so".into()),
            ]
        );
        assert_eq!(a.files, vec![PathBuf::from("main")]);
    }

    #[test]
    fn replace_needed_takes_two_values() {
        let a = run(&["--replace-needed", "old.so", "new.so", "main"]);
        assert_eq!(
            a.ops,
            vec![Operation::ReplaceNeeded {
                old: "old.so".into(),
                new: "new.so".into()
            }]
        );
        assert_eq!(
            parse(os(&["main", "--replace-needed", "old.so"]))
                .unwrap_err()
                .to_string(),
            "missing argument(s)"
        );
        assert_eq!(
            parse(os(&["main", "--set-rpath"])).unwrap_err().to_string(),
            "missing argument"
        );
    }

    #[test]
    fn at_file_indirection() {
        let dir = std::env::temp_dir().join("patchelf_rust_cli_test");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("rpath");
        std::fs::write(&f, "/from/file").unwrap();
        let a = run(&["--set-rpath", &format!("@{}", f.display()), "main"]);
        assert_eq!(a.ops, vec![Operation::SetRpath("/from/file".into())]);
        // A missing file is reported like an unreadable input, in the
        // reference's words.
        let missing = dir.join("no-such-rpath-file");
        let err = parse(os(&[
            "--set-rpath",
            &format!("@{}", missing.display()),
            "main",
        ]))
        .unwrap_err()
        .to_string();
        assert!(
            err.starts_with(&format!("getting info about '{}': ", missing.display())),
            "{err}"
        );
        assert!(err.ends_with("No such file or directory"), "{err}");
    }

    /// Every word that is not one of our options names a file, as with the
    /// reference: a single-dash word, `--`, an option with `=`, a mistyped
    /// option. An option's value is whatever follows, option-looking or not.
    #[test]
    fn anything_unrecognized_is_a_file() {
        let a = run(&[
            "--print-rpath",
            "-main",
            "--",
            "--print-rpath=x",
            "--interp",
            "-",
            "",
        ]);
        assert_eq!(a.ops, vec![Operation::PrintRpath]);
        assert_eq!(
            a.files,
            ["-main", "--", "--print-rpath=x", "--interp", "-", ""].map(PathBuf::from)
        );
        // Options and files may interleave; the reference reads options
        // wherever they are.
        let a = run(&["main", "--set-rpath", "--print-rpath", "other"]);
        assert_eq!(a.ops, vec![Operation::SetRpath("--print-rpath".into()),]);
        assert_eq!(a.files, vec![PathBuf::from("main"), PathBuf::from("other")]);
        // -h is the one short option; --help and --version stop the parse.
        assert!(matches!(parse(os(&["main", "-h"])).unwrap(), Parsed::Help));
        assert!(matches!(
            parse(os(&["--version", "main"])).unwrap(),
            Parsed::Version
        ));
        assert!(matches!(
            parse(os(&["--help", "main"])).unwrap(),
            Parsed::Help
        ));
        // A non-UTF-8 word is a file too.
        let mut raw = os(&["--print-rpath"]);
        raw.push(OsString::from_vec(vec![0xff, b'm']));
        let Parsed::Run(a) = parse(raw).unwrap() else {
            panic!("expected Run")
        };
        assert_eq!(a.files.len(), 1);
        assert_eq!(a.files[0].as_os_str().as_encoded_bytes(), [0xff, b'm']);
    }

    /// Path-valued options keep bytes that are not UTF-8.
    #[test]
    fn path_values_stay_os_strings() {
        let mut raw = os(&["--output", "--rename-dynamic-symbols"]);
        raw.push(OsString::from_vec(vec![0xfe]));
        let Parsed::Run(a) = parse(raw).unwrap() else {
            panic!("expected Run")
        };
        assert_eq!(a.output, Some(PathBuf::from("--rename-dynamic-symbols")));
        assert_eq!(a.files, vec![PathBuf::from(OsString::from_vec(vec![0xfe]))]);
    }

    /// `--page-size` declares the target machine's page size: a power of two
    /// from 4 KiB (smaller values would make the header LOAD unmappable) up to
    /// 2 MiB (the largest max-page-size linkers record).
    #[test]
    fn page_size_must_be_a_page() {
        for bad in ["0", "1", "2", "3", "4095", "4194304", "x", "-4096"] {
            assert!(
                parse(os(&["--page-size", bad, "main"])).is_err(),
                "accepted --page-size {bad}"
            );
        }
        for good in ["4096", "65536", "2097152"] {
            let Parsed::Run(a) = parse(os(&["--page-size", good, "main"])).unwrap() else {
                panic!("expected Run")
            };
            assert!(a.page_size.is_some());
        }
    }

    #[test]
    fn help_and_version() {
        assert!(matches!(parse(os(&["--help"])).unwrap(), Parsed::Help));
        assert!(matches!(
            parse(os(&["--version"])).unwrap(),
            Parsed::Version
        ));
    }

    /// The cache records run-path resolutions, which `--force-rpath` changes
    /// the meaning of (`DT_RPATH` is searched after `DT_RUNPATH`); the
    /// reference refuses the pair outright, in either order.
    #[test]
    fn build_resolution_cache_refuses_force_rpath() {
        for args in [
            &["--force-rpath", "--build-resolution-cache", "main"][..],
            &["--build-resolution-cache", "--force-rpath", "main"],
        ] {
            let err = parse(os(args)).unwrap_err();
            assert!(
                err.to_string()
                    .contains("cannot be combined with --force-rpath"),
                "{err}"
            );
        }
        assert!(parse(os(&["--force-rpath", "--set-rpath", "/x", "main"])).is_ok());
    }

    /// The usage lists every option the parser knows, one bracketed line
    /// each in the table's order, and the FILENAME line; the descriptions are
    /// this program's, so none of the reference's sentences is to be found.
    #[test]
    fn help_lists_every_option() {
        let text = help("patchelf");
        assert!(text.starts_with("syntax: patchelf\n"), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), OPTIONS.len() + 2, "{text}");
        assert_eq!(lines.last(), Some(&"  FILENAME..."), "{text}");
        for (i, (opt, _)) in OPTIONS.iter().enumerate() {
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
        for name in [
            "set-interpreter",
            "interpreter",
            "page-size",
            "print-interpreter",
            "print-os-abi",
            "set-os-abi",
            "print-soname",
            "set-soname",
            "set-rpath",
            "add-rpath",
            "remove-rpath",
            "shrink-rpath",
            "allowed-rpath-prefixes",
            "print-rpath",
            "force-rpath",
            "add-needed",
            "remove-needed",
            "replace-needed",
            "print-needed",
            "no-default-lib",
            "no-sort",
            "clear-symbol-version",
            "add-debug-tag",
            "set-entry-stub",
            "build-resolution-cache",
            "print-execstack",
            "clear-execstack",
            "set-execstack",
            "rename-dynamic-symbols",
            "no-clobber-old-sections",
            "output",
            "debug",
            "version",
            "help",
        ] {
            assert!(option(name).is_some(), "{name} unknown");
            if name != "interpreter" && name != "help" {
                assert!(text.contains(&format!("  [--{name}")), "{name} not listed");
            }
        }
        assert!(option("interp").is_none());
    }
}
