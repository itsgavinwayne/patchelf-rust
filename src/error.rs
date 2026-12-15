use std::path::PathBuf;

/// An I/O error shown the way the C library words it (`strerror`, as the
/// reference prints it: "No such file or directory"), without Rust's
/// "(os error N)" suffix.
#[derive(Debug)]
pub struct OsError(pub std::io::Error);

impl From<std::io::Error> for OsError {
    fn from(e: std::io::Error) -> Self {
        Self(e)
    }
}

/// `io::Error`'s message is the strerror text followed by " (os error N)";
/// keep the text.
fn bare_message(text: &str) -> &str {
    match text.rfind(" (os error ") {
        Some(at)
            if text[at + 11..]
                .strip_suffix(')')
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())) =>
        {
            &text[..at]
        }
        _ => text,
    }
}

impl std::fmt::Display for OsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = self.0.to_string();
        f.write_str(bare_message(&text))
    }
}

impl std::error::Error for OsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: OsError,
    },

    /// An input (or an `@file`) could not be opened, in the reference's words.
    #[error("getting info about '{path}': {source}")]
    GettingInfo {
        path: PathBuf,
        #[source]
        source: OsError,
    },

    /// An input could be opened but not read.
    #[error("reading '{path}': {source}")]
    Reading {
        path: PathBuf,
        #[source]
        source: OsError,
    },

    #[error("unsupported ELF: {0}")]
    Unsupported(String),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("{0}")]
    Missing(String),

    #[error("serialize error: {0}")]
    Serialize(String),

    #[error("constraint violated: {0}")]
    Constraint(String),

    #[error("{0}")]
    Cli(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::{Error, OsError};

    /// The C library's wording, without Rust's code suffix; other errors
    /// read as they are.
    #[test]
    fn os_error_reads_like_strerror() {
        assert_eq!(
            OsError::from(std::io::Error::from_raw_os_error(2)).to_string(),
            "No such file or directory"
        );
        assert_eq!(
            Error::GettingInfo {
                path: "x".into(),
                source: std::io::Error::from_raw_os_error(21).into(),
            }
            .to_string(),
            "getting info about 'x': Is a directory"
        );
        let custom = std::io::Error::other("odd (os error x)");
        assert_eq!(OsError::from(custom).to_string(), "odd (os error x)");
    }
}
