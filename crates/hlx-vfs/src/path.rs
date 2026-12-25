use crate::error::VfsError;

/// Normalizes a virtual path into a canonical POSIX-style relative path.
///
/// Rejects empty paths, NUL bytes, absolute POSIX/Windows paths, drive prefixes,
/// and parent-directory (`..`) traversals escaping the virtual workspace root.
pub fn normalize_virtual_path(raw: &str) -> Result<String, VfsError> {
    if raw.is_empty() {
        return Err(VfsError::InvalidPath {
            path: raw.to_owned(),
            reason: "path must not be empty",
        });
    }

    if raw.contains('\0') {
        return Err(VfsError::InvalidPath {
            path: raw.to_owned(),
            reason: "path must not contain NUL bytes",
        });
    }

    let bytes = raw.as_bytes();
    let has_leading_sep = bytes.first().is_some_and(|&b| b == b'/' || b == b'\\');
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if has_leading_sep || has_drive_prefix {
        return Err(VfsError::PathTraversal {
            path: raw.to_owned(),
        });
    }

    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split(['/', '\\']) {
        match segment {
            "" | "." => continue,
            ".." => {
                if segments.pop().is_none() {
                    return Err(VfsError::PathTraversal {
                        path: raw.to_owned(),
                    });
                }
            }
            other => segments.push(other),
        }
    }

    if segments.is_empty() {
        return Err(VfsError::InvalidPath {
            path: raw.to_owned(),
            reason: "path does not name a file",
        });
    }

    Ok(segments.join("/"))
}
