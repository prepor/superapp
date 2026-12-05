//! Filesystem path resolution (`~` <-> real OS path), MIME inference, safe sibling copy naming,
//! and canonicalized containment checks.

use std::path::{Path, PathBuf};

use superapp_core::{
    display_basename, display_join, normalize_opaque_display_path, normalize_user_path_input,
};

/// Default home root for the current platform:
/// - Android Galaxy Fold 8: `/storage/emulated/0` (Internal Storage root under `MANAGE_EXTERNAL_STORAGE`)
/// - macOS / Linux: `$HOME` (falling back to `/`)
pub fn default_home_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        PathBuf::from("/storage/emulated/0")
    }
    #[cfg(not(target_os = "android"))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }
}

/// Strictly converts an opaque display path (`~`, `~/Downloads`, `/tmp/foo`, `~/report.txt `,
/// `~/proj/~/Documents`, `~/Docs/~$Report.docx`) into a real OS path using `home`.
///
/// NEVER trims whitespace and NEVER applies Emacs `//` or `/~` root restart.
/// Returns `Err` for empty/relative paths or `..` escaping above `~`.
pub fn try_real_path_with_home(home: &Path, display: &str) -> Result<PathBuf, String> {
    let normalized = normalize_opaque_display_path(display)
        .ok_or_else(|| format!("“{display}” is not a valid path (must start with `~` or `/`)"))?;
    if normalized == "~" {
        return Ok(home.to_path_buf());
    }
    if let Some(rest) = normalized.strip_prefix("~/") {
        let mut out = home.to_path_buf();
        for seg in rest.split('/').filter(|s| !s.is_empty()) {
            out.push(seg);
        }
        return Ok(out);
    }
    Ok(PathBuf::from(normalized))
}

/// Converts an opaque display path (`~`, `~/Downloads`, `/tmp/foo`) into a real OS path using `home`.
/// Preserves literal trailing whitespace, inner `~` segments, and `~$` names.
pub fn real_path_with_home(home: &Path, display: &str) -> PathBuf {
    if let Ok(p) = try_real_path_with_home(home, display) {
        return p;
    }
    // Never fall back to a relative PathBuf: preserve absolute paths verbatim if they already start with `/`.
    if display.starts_with('/') {
        PathBuf::from(display)
    } else {
        home.to_path_buf()
    }
}

/// Parses a **user-typed** path from the `Go to` bar (applying trim + Emacs `//`/`/~` root restart)
/// into `(normalized_display_path, real_os_path)`.
pub fn parse_typed_path_with_home(home: &Path, typed: &str) -> Option<(String, PathBuf)> {
    let norm = normalize_user_path_input(typed)?;
    let real = try_real_path_with_home(home, &norm).ok()?;
    Some((norm, real))
}

/// Converts a real OS path back into display spelling (`~` / `~/…` when under `home`, else `/…`).
pub fn display_path_with_home(home: &Path, real: &Path) -> String {
    if let Ok(rest) = real.strip_prefix(home) {
        if rest.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.to_string_lossy().trim_start_matches('/'))
        }
    } else {
        let s = real.to_string_lossy().into_owned();
        if s.is_empty() { "/".into() } else { s }
    }
}

/// Infers a clean MIME type from a filename's extension.
pub fn mime_of_name(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" | "heif" => "image/heic",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "pdf" => "application/pdf",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "tar" => "application/x-tar",
        "txt" | "log" | "rs" | "toml" | "py" | "go" | "js" | "ts" | "tsx" | "jsx" | "kt"
        | "java" | "swift" | "c" | "h" | "cpp" | "sh" | "zsh" | "sql" | "ini" | "cfg" | "tla" => {
            "text/plain"
        }
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "json" | "jsonl" => "application/json",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        _ => "application/octet-stream",
    }
}

/// Allocates a free copy name inside `dest_dir` when duplicating a file into its own directory:
/// `notes.txt` -> `notes copy.txt` -> `notes copy 2.txt`.
/// Handles dotfiles cleanly (`.env` -> `.env copy` -> `.env copy 2`).
pub fn unique_same_dir_copy_name(
    dest_dir: &str,
    original_name: &str,
    mut exists: impl FnMut(&str) -> bool,
) -> String {
    let (stem, ext) = split_stem_ext(original_name);
    for n in 1..=10_000_usize {
        let candidate_name = if n == 1 {
            format!("{stem} copy{ext}")
        } else {
            format!("{stem} copy {n}{ext}")
        };
        let candidate_path = display_join(dest_dir, &candidate_name);
        if !exists(&candidate_path) {
            return candidate_name;
        }
    }
    format!("{stem} copy {}", display_basename(original_name))
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    // Dotfiles with no second dot (e.g. `.env`, `.gitignore`) have no extension.
    if let Some(rest) = name.strip_prefix('.') {
        if let Some(dot) = rest.rfind('.')
            && dot > 0
        {
            let split = dot + 1;
            return (&name[..split], &name[split..]);
        }
        return (name, "");
    }
    if let Some(dot) = name.rfind('.')
        && dot > 0
    {
        return (&name[..dot], &name[dot..]);
    }
    (name, "")
}

/// Checks whether `dest` is `src` itself or inside `src` on the real OS filesystem.
/// Only a real directory can contain anything (symlinks are copied as symlinks and never recurse).
pub fn real_path_is_inside(src: &Path, dest: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(src) else {
        return false;
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    let Ok(src_canon) = src.canonicalize() else {
        return false;
    };
    let dst_canon = match dest.canonicalize() {
        Ok(p) => p,
        Err(_) => match (dest.parent().map(Path::canonicalize), dest.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => return false,
        },
    };
    dst_canon.starts_with(&src_canon)
}

/// Checks display-path containment (used by `MemDisk` and pre-flight validation).
pub fn display_path_is_inside(src: &str, dest: &str) -> bool {
    let s = src.trim_end_matches('/');
    let d = dest.trim_end_matches('/');
    if s == d {
        return true;
    }
    if s == "/" {
        return d.starts_with('/');
    }
    d.starts_with(s) && d.as_bytes().get(s.len()) == Some(&b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_copy_names_preserve_extensions_and_dotfiles() {
        let mut taken = vec!["~/notes.txt", "~/notes copy.txt", "~/.env"];
        let c1 = unique_same_dir_copy_name("~", "notes.txt", |p| taken.contains(&p));
        assert_eq!(c1, "notes copy 2.txt");
        taken.push("~/notes copy 2.txt");
        let c2 = unique_same_dir_copy_name("~", ".env", |p| taken.contains(&p));
        assert_eq!(c2, ".env copy");
        let c3 = unique_same_dir_copy_name("~", ".config.json", |p| taken.contains(&p));
        assert_eq!(c3, ".config copy.json");
    }

    #[test]
    fn display_and_real_roundtrip() {
        let home = Path::new("/Users/tester");
        assert_eq!(real_path_with_home(home, "~"), PathBuf::from("/Users/tester"));
        assert_eq!(
            real_path_with_home(home, "~/Downloads/report.pdf"),
            PathBuf::from("/Users/tester/Downloads/report.pdf")
        );
        assert_eq!(
            display_path_with_home(home, Path::new("/Users/tester/Downloads/report.pdf")),
            "~/Downloads/report.pdf"
        );
        assert_eq!(display_path_with_home(home, Path::new("/tmp/a")), "/tmp/a");
    }
}
