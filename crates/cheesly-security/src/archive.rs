use crate::signing::SecurityError;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

#[derive(Debug, Clone, Copy)]
pub struct SafeExtractLimits {
    pub max_files: usize,
    pub max_total_bytes: u64,
    pub max_single_file_bytes: u64,
}

impl Default for SafeExtractLimits {
    fn default() -> Self {
        Self {
            max_files: 512,
            max_total_bytes: 512 * 1024 * 1024,       // 512 MiB
            max_single_file_bytes: 256 * 1024 * 1024, // 256 MiB
        }
    }
}

/// Safely extracts a zip archive while rejecting:
/// - Zip-slip / path traversal (`..`, absolute paths, Windows drive prefixes)
/// - Symlinks (unix mode 0o120000)
/// - Zip bombs (excessive file count or uncompressed size)
pub fn safe_extract_zip(
    zip_path: &Path,
    dest_dir: &Path,
    limits: SafeExtractLimits,
) -> Result<Vec<PathBuf>, SecurityError> {
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| SecurityError::Serialization(format!("invalid zip archive: {e}")))?;

    if archive.len() > limits.max_files {
        return Err(SecurityError::Serialization(format!(
            "archive contains {} files, exceeding limit {}",
            archive.len(),
            limits.max_files
        )));
    }

    fs::create_dir_all(dest_dir)?;
    let canonical_dest = fs::canonicalize(dest_dir)?;
    let mut extracted = Vec::new();
    let mut total_written = 0u64;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| SecurityError::Serialization(format!("zip entry error: {e}")))?;

        // Reject symlinks
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(SecurityError::Serialization(format!(
                    "symlink entries are forbidden in update archives: {}",
                    entry.name()
                )));
            }
        }

        let rel_path = Path::new(entry.name());
        if rel_path.is_absolute() {
            return Err(SecurityError::Serialization(format!(
                "absolute path forbidden in archive: {}",
                entry.name()
            )));
        }

        let mut clean_rel = PathBuf::new();
        for comp in rel_path.components() {
            match comp {
                Component::Normal(part) => clean_rel.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(SecurityError::Serialization(format!(
                        "unsafe path component in archive: {}",
                        entry.name()
                    )));
                }
            }
        }

        if clean_rel.as_os_str().is_empty() {
            continue;
        }

        let out_path = canonical_dest.join(&clean_rel);
        if !out_path.starts_with(&canonical_dest) {
            return Err(SecurityError::Serialization(format!(
                "path escape detected for archive entry: {}",
                entry.name()
            )));
        }

        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }

        if entry.size() > limits.max_single_file_bytes {
            return Err(SecurityError::Serialization(format!(
                "entry '{}' exceeds single-file size limit",
                entry.name()
            )));
        }

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut out_file = File::create(&out_path)?;
        let mut limited_reader = io::Read::take(&mut entry, limits.max_single_file_bytes + 1);
        let written = io::copy(&mut limited_reader, &mut out_file)?;
        if written > limits.max_single_file_bytes {
            return Err(SecurityError::Serialization(format!(
                "entry '{}' expanded beyond single-file size limit",
                entry.name()
            )));
        }
        total_written = total_written.saturating_add(written);
        if total_written > limits.max_total_bytes {
            return Err(SecurityError::Serialization(
                "archive total extracted bytes exceeded safety limit".into(),
            ));
        }

        extracted.push(out_path);
    }

    Ok(extracted)
}
