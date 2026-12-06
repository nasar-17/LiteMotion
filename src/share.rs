//! Alight Motion **share link** support: a share URL maps to a ZIP package on
//! Firebase Storage. Download it and unpack the scene XML plus its media so the
//! existing preset loader can render it.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

const CACHE_VERSION: &str = "v1";
const FIREBASE: &str = "https://firebasestorage.googleapis.com/v0/b/alight-creative.appspot.com/o/";

pub fn is_share_url(url: &str) -> bool {
    url.contains("alight.link")
        || url.contains("alight.to")
        || (url.contains("alightcreative.com") && url.contains("/am/share/"))
}

/// Download a share package and extract it. Returns the path of the scene XML.
pub fn fetch(url: &str) -> Result<PathBuf, String> {
    let mut link = url.trim().to_string();
    if !link.starts_with("http://") && !link.starts_with("https://") {
        link = format!("https://{link}");
    }

    // Short links (alight.link/...) redirect to the real share URL; follow them.
    let (user, package) = match parse(&link) {
        Some(parts) => parts,
        None => {
            let effective = resolve_redirect(&link)?;
            parse(&effective).ok_or("link bukan link share Alight Motion (butuh /am/share/u/…/p/…)")?
        }
    };

    let dir = std::env::temp_dir()
        .join("litemotion")
        .join(CACHE_VERSION)
        .join(&package);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cache: {e}"))?;

    let zip_path = dir.join("package.zip");
    let needs_zip = !zip_path.is_file() || std::fs::metadata(&zip_path).map(|m| m.len() == 0).unwrap_or(true);
    if needs_zip {
        let object = format!("share/u/{user}/p/{package}/projectfiles.zip");
        let download = format!(
            "{FIREBASE}{}?alt=media",
            object.replace('/', "%2F")
        );
        download_url(&download, &zip_path)?;
    }

    let scene = dir.join("scene.xml");
    if !scene.is_file() {
        unpack(&zip_path, &dir)?;
    }
    Ok(scene)
}

/// Extract `<user, package>` from a share URL.
fn parse(url: &str) -> Option<(String, String)> {
    let rest = url.split("/share/").nth(1)?;
    let rest = rest.trim_start_matches("u/");
    let mut parts = rest.splitn(2, "/p/");
    let user = parts.next()?.trim_matches('/');
    let package = parts.next()?.split(['?', '#', '/']).next()?;
    if user.is_empty() || package.is_empty() {
        return None;
    }
    Some((user.to_string(), package.to_string()))
}

fn resolve_redirect(url: &str) -> Result<String, String> {
    let tmp = std::env::temp_dir().join("litemotion_redirect.html");
    let out = Command::new("curl")
        .args(["-sL", "--max-time", "45", "-A", "Mozilla/5.0", "-o"])
        .arg(&tmp)
        .args(["-w", "%{url_effective}"])
        .arg(url)
        .output()
        .map_err(|e| format!("curl tidak tersedia: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn download_url(url: &str, out: &Path) -> Result<(), String> {
    let res = Command::new("curl")
        .args([
            "-sL",
            "--max-time",
            "180",
            "--retry",
            "2",
            "-A",
            "AlightMotion/6.2.53 (iOS; gzip)",
            "-o",
        ])
        .arg(out)
        .arg(url)
        .output()
        .map_err(|e| format!("curl tidak tersedia: {e}"))?;
    if !res.status.success() {
        return Err(format!("unduh paket gagal ({})", res.status));
    }
    let mut head = [0u8; 4];
    let mut f = std::fs::File::open(out).map_err(|e| format!("baca paket: {e}"))?;
    let n = f.read(&mut head).map_err(|e| e.to_string())?;
    if n < 2 || &head[..2] != b"PK" {
        return Err("paket share bukan ZIP (link kedaluwarsa?)".into());
    }
    Ok(())
}

fn unpack(zip_path: &Path, dir: &Path) -> Result<(), String> {
    let file = std::fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("zip: {e}"))?;

    // The scene is the largest XML entry.
    let mut xml: Option<(usize, u64)> = None;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| e.to_string())?;
        if entry.name().to_ascii_lowercase().ends_with(".xml") {
            if xml.map(|(_, best)| entry.size() > best).unwrap_or(true) {
                xml = Some((i, entry.size()));
            }
        }
    }
    let (index, _) = xml.ok_or("paket tidak berisi file .xml")?;
    let mut scene = Vec::new();
    zip.by_index(index)
        .map_err(|e| e.to_string())?
        .read_to_end(&mut scene)
        .map_err(|e| e.to_string())?;
    std::fs::write(dir.join("scene.xml"), scene).map_err(|e| e.to_string())?;

    // Media is referenced by base filename, so unpack it flat next to the scene.
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/");
        let base = name.rsplit('/').next().unwrap_or("");
        if base.is_empty() || !is_media(base) {
            continue;
        }
        let dest = dir.join(base);
        if dest.is_file() {
            continue;
        }
        let mut out = Vec::new();
        entry.read_to_end(&mut out).map_err(|e| e.to_string())?;
        std::fs::write(&dest, out).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn is_media(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "mp4" | "mov" | "m4v" | "webm"
            | "mp3" | "m4a" | "wav" | "aac" | "ogg"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_share_links() {
        let (u, p) = parse(
            "https://alightcreative.com/am/share/u/abc_DEF-1/p/Pkg-123?x=1",
        )
        .expect("parse");
        assert_eq!(u, "abc_DEF-1");
        assert_eq!(p, "Pkg-123");
        assert!(parse("https://alightcreative.com/am/share/u/x").is_none());
        assert!(is_share_url("https://alight.link/abc"));
        assert!(!is_share_url("https://example.com/preset.xml"));
    }
}
