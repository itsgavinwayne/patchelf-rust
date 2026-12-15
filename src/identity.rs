//! What the program calls itself. Invoked under the reference's name
//! (`patchelf` as `argv[0]`, through a symlink or a copy), it answers as the
//! drop-in it is: that name on the version line, in the usage and before its
//! messages, and the version it is compatible with. Otherwise it is
//! `formatelf`, and says so. Library code reads the choice through [`name`],
//! which is `formatelf` until a `main` installs one.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::OnceLock;

/// The reference release whose behaviour this build tracks.
pub const PATCHELF_COMPAT: &str = "0.19.3-compatible";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// `argv[0]`'s base name is `patchelf` (or `patchelf-<something>`).
    Patchelf,
    /// Anything else.
    Formatelf,
}

impl Identity {
    /// The name the program goes by: in the usage's first line and before
    /// every message.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Identity::Patchelf => "patchelf",
            Identity::Formatelf => "formatelf",
        }
    }

    /// The `--version` line: the reference's name and the release it
    /// answers as, with our own version in parentheses; or just ours.
    #[must_use]
    pub fn version(self) -> String {
        match self {
            Identity::Patchelf => format!("patchelf {PATCHELF_COMPAT} (formatelf {VERSION})"),
            Identity::Formatelf => format!("formatelf {VERSION}"),
        }
    }
}

/// Our own version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The identity for a program invoked as `argv0`: the reference's when its
/// base name is `patchelf`, or starts `patchelf-` (a versioned install
/// name); ours for anything else, including our own name.
#[must_use]
pub fn from_argv0(argv0: &OsStr) -> Identity {
    let base = Path::new(argv0)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    if base == "patchelf" || base.starts_with("patchelf-") {
        Identity::Patchelf
    } else {
        Identity::Formatelf
    }
}

static INSTALLED: OnceLock<Identity> = OnceLock::new();

/// Record the identity `main` runs under, for [`name`]. The first call wins.
pub fn install(id: Identity) {
    let _ = INSTALLED.set(id);
}

/// The name to address the user by: the installed identity's, or
/// `formatelf` when none was installed (library use, tests).
#[must_use]
pub fn name() -> &'static str {
    INSTALLED.get().map_or("formatelf", |i| i.name())
}

#[cfg(test)]
mod tests {
    use super::{Identity, from_argv0};
    use std::ffi::OsStr;

    /// Every way of naming the program, and what it is called then.
    #[test]
    fn the_name_follows_argv0() {
        for argv0 in [
            "patchelf",
            "../src/patchelf",
            "/nix/store/x-patchelf-0.19.3/bin/patchelf",
            "patchelf-0.19.3",
        ] {
            assert_eq!(from_argv0(OsStr::new(argv0)), Identity::Patchelf, "{argv0}");
        }
        for argv0 in [
            "formatelf",
            "/work/target/release/formatelf",
            "auto-patchelf",
            "patchelfx",
            "xpatchelf",
            "",
        ] {
            assert_eq!(
                from_argv0(OsStr::new(argv0)),
                Identity::Formatelf,
                "{argv0}"
            );
        }
        // A name that is not UTF-8 is not the reference's.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                from_argv0(OsStr::from_bytes(b"patch\xe6lf")),
                Identity::Formatelf
            );
        }
    }

    /// The version lines, as the owner settled them.
    #[test]
    fn version_lines() {
        assert_eq!(
            Identity::Patchelf.version(),
            format!(
                "patchelf {} (formatelf {})",
                super::PATCHELF_COMPAT,
                super::VERSION
            )
        );
        assert_eq!(
            Identity::Formatelf.version(),
            format!("formatelf {}", super::VERSION)
        );
        assert_eq!(Identity::Patchelf.name(), "patchelf");
        assert_eq!(Identity::Formatelf.name(), "formatelf");
    }
}
