pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cancelled")]
    Cancelled,
    #[error("no disc in the drive")]
    NoDisc,
    #[error("unreadable sector at {lba}: {reason}")]
    BadSector { lba: u64, reason: String },
    /// The disc is copy protected and nothing installed can read it. `hint` tells the user what to do.
    #[error("{what} is copy protected: {hint}")]
    Protected { what: String, hint: String },
    /// An external tool or library is missing.
    #[error("{tool} was not found: {hint}")]
    MissingTool { tool: String, hint: String },
    /// Something has to be set up before this can work.
    #[error("{message}")]
    Blocked { need: crate::Need, message: String },
    /// Files were made, but not all of them, or not whole.
    #[error("{0}")]
    Partial(String),
    /// The output folder cannot hold what is to be written.
    #[error("{0}")]
    NoSpace(String),
    #[error("not found on disc: {0}")]
    NotFound(String),
    #[error("malformed disc structure: {0}")]
    Malformed(String),
    #[error("{0}")]
    Io(std::io::Error),
    #[error("{0}")]
    Other(String),
}

/// A reader of files on a disc can only answer with an `io::Error`; what the drive said is inside.
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        match error.downcast::<Self>() {
            Ok(inner) => inner,
            Err(error) => Self::Io(error),
        }
    }
}

impl Error {
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }
    pub fn malformed(message: impl Into<String>) -> Self {
        Self::Malformed(message.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_drive_said_survives_an_io_error() {
        assert!(matches!(Error::from(std::io::Error::other(Error::NoDisc)), Error::NoDisc));
        assert!(matches!(Error::from(std::io::Error::other("x")), Error::Io(_)));
    }
}
