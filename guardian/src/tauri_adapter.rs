use anyhow::{Context, Result};
use std::path::Path;

use crate::analyzer::{BinaryAnalysis, TauriMeta};

/// Enrich analysis with Tauri-specific metadata from tauri.conf.json.
pub fn enrich(
    tauri_conf_path: &Path,
    cargo_toml: Option<&Path>,
    analysis: &mut BinaryAnalysis,
) -> Result<()> {
    let content = std::fs::read_to_string(tauri_conf_path)
        .with_context(|| format!("Failed to read {}", tauri_conf_path.display()))?;
    let conf: serde_json::Value = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse {}", tauri_conf_path.display()))?;

    let app_name = conf["productName"]
        .as_str()
        .unwrap_or("unknown")
        .to_string();

    let app_version = conf["version"].as_str().map(|s| s.to_string());
    let tauri_version = cargo_toml.and_then(locked_tauri_version);

    let bundle_id = conf["identifier"].as_str().map(|s| s.to_string());

    // Extract plugin list from plugins field
    let plugins: Vec<String> = conf
        .get("plugins")
        .and_then(|p| p.as_object())
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default();

    // Count windows
    let window_count = conf
        .get("app")
        .and_then(|a| a.get("windows"))
        .and_then(|w| w.as_array())
        .map(|w| w.len())
        .unwrap_or(0);

    analysis.tauri_meta = Some(TauriMeta {
        app_name,
        tauri_version,
        app_version,
        plugins,
        bundle_identifier: bundle_id,
        window_count,
    });
    Ok(())
}

/// The `tauri` version in the nearest `Cargo.lock`, if exactly one is locked.
fn locked_tauri_version(cargo_toml: &Path) -> Option<String> {
    let start = std::path::absolute(cargo_toml).ok()?;
    let lock = start
        .ancestors()
        .skip(1)
        .find_map(|d| std::fs::read_to_string(d.join("Cargo.lock")).ok())?;
    let doc = lock.parse::<toml::Table>().ok()?;
    let mut versions = doc.get("package")?.as_array()?.iter().filter_map(|p| {
        (p.get("name")?.as_str()? == "tauri").then(|| p.get("version")?.as_str())?
    });
    let first = versions.next()?;
    versions.next().is_none().then(|| first.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::BinaryAnalysis;
    use std::fs;

    #[test]
    fn enrich_parses_tauri_conf() {
        let dir = tempfile::tempdir().unwrap();
        let conf_path = dir.path().join("tauri.conf.json");
        fs::write(
            &conf_path,
            r#"{
                "productName": "TestApp",
                "version": "2.0.0",
                "identifier": "com.test.app",
                "plugins": {
                    "sql": {},
                    "fs": {}
                },
                "app": {
                    "windows": [
                        {"title": "main"},
                        {"title": "about"}
                    ]
                }
            }"#,
        )
        .unwrap();

        let mut analysis = BinaryAnalysis::default();
        enrich(&conf_path, None, &mut analysis).unwrap();

        let meta = analysis.tauri_meta.unwrap();
        assert_eq!(meta.app_name, "TestApp");
        assert_eq!(meta.app_version.as_deref(), Some("2.0.0"));
        assert_eq!(meta.tauri_version, None);
        assert_eq!(meta.window_count, 2);
        assert!(meta.plugins.contains(&"sql".to_string()));
        assert!(meta.plugins.contains(&"fs".to_string()));
    }

    #[test]
    fn enrich_handles_missing_file() {
        let mut analysis = BinaryAnalysis::default();
        assert!(enrich(Path::new("/nonexistent/tauri.conf.json"), None, &mut analysis).is_err());
        assert!(analysis.tauri_meta.is_none());
    }
}
