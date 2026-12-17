//! What the program calls itself. Invoked under the reference's name
//! (`patchelf` as `argv[0]`, through a symlink or a copy), it answers as the
//! drop-in it is: that name on the version line, in the usage and before its
//! messages, and the version it is compatible with. Otherwise it is
//! `patchelf-rust`, and says so. Library code reads the choice through [`name`],
//! which is `patchelf-rust` until a `main` installs one.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::OnceLock;

/// The reference release whose behaviour this build tracks.
pub const PATCHELF_COMPAT: &str = "0.19.3-compatible";

/// Our own name, as `argv[0]`'s base name and in the usage and the messages.
pub const OWN_NAME: &str = "patchelf-rust";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// `argv[0]`'s base name is `patchelf`, or `patchelf-` followed by a
    /// version (`patchelf-0.19.3`); our own `patchelf-rust` is not.
    Patchelf,
    /// Anything else.
    PatchelfRust,
}

impl Identity {
    /// The name the program goes by: in the usage's first line and before
    /// every message.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Identity::Patchelf => "patchelf",
            Identity::PatchelfRust => OWN_NAME,
        }
    }

    /// The `--version` line: the reference's name and the release it
    /// answers as, with our own name and version in parentheses; or just ours.
    #[must_use]
    pub fn version(self) -> String {
        match self {
            Identity::Patchelf => format!("patchelf {PATCHELF_COMPAT} ({OWN_NAME} {VERSION})"),
            Identity::PatchelfRust => format!("{OWN_NAME} {VERSION}"),
        }
    }
}

/// Our own version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The identity for a program invoked as `argv0`: the reference's when its
/// base name is exactly `patchelf`, or `patchelf-` followed by a digit (a
/// versioned install name such as `patchelf-0.19.3`); ours for anything else.
/// Our own name starts with `patchelf-` too, so the version is what tells the
/// reference's names from ours: `patchelf-rust` and `patchelf-rust-0.1.0` are
/// ours.
#[must_use]
pub fn from_argv0(argv0: &OsStr) -> Identity {
    let base = Path::new(argv0)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    if is_reference_name(base) {
        Identity::Patchelf
    } else {
        Identity::PatchelfRust
    }
}

/// Whether a base name is the reference's: `patchelf` itself, or `patchelf-`
/// with a version (something starting with a digit) behind it.
fn is_reference_name(base: &str) -> bool {
    base == "patchelf"
        || base
            .strip_prefix("patchelf-")
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

static INSTALLED: OnceLock<Identity> = OnceLock::new();

/// Record the identity `main` runs under, for [`name`]. The first call wins.
pub fn install(id: Identity) {
    let _ = INSTALLED.set(id);
}

/// The name to address the user by: the installed identity's, or our own
/// when none was installed (library use, tests).
#[must_use]
pub fn name() -> &'static str {
    INSTALLED.get().map_or(OWN_NAME, |i| i.name())
}

#[cfg(test)]
mod tests {
    use super::{Identity, OWN_NAME, from_argv0};
    use std::ffi::OsStr;

    /// Every way of naming the program, and what it is called then.
    #[test]
    fn the_name_follows_argv0() {
        for argv0 in [
            "patchelf",
            "../src/patchelf",
            "/nix/store/x-patchelf-0.19.3/bin/patchelf",
            "patchelf-0.19.3",
            "patchelf-0",
            "patchelf-1",
        ] {
            assert_eq!(from_argv0(OsStr::new(argv0)), Identity::Patchelf, "{argv0}");
        }
        // Our own name starts with `patchelf-` and is not the reference's,
        // whatever follows it; nor is any other word behind the dash.
        for argv0 in [
            OWN_NAME,
            "/work/target/release/patchelf-rust",
            "patchelf-rust-0.1.0",
            "patchelf-rust-dev",
            "auto-patchelf-rust",
            "auto-patchelf",
            "patchelfx",
            "xpatchelf",
            "patchelf-",
            "patchelf-reference",
            "",
        ] {
            assert_eq!(
                from_argv0(OsStr::new(argv0)),
                Identity::PatchelfRust,
                "{argv0}"
            );
        }
        // A name that is not UTF-8 is not the reference's.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                from_argv0(OsStr::from_bytes(b"patch\xe6lf")),
                Identity::PatchelfRust
            );
        }
    }

    /// The version lines, as the owner settled them.
    #[test]
    fn version_lines() {
        assert_eq!(
            Identity::Patchelf.version(),
            format!(
                "patchelf {} ({OWN_NAME} {})",
                super::PATCHELF_COMPAT,
                super::VERSION
            )
        );
        assert_eq!(
            Identity::PatchelfRust.version(),
            format!("{OWN_NAME} {}", super::VERSION)
        );
        assert_eq!(Identity::Patchelf.name(), "patchelf");
        assert_eq!(Identity::PatchelfRust.name(), OWN_NAME);
        assert_eq!(super::name(), OWN_NAME, "nothing installed: our own name");
    }
}
