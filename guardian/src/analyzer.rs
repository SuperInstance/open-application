use anyhow::{Context, Result};
use object::{Object, ObjectSection, ObjectSymbol};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Complete analysis of a binary or app bundle.
#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct BinaryAnalysis {
    pub total_size: u64,
    pub sections: Vec<SectionInfo>,
    pub features: Vec<FeatureSize>,
    pub top_symbols: Vec<SymbolInfo>,
    pub debug_info_size: u64,
    pub webview_bundle_size: u64,
    pub native_lib_size: u64,
    pub assets: Vec<AssetInfo>,
    pub analyzed_at: String,
    pub binary_format: String,
    pub architecture: String,
    pub tauri_meta: Option<TauriMeta>,
    /// Size and symbol count per crate, from all symbols.
    #[serde(skip)]
    pub crate_sizes: std::collections::BTreeMap<String, (u64, usize)>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TauriMeta {
    pub app_name: String,
    /// Version of the `tauri` crate in `Cargo.lock`, if exactly one is locked.
    pub tauri_version: Option<String>,
    /// The app's own version, from `tauri.conf.json`.
    pub app_version: Option<String>,
    pub plugins: Vec<String>,
    pub bundle_identifier: Option<String>,
    pub window_count: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SectionInfo {
    pub name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct FeatureSize {
    pub name: String,
    pub size_bytes: u64,
    pub symbol_count: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SymbolInfo {
    pub name: String,
    pub size_bytes: u64,
    pub section: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AssetInfo {
    pub path: String,
    pub size_bytes: u64,
    pub category: AssetCategory,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AssetCategory {
    Icon,
    Image,
    Font,
    Javascript,
    Css,
    Html,
    Wasm,
    Other,
}

/// Analyze a binary or bundle directory.
pub fn analyze(
    target: &Path,
    cargo_toml_path: Option<&Path>,
    assets_dir: Option<&Path>,
) -> Result<BinaryAnalysis> {
    let mut analysis = BinaryAnalysis {
        analyzed_at: chrono::Utc::now().to_rfc3339(),
        ..Default::default()
    };

    if target.is_dir() {
        analyze_bundle(target, &mut analysis);
    } else if target.is_file() {
        analyze_binary_native(target, &mut analysis)
            .context("Failed to analyze binary with native parser")?;
    } else {
        anyhow::bail!("Target {} does not exist", target.display());
    }

    if let Some(dir) = assets_dir {
        anyhow::ensure!(dir.is_dir(), "{} is not a directory", dir.display());
        analyze_assets(dir, &mut analysis);
    } else if target.is_dir() {
        for candidate in &["src-tauri", "dist", "public", "assets", "resources"] {
            let candidate_path = target.join(candidate);
            if candidate_path.is_dir() {
                analyze_assets(&candidate_path, &mut analysis);
            }
        }
    }

    if let Some(ct) = cargo_toml_path {
        estimate_features_from_cargo(ct, &mut analysis)?;
    }

    Ok(analysis)
}

fn analyze_bundle(dir: &Path, analysis: &mut BinaryAnalysis) {
    let mut total = 0u64;
    let mut webview_total = 0u64;
    let mut native_total = 0u64;

    for entry in walkdir(dir) {
        let path = Path::new(&entry);
        if !path.is_file() {
            continue;
        }
        let size = path.metadata().map(|m| m.len()).unwrap_or(0);
        total += size;

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        match ext.as_str() {
            "html" | "js" | "css" | "woff" | "woff2" | "ttf" | "eot" | "svg" => {
                webview_total += size;
            }
            "so" | "dylib" | "dll" | "a" | "lib" => {
                native_total += size;
            }
            _ => {}
        }
    }

    analysis.total_size = total;
    analysis.webview_bundle_size = webview_total;
    analysis.native_lib_size = native_total;
}

/// Analyze a binary using the `object` crate (cross-platform, no external tools).
fn analyze_binary_native(path: &Path, analysis: &mut BinaryAnalysis) -> Result<()> {
    let data = std::fs::read(path)
        .with_context(|| format!("Failed to read binary {}", path.display()))?;
    analysis.total_size = data.len() as u64;

    // Try to detect format
    if object::read::pe::PeFile64::parse(&*data).is_ok() {
        analysis.binary_format = "pe".to_string();
    } else if object::read::elf::ElfFile64::<object::Endianness>::parse(&*data).is_ok() {
        analysis.binary_format = "elf".to_string();
    } else if object::read::macho::MachOFile64::<object::Endianness>::parse(&*data).is_ok() {
        analysis.binary_format = "macho".to_string();
    } else {
        analysis.binary_format = "unknown".to_string();
    }

    parse_object_sections(&data, analysis);
    Ok(())
}

fn parse_object_sections(data: &[u8], analysis: &mut BinaryAnalysis) {
    if let Ok(obj_file) = object::read::File::parse(data) {
        analysis.architecture = format!("{:?}", obj_file.architecture());

        analysis.debug_info_size = 0;
        for section in obj_file.sections() {
            let name = section.name().unwrap_or("<<unknown>>").to_string();
            let size = section.size();

            if size > 0 {
                analysis.sections.push(SectionInfo {
                    name: name.clone(),
                    size_bytes: size,
                });

                if name.starts_with(".debug_")
                    || name.starts_with("__debug_")
                    || name == ".zdebug_"
                {
                    analysis.debug_info_size += size;
                }
            }
        }

        let mut symbols: Vec<SymbolInfo> = Vec::new();
        for symbol in obj_file.symbols() {
            let size = symbol.size();
            if size == 0 {
                continue;
            }
            let name = symbol.name().unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            let section_idx = symbol.section_index();
            let section_name = section_idx
                .and_then(|idx| obj_file.section_by_index(idx).ok())
                .and_then(|s| s.name().ok())
                .unwrap_or("")
                .to_string();

            symbols.push(SymbolInfo {
                name,
                size_bytes: size,
                section: section_name,
            });
        }

        // Every symbol counts towards its crate, not only the largest.
        for s in &symbols {
            if let Some(name) = crate_of(&s.name) {
                let total = analysis.crate_sizes.entry(name.to_string()).or_default();
                total.0 += s.size_bytes;
                total.1 += 1;
            }
        }

        symbols.sort_by_key(|b| std::cmp::Reverse(b.size_bytes));
        symbols.truncate(50);
        analysis.top_symbols = symbols;
    }
}

fn analyze_assets(dir: &Path, analysis: &mut BinaryAnalysis) {
    for entry in walkdir(dir) {
        let path = Path::new(&entry);
        if !path.is_file() {
            continue;
        }
        let size = path.metadata().map(|m| m.len()).unwrap_or(0);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let category = match ext.as_str() {
            "png" | "ico" | "icns" => AssetCategory::Icon,
            "jpg" | "jpeg" | "gif" | "webp" | "bmp" => AssetCategory::Image,
            "woff" | "woff2" | "ttf" | "eot" | "otf" => AssetCategory::Font,
            "js" | "mjs" | "cjs" => AssetCategory::Javascript,
            "css" => AssetCategory::Css,
            "html" | "htm" => AssetCategory::Html,
            "wasm" => AssetCategory::Wasm,
            _ => AssetCategory::Other,
        };

        analysis.assets.push(AssetInfo {
            path: path.to_string_lossy().to_string(),
            size_bytes: size,
            category,
        });
    }
}

fn estimate_features_from_cargo(path: &Path, analysis: &mut BinaryAnalysis) -> Result<()> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let doc = content
        .parse::<toml::Table>()
        .with_context(|| format!("Failed to parse {}", path.display()))?;
    let deps = doc
        .get("dependencies")
        .and_then(|d| d.as_table())
        .or_else(|| {
            doc.get("workspace")
                .and_then(|w| w.get("dependencies"))
                .and_then(|d| d.as_table())
        });

    for name in deps.into_iter().flat_map(|d| d.keys()) {
        if let Some(&(size_bytes, symbol_count)) = analysis.crate_sizes.get(&name.replace('-', "_")) {
            analysis.features.push(FeatureSize {
                name: name.clone(),
                size_bytes,
                symbol_count,
            });
        }
    }
    Ok(())
}

/// The crate that defines a mangled Rust symbol (v0 or legacy), if it can be told.
fn crate_of(symbol: &str) -> Option<&str> {
    // Mach-O puts one more underscore in front.
    let symbol = symbol.strip_prefix('_').filter(|s| s.starts_with('_')).unwrap_or(symbol);
    if let Some(rest) = symbol.strip_prefix("_ZN") {
        let first = ident(rest)?;
        // `_$LT$serde..de..Value$u20$as..`: an impl, named after its type.
        return match first.strip_prefix("_$LT$") {
            Some(path) => path.split_once("..").map(|(krate, _)| krate),
            None => Some(first),
        };
    }
    let mut rest = symbol.strip_prefix("_R")?;
    loop {
        let tag = *rest.as_bytes().first()?;
        rest = rest.get(1..)?;
        match tag {
            // nested path: a namespace letter follows
            b'N' => rest = rest.get(1..)?,
            // generic arguments, trait definition, or a basic type before it
            b'I' | b'Y' | b'a'..=b'f' | b'h'..=b'j' | b'l'..=b'p' | b't' | b'u' | b'v'
            | b'x'..=b'z' => {}
            // impl: skip its disambiguator
            b'M' | b'X' => rest = skip_disambiguator(rest)?,
            b'C' => {
                // v0 puts `_` before a name that starts with a digit or `_`.
                let name = skip_disambiguator(rest)?;
                let digits = name.find(|c: char| !c.is_ascii_digit())?;
                return match name[digits..].strip_prefix('_') {
                    Some(tail) => tail.get(..name[..digits].parse().ok()?),
                    None => ident(name),
                };
            }
            _ => return None,
        }
    }
}

fn skip_disambiguator(s: &str) -> Option<&str> {
    match s.strip_prefix('s') {
        Some(after) => after.split_once('_').map(|(_, rest)| rest),
        None => Some(s),
    }
}

/// A length-prefixed identifier.
fn ident(s: &str) -> Option<&str> {
    let digits = s.find(|c: char| !c.is_ascii_digit())?;
    let len: usize = s[..digits].parse().ok()?;
    let rest = &s[digits..];
    rest.get(..len)
}

/// Every file under `root`, each real file or directory once however many
/// links lead to it, so links are not counted twice and link loops end.
fn walkdir(root: &Path) -> Vec<std::path::PathBuf> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    seen.extend(std::fs::canonicalize(root));
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        // Real entries before links, so a file keeps its own name.
        paths.sort_by_key(|p| (p.is_symlink(), p.clone()));
        for path in paths {
            if !seen.insert(std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                result.push(path);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn analyze_nonexistent_path_returns_error() {
        let result = analyze(Path::new("/nonexistent/path"), None, None);
        assert!(result.is_err());
    }

    #[test]
    fn analyze_empty_directory() {
        let dir = tempfile::tempdir().unwrap();
        let analysis = analyze(dir.path(), None, None).unwrap();
        assert_eq!(analysis.total_size, 0);
    }

    #[test]
    fn analyze_directory_with_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("app.js"), "console.log('hello')").unwrap();
        fs::write(dir.path().join("style.css"), "body { margin: 0; }").unwrap();
        let analysis = analyze(dir.path(), None, None).unwrap();
        assert!(analysis.total_size > 0);
        assert!(analysis.webview_bundle_size > 0);
    }

    #[test]
    fn asset_categorization() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("icon.png"), vec![0u8; 1024]).unwrap();
        fs::write(dir.path().join("app.wasm"), vec![0u8; 2048]).unwrap();
        let analysis = analyze(dir.path(), None, Some(dir.path())).unwrap();
        assert!(analysis
            .assets
            .iter()
            .any(|a| matches!(a.category, AssetCategory::Icon)));
        assert!(analysis
            .assets
            .iter()
            .any(|a| matches!(a.category, AssetCategory::Wasm)));
    }

    
    #[test]
    fn analyze_self_binary() {
        let self_path = std::env::current_exe().unwrap();
        let analysis = analyze(&self_path, None, None).unwrap();
        assert!(analysis.total_size > 0);
        #[cfg(target_os = "linux")]
        assert_eq!(analysis.binary_format, "elf");
        assert!(!analysis.sections.is_empty());
    }
}

#[cfg(test)]
mod crate_of_tests {
    use super::crate_of;

    #[test]
    fn reads_the_defining_crate() {
        for (symbol, want) in [
            ("_RNvNtCs1234_7mycrate5inner4work", Some("mycrate")),
            ("__RNCNvCs9_5serde4main0B3_", Some("serde")),
            ("_RINvNtC3std3ptr13drop_in_placeNtC5serde5ValueE", Some("std")),
            ("_RNvMs_NtCsa_4toml2deNtB4_5Error3new", Some("toml")),
            ("_ZN7mycrate5inner4work17h0123456789abcdefE", Some("mycrate")),
            ("_ZN46_$LT$serde..Value$u20$as$u20$core..Clone$GT$5clone17hE", Some("serde")),
            ("main", None),
            ("_R", None),
            ("_RNvCs_99x", None),
            ("_ZN99999999999999999999999x", None),
            ("_RC\u{e9}", None),
        ] {
            assert_eq!(crate_of(symbol), want, "{symbol}");
        }
    }
}

#[cfg(all(test, unix))]
mod walk_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn linked_entries_are_counted_once_and_loops_end() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("a.js"), [0u8; 1000]).unwrap();
        symlink(&real, dir.path().join("alias")).unwrap();
        symlink(real.join("a.js"), dir.path().join("b.js")).unwrap();
        symlink(dir.path(), real.join("loop")).unwrap();
        assert_eq!(walkdir(dir.path()).len(), 1);
    }
}
