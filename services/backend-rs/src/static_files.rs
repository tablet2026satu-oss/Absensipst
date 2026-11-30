use std::path::{Component, Path, PathBuf};

pub fn get_static_asset_content_type(file_path: &Path) -> Option<&'static str> {
    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    match ext.as_str() {
        "js" | "mjs" | "cjs" => Some("application/javascript; charset=utf-8"),
        "css" => Some("text/css; charset=utf-8"),
        "wasm" => Some("application/wasm"),
        "html" | "htm" => Some("text/html; charset=utf-8"),
        "json" | "map" => Some("application/json; charset=utf-8"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "ico" => Some("image/x-icon"),
        "woff2" => Some("font/woff2"),
        "woff" => Some("font/woff"),
        "wav" => Some("audio/wav"),
        "mp3" => Some("audio/mpeg"),
        _ => None,
    }
}

pub fn get_static_cache_control(rel_path: &str) -> &'static str {
    let normalized = rel_path.replace('\\', "/");
    if normalized.ends_with("/index.html") || normalized == "index.html" {
        return "no-cache, no-store, must-revalidate";
    }
    if normalized.starts_with("/assets/")
        || normalized.starts_with("assets/")
        || normalized.contains("/assets/")
    {
        return "public, max-age=31536000, immutable";
    }
    "public, max-age=3600"
}

pub fn is_non_spa_resource_path(req_path: &str) -> bool {
    let clean = req_path.split('?').next().unwrap_or(req_path);
    if clean.starts_with("/assets/")
        || clean.starts_with("/api/")
        || clean.starts_with("/data/")
        || clean.starts_with("/src/")
        || clean.starts_with("/node_modules/")
        || clean.starts_with("/@vite/")
        || clean.starts_with("/@id/")
        || clean.starts_with("/@fs/")
        || clean == "/@react-refresh"
    {
        return true;
    }

    let lower = clean.to_ascii_lowercase();
    let dot_ext = lower.rsplit('/').next().and_then(|seg| seg.rsplit_once('.')).map(|(_, ext)| ext);
    matches!(
        dot_ext,
        Some(
            "js" | "mjs"
                | "cjs"
                | "css"
                | "wasm"
                | "map"
                | "ts"
                | "tsx"
                | "jsx"
                | "json"
                | "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "svg"
                | "ico"
                | "woff"
                | "woff2"
                | "ttf"
                | "eot"
                | "wav"
                | "mp3"
                | "mp4"
                | "webm"
        )
    )
}

pub fn resolve_safe_dist_file(dist_dir: &Path, req_path: &str) -> Option<PathBuf> {
    let clean_raw = req_path.split('?').next().unwrap_or(req_path);
    let decoded = url::form_urlencoded::parse(format!("p={clean_raw}").as_bytes())
        .find(|(k, _)| k == "p")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| clean_raw.to_string());
    if decoded.contains('\0') {
        return None;
    }

    let rel = decoded.trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }

    let mut clean_rel = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => clean_rel.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    let candidate = dist_dir.join(&clean_rel);
    let canonical_dist = dist_dir.canonicalize().ok()?;
    let canonical_file = candidate.canonicalize().ok()?;
    if !canonical_file.starts_with(&canonical_dist) || !canonical_file.is_file() {
        return None;
    }
    Some(canonical_file)
}

pub fn resolve_favicon_path(dist_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        dist_dir.join("favicon.ico"),
        PathBuf::from("public/favicon.ico"),
        PathBuf::from("favicon.ico"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_static_mime_cache_and_non_spa_rules() {
        assert_eq!(
            get_static_asset_content_type(Path::new("assets/index-abc.js")),
            Some("application/javascript; charset=utf-8")
        );
        assert_eq!(
            get_static_asset_content_type(Path::new("assets/style.css")),
            Some("text/css; charset=utf-8")
        );
        assert_eq!(
            get_static_asset_content_type(Path::new("model.wasm")),
            Some("application/wasm")
        );

        assert_eq!(
            get_static_cache_control("/assets/app-123.js"),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            get_static_cache_control("index.html"),
            "no-cache, no-store, must-revalidate"
        );
        assert_eq!(get_static_cache_control("manifest.webmanifest"), "public, max-age=3600");

        assert!(is_non_spa_resource_path("/assets/missing.js"));
        assert!(is_non_spa_resource_path("/api/does-not-exist"));
        assert!(is_non_spa_resource_path("/favicon.ico"));
        assert!(!is_non_spa_resource_path("/hadir"));
        assert!(!is_non_spa_resource_path("/kiosk"));
        assert!(!is_non_spa_resource_path("/"));
    }

    #[test]
    fn test_resolve_safe_dist_file_blocks_traversal() {
        let tmp = TempDir::new().unwrap();
        let dist = tmp.path().join("dist");
        let assets = dist.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("main.js"), b"console.log(1)").unwrap();
        std::fs::write(tmp.path().join("secret.txt"), b"secret").unwrap();

        assert!(resolve_safe_dist_file(&dist, "/assets/main.js").is_some());
        assert!(resolve_safe_dist_file(&dist, "/../secret.txt").is_none());
        assert!(resolve_safe_dist_file(&dist, "/assets/../../secret.txt").is_none());
        assert!(resolve_safe_dist_file(&dist, "/").is_none());
    }
}
