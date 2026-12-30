//! Tells whether an added plugin is still the one the user allowed.
use ring::digest::{Context, SHA256};
use std::path::{Path, PathBuf};

/// Enough for scripts and what belongs to them. It is all read before each run, so it has to stay small.
const MOST_FILES: usize = 1000;
const MOST_BYTES: u64 = 32 << 20;
const DEEPEST: usize = 16;

/// A text that is another one as soon as any file in the folder is: the description with its presets, or a script.
pub fn of(folder: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect(folder, 0, &mut files).map_err(|e| format!("Its folder cannot be read: {e}"))?;
    files.sort();
    let mut sum = Context::new(&SHA256);
    let mut left = MOST_BYTES;
    for path in files {
        let cannot = |e: std::io::Error| format!("{} cannot be read: {e}", path.display());
        let size = std::fs::metadata(&path).map_err(cannot)?.len();
        left = left.checked_sub(size).ok_or("Its folder is too large; 32 MB is the most a plugin may have")?;
        let bytes = std::fs::read(&path).map_err(cannot)?;
        // With lengths, so that nothing can move from one file or name to the next unseen.
        for part in [path.strip_prefix(folder).unwrap_or(&path).as_os_str().as_encoded_bytes(), &bytes] {
            sum.update(&(part.len() as u64).to_le_bytes());
            sum.update(part);
        }
    }
    Ok(sum.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Every file below a folder, also through links.
fn collect(folder: &Path, depth: usize, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        let about = std::fs::metadata(&path)?;
        if about.is_dir() && depth < DEEPEST {
            collect(&path, depth + 1, files)?;
        } else if about.is_file() && files.len() < MOST_FILES {
            files.push(path);
        } else {
            return Err(std::io::Error::other(format!("there is too much in it, or something that is not a file, at {}", path.display())));
        }
    }
    Ok(())
}
