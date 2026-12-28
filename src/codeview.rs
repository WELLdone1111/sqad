use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn is_link(path: &Path) -> bool {
    let Ok(m) = fs::symlink_metadata(path) else {
        return true;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.is_symlink()
    }
}

pub(crate) fn allowed(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !matches!(
        name.as_str(),
        ".git"
            | ".sqad"
            | "node_modules"
            | "target"
            | "target_v2"
            | "__pycache__"
            | ".venv"
            | "dist"
            | "build"
            | ".pytest_cache"
            | ".ruff_cache"
            | ".ssh"
            | ".aws"
            | ".npmrc"
            | ".netrc"
            | "id_rsa"
            | "id_ed25519"
            | "credentials.json"
    ) && !name.starts_with(".env")
        && !name.ends_with(".pem")
        && !name.ends_with(".key")
        && !name.ends_with(".pfx")
        && !name.ends_with(".p12")
}

pub fn resolve(root: &Path, raw: &str, directory: bool) -> Result<PathBuf, String> {
    let clean = raw.trim().replace('\\', "/");
    let base = root.canonicalize().map_err(|e| e.to_string())?;
    let mut path = base.clone();
    for part in clean.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.contains(':')
            || part.ends_with([' ', '.'])
            || part.chars().any(char::is_control)
            || !allowed(part)
        {
            return Err("invalid or excluded path".into());
        }
        path.push(part);
        if is_link(&path) {
            return Err("missing file or link".into());
        }
    }
    let full = path.canonicalize().map_err(|_| "file not found")?;
    if !full.starts_with(&base)
        || full
            .strip_prefix(&base)
            .unwrap()
            .iter()
            .any(|s| !allowed(&s.to_string_lossy()))
        || if directory {
            !full.is_dir()
        } else {
            !full.is_file()
        }
    {
        return Err("outside project or wrong file type".into());
    }
    Ok(full)
}

use crate::json::Json;

/// Lists project files (excluding build/git/heavy dirs) + git modified status for the 4: Code & Diff view.
pub fn list_project_files(project_dir: &Path) -> Json {
    let mut modified = Vec::new();
    if let Ok(out) = Command::new("git")
        .args(["status", "--short", "-z", "--no-renames", "--", "."])
        .current_dir(project_dir)
        .output()
    {
        if out.status.success() {
            for line in out.stdout.split(|b| *b == 0).filter(|s| s.len() > 3) {
                modified.push((
                    String::from_utf8_lossy(&line[3..]).to_string(),
                    String::from_utf8_lossy(&line[..2]).trim().to_string(),
                ));
            }
        }
    }

    let mut files = Vec::new();
    collect_files(project_dir, project_dir, 0, &mut files, 400);
    files.sort();

    let items: Vec<Json> = files
        .into_iter()
        .map(|rel| {
            let git_st = modified
                .iter()
                .find(|(p, _)| p == &rel)
                .map(|(_, s)| s.clone())
                .unwrap_or_default();
            Json::obj(vec![("path", Json::str(rel)), ("git", Json::str(git_st))])
        })
        .collect();

    Json::obj(vec![("files", Json::Arr(items))])
}

fn collect_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>, limit: usize) {
    if depth > 4 || out.len() >= limit {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for e in entries {
        if out.len() >= limit {
            break;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if !allowed(&name) || is_link(&e.path()) {
            continue;
        }
        let path = e.path();
        if path.is_dir() {
            collect_files(root, &path, depth + 1, out, limit);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Safely reads a text file inside project_dir (guards against path traversal & huge binaries).
pub fn read_project_file(project_dir: &Path, rel_path: &str) -> Result<Json, String> {
    let clean = rel_path.trim().replace('\\', "/");
    let canon_file = resolve(project_dir, &clean, false)?;
    let file = fs::File::open(canon_file).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let max_bytes = 256 * 1024;
    let mut raw = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
    let truncated = raw.len() > max_bytes as usize;
    raw.truncate(max_bytes as usize);
    let slice = raw.as_slice();
    let is_binary = slice.iter().take(1024).any(|&b| b == 0);
    let content = if is_binary {
        format!("[Binary file: {} bytes]", meta.len())
    } else {
        String::from_utf8_lossy(slice).to_string()
    };

    Ok(Json::obj(vec![
        ("path", Json::str(clean)),
        ("size", Json::u64(meta.len())),
        ("truncated", Json::Bool(truncated)),
        ("binary", Json::Bool(is_binary)),
        ("content", Json::str(content)),
    ]))
}

/// Returns live `git diff` for a specific file or whole repo.
pub fn read_git_diff(project_dir: &Path, rel_path: Option<&str>) -> Result<Json, String> {
    let mut cmd = Command::new("git");
    cmd.args([
        "--literal-pathspecs",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--relative",
        "--",
    ]);
    if let Some(p) = rel_path.filter(|s| !s.trim().is_empty()) {
        resolve(project_dir, p, false)?;
        cmd.arg(p.trim());
    } else {
        // Limit aggregate diffs to the same visible files as the tree.
        let mut files = Vec::new();
        collect_files(project_dir, project_dir, 0, &mut files, 400);
        if files.is_empty() {
            return Ok(Json::obj(vec![("diff", Json::str(""))]));
        }
        cmd.args(files);
    }
    let mut child = cmd
        .current_dir(project_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(200001)
        .read_to_end(&mut raw);
    let truncated = raw.len() > 200000;
    if truncated || read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    read.map_err(|e| e.to_string())?;
    if !truncated && !status.success() {
        return Err("git diff failed".into());
    }
    let mut text = String::from_utf8_lossy(&raw).into_owned();
    if truncated {
        text.truncate(text.floor_char_boundary(200000));
        text.push_str("\n[diff truncated at 200KB]");
    }
    Ok(Json::obj(vec![
        ("path", Json::str(rel_path.unwrap_or(""))),
        ("diff", Json::str(text)),
        ("truncated", Json::Bool(truncated)),
    ]))
}

/// Lightweight URL query value decoder for `?path=...`.
pub fn query_param(raw_path: &str, key: &str) -> Option<String> {
    let query = raw_path.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Validates a new project directory for hot-switching without restarting sqad.
#[allow(dead_code)]
pub fn is_valid_dir(p: &str) -> Option<PathBuf> {
    let pb = PathBuf::from(p.trim());
    if pb.exists() && pb.is_dir() {
        Some(pb)
    } else {
        None
    }
}
