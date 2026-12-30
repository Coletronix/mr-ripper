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
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }
    pub fn malformed(message: impl Into<String>) -> Self {
        Self::Malformed(message.into())
    }
}
