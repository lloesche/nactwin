use std::fmt;
use std::path::Path;

/// Why something didn't work, in words for the user. All the program does with a problem is to
/// show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message(String);

pub type Result<T> = std::result::Result<T, Message>;

impl Message {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// For a problem with a file or folder; use with `map_err`.
    pub fn at(path: &Path) -> impl Fn(std::io::Error) -> Self {
        move |err| Self(format!("{}: {err}", path.display()))
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<nac_coding_link::Error> for Message {
    fn from(err: nac_coding_link::Error) -> Self {
        Self(err.to_string())
    }
}

impl From<std::io::Error> for Message {
    fn from(err: std::io::Error) -> Self {
        Self(err.to_string())
    }
}
