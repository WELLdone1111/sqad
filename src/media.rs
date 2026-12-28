//! Chat images stay out of state.json and the event stream.
use crate::codeview::{is_link, resolve};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX: usize = 1_400_000;
fn decode(input: &str) -> Option<Vec<u8>> {
    if input.is_empty() || input.len() > MAX.div_ceil(3) * 4 || !input.len().is_multiple_of(4) {
        return None;
    }
    let data = input.trim_end_matches('=');
    if input.len() - data.len() > 2 {
        return None;
    }
    let mut buf = Vec::with_capacity(input.len() / 4 * 3);
    let (mut bits, mut n) = (0u16, 0);
    for c in data.bytes() {
        let x = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | x as u16;
        n += 6;
        if n >= 8 {
            n -= 8;
            buf.push((bits >> n) as u8)
        }
    }
    (bits & ((1 << n) - 1) == 0 && buf.len() <= MAX).then_some(buf)
}

fn png(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        && data.len() >= 57
        && data.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
        && data[16..24]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|v| (1..=4096).contains(&u32::from_be_bytes(*v)))
}

fn screen_dir(storage: &Path) -> Result<PathBuf, String> {
    if is_link(storage) {
        return Err("Unsafe storage".into());
    }
    let dir = storage.join("screens");
    if !dir.exists() {
        fs::create_dir(&dir).map_err(|e| e.to_string())?;
    }
    if is_link(&dir) || !dir.is_dir() {
        return Err("Unsafe screenshot folder".into());
    }
    Ok(dir)
}
pub fn save(storage: &Path, id: u64, input: &str) -> Result<PathBuf, String> {
    let data = decode(input)
        .filter(|b| png(b))
        .ok_or("Expected a PNG up to 1.4 MB and 4096 px per side")?;
    let dir = screen_dir(storage)?;
    let path = dir.join(format!("{id}.png"));
    let mut file =
        fs::File::create_new(&path).map_err(|e| format!("Cannot save screenshot: {e}"))?;
    if let Err(e) = file.write_all(&data) {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(e.to_string());
    }
    Ok(path)
}
pub fn read(root: &Path, path: &str, id: Option<u64>) -> Option<(&'static str, Vec<u8>)> {
    let file = match id {
        Some(id) => resolve(&screen_dir(root).ok()?, &format!("{id}.png"), false).ok()?,
        None => resolve(root, path, false).ok()?,
    };
    let mut bytes = Vec::new();
    fs::File::open(&file)
        .ok()?
        .take(8_000_001)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 8_000_000 {
        return None;
    }
    let mime = match file.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" if png(&bytes) => "image/png",
        "jpg" | "jpeg" if bytes.starts_with(b"\xff\xd8\xff") => "image/jpeg",
        "webp" if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") => "image/webp",
        _ => return None,
    };
    Some((mime, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn images_are_bounded_and_never_overwritten() {
        let dir = std::env::temp_dir().join(format!(
            "sqad-screens-{}-{}",
            std::process::id(),
            crate::store::now_unix()
        ));
        fs::create_dir(&dir).unwrap();
        let valid="iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        save(&dir, 1, valid).unwrap();
        assert!(save(&dir, 1, valid).is_err());
        assert!(read(&dir, "", Some(1)).is_some());
        assert!(read(&dir, "../screens/1.png", None).is_none());
        for input in ["AA==", "AA??", "aGVsbG8=", "AAAA===", &"A".repeat(MAX * 2)] {
            assert!(save(&dir, 2, input).is_err())
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
