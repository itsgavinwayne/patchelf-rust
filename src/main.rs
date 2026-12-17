use std::process::ExitCode;

use patchelf_rust::cli::{self, Parsed};
use patchelf_rust::error::{self, Error};

fn main() -> ExitCode {
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // Under the reference's name (a `patchelf` symlink or copy) we answer as
    // the drop-in we are; under our own, as ourselves.
    let id =
        patchelf_rust::identity::from_argv0(raw.first().map_or(std::ffi::OsStr::new(""), |a| a));
    patchelf_rust::identity::install(id);
    let me = id.name();

    // Multi-call (busybox-style): the auto-patchelf personality is selected by
    // argv[0], so a `auto-patchelf-rust`/`auto-patchelf` symlink dispatches here.
    let prog = raw
        .first()
        .and_then(|a| std::path::Path::new(a).file_name())
        .map_or(String::default(), |n| n.to_string_lossy().into_owned());
    if prog.starts_with("auto-") {
        return match patchelf_rust::auto_patchelf_rust::parse_args(raw)
            .and_then(|c| patchelf_rust::auto_patchelf_rust::run(&c))
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("auto-patchelf-rust: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let syntax = || cli::help(me);
    if raw.len() <= 1 {
        eprint!("{}", syntax());
        return ExitCode::FAILURE;
    }

    match cli::parse(raw) {
        Ok(Parsed::Help) => {
            eprint!("{}", syntax());
            ExitCode::SUCCESS
        }
        Ok(Parsed::Version) => {
            println!("{}", id.version());
            ExitCode::SUCCESS
        }
        Ok(Parsed::Run(args)) => match run(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{me}: {e}");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("{me}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &cli::Args) -> error::Result<()> {
    if args.files.is_empty() {
        return Err(Error::Cli("no input files".into()));
    }

    let mutating = args.ops.iter().any(|o| !is_read_only(o));
    let mut mods = patchelf_rust::ops::Modifiers {
        debug: args.debug,
        ..Default::default()
    };
    for op in &args.ops {
        match op {
            cli::Operation::ForceRpath => mods.force_rpath = true,
            cli::Operation::AllowedRpathPrefixes(s) => {
                mods.allowed_rpath_prefixes = s
                    .split(':')
                    .map(str::to_owned)
                    .filter(|p| !p.is_empty())
                    .collect();
            }
            _ => {}
        }
    }

    for file in &args.files {
        let fd = std::fs::File::open(file).map_err(|source| Error::GettingInfo {
            path: file.clone(),
            source: source.into(),
        })?;
        // Borrow the input from the page cache; unchanged sections never copy.
        // A directory opens but will not map: say so in the C library's words.
        let data = unsafe { memmap2::Mmap::map(&fd) }.map_err(|source| Error::Reading {
            path: file.clone(),
            source: if fd.metadata().is_ok_and(|m| m.is_dir()) {
                std::io::Error::from(rustix::io::Errno::ISDIR).into()
            } else {
                source.into()
            },
        })?;
        // The type is judged before the tables are read, as the reference
        // judges it: a relocatable object with a bad table is "wrong ELF
        // type", not a table out of bounds.
        if !patchelf_rust::parser::is_executable_type(&data)? {
            return Err(Error::Unsupported("wrong ELF type".into()));
        }
        let mut image = patchelf_rust::parser::parse(&data)?;
        let mut report = patchelf_rust::ops::Report::default();
        patchelf_rust::ops::apply_all(&mut image, &args.ops, &mods, &mut report)?;
        for line in report.lines {
            println!("{line}");
        }
        // The reference rewrites the symbol tables for any rpath edit, even
        // one that fits in place, and warns about what it finds there.
        if mutating && args.ops.iter().any(is_rpath_edit) {
            patchelf_rust::ops::warn_unnamed_sections(&image);
        }
        if mutating {
            let dest = args.output.as_ref().unwrap_or(file);
            write_output(&mut image, &data, args, &fd, dest)?;
        }
    }
    Ok(())
}

/// Plan the relayout first, so an output out of proportion with its input is
/// refused before any file is created; then write the patched image to `dest`.
///
/// A `dest` that exists and is not the input itself is written into, as the
/// reference writes it: the inode, the mode, the hard links and any symlink to
/// it survive, and a device stays one (upstream's invalid-elf.sh writes its
/// output to /dev/null). A `dest` that does not exist is created with the
/// input's mode. When `dest` is the input, the image goes to a temp file beside
/// it that is renamed into place: the input mmap stays valid (the target is
/// never truncated under us) and a crash can never leave a half-written binary.
/// A failed write drops the temp file unwritten.
fn write_output(
    image: &mut patchelf_rust::ir::ElfImage<'_>,
    data: &[u8],
    args: &cli::Args,
    src: &std::fs::File,
    dest: &std::path::Path,
) -> error::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let io = |source: std::io::Error| Error::Io {
        path: dest.to_path_buf(),
        source: source.into(),
    };
    let placement = patchelf_rust::layout::plan(
        image,
        data,
        args.page_size,
        args.debug,
        args.no_clobber_old_sections,
    )?;
    let src_meta = src.metadata().ok();
    let dest_meta = std::fs::metadata(dest).ok();
    let same_file = match (&src_meta, &dest_meta) {
        (Some(s), Some(d)) => s.dev() == d.dev() && s.ino() == d.ino(),
        _ => false,
    };
    if same_file {
        let dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        {
            let mut out = std::io::BufWriter::new(tmp.as_file_mut());
            patchelf_rust::layout::write(image, data, &placement, &mut out)?;
            std::io::Write::flush(&mut out).map_err(io)?;
        }
        // Carry over the input's mode; the temp file is created 0600.
        if let Some(meta) = &src_meta {
            let _ = tmp.as_file().set_permissions(meta.permissions());
        }
        tmp.persist(dest).map_err(|e| Error::Io {
            path: dest.to_path_buf(),
            source: e.error.into(),
        })?;
        return Ok(());
    }
    // Open (through a symlink) and truncate: a no-op on a device. Creating
    // covers a dangling symlink to the file the reference would create.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dest)
        .map_err(io)?;
    let mut out = std::io::BufWriter::new(&file);
    patchelf_rust::layout::write(image, data, &placement, &mut out)?;
    std::io::Write::flush(&mut out).map_err(io)?;
    if dest_meta.is_none()
        && let Some(meta) = &src_meta
    {
        // Created now: 0600 at most, so give it the input's mode.
        let _ = file.set_permissions(meta.permissions());
    }
    Ok(())
}

fn is_rpath_edit(op: &cli::Operation) -> bool {
    matches!(
        op,
        cli::Operation::SetRpath(_) | cli::Operation::AddRpath(_)
    )
}

fn is_read_only(op: &cli::Operation) -> bool {
    use cli::Operation::{
        PrintExecstack, PrintInterpreter, PrintNeeded, PrintOsAbi, PrintRpath, PrintSoname,
    };
    matches!(
        op,
        PrintInterpreter | PrintOsAbi | PrintSoname | PrintRpath | PrintNeeded | PrintExecstack
    )
}
