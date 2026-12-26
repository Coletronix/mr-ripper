//! Free disk space.
use std::path::{Path, PathBuf};

/// Bytes free at `path`, or at its nearest folder that exists.
pub fn free(path: &Path) -> Option<u64> {
    let mut at: PathBuf = path.to_owned();
    while !at.exists() {
        at = at.parent()?.to_owned();
    }
    fs4::available_space(&at).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_folders_use_their_parent() {
        let dir = std::env::temp_dir();
        assert!(super::free(&dir.join("not/yet/made")).is_some_and(|bytes| bytes > 0));
    }
}
