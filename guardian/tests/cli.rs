use std::path::Path;
use std::process::{Command, Output};

fn guardian(dir: &Path, args: &[&str]) -> Output {
  Command::new(env!("CARGO_BIN_EXE_guardian"))
    .current_dir(dir)
    .args(args)
    .output()
    .unwrap()
}

fn text(o: &Output) -> String {
  String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
}

/// A real binary whose symbols belong to the crate `mycrate`.
fn project(mangling: &str) -> tempfile::TempDir {
  let dir = tempfile::tempdir().unwrap();
  let p = dir.path();
  std::fs::write(
    p.join("main.rs"),
    "mod inner { #[inline(never)] pub fn work(n: u64) -> u64 { (0..n).map(|i| i * i).sum() } }\n\
         fn main() { println!(\"{}\", inner::work(std::hint::black_box(9))); }\n",
  )
  .unwrap();
  let mut rustc = Command::new("rustc");
  // Legacy mangling is the default and the flag for it is unstable.
  if mangling == "v0" {
    rustc.args(["-C", "symbol-mangling-version=v0"]);
  }
  let ok = rustc
    .current_dir(p)
    .args(["--crate-name", "mycrate", "-o", "app", "main.rs"])
    .status()
    .unwrap();
  assert!(ok.success());
  std::fs::write(
    p.join("Cargo.toml"),
    "[dependencies]\nmycrate = \"1\"\nneverused = \"1\"\n",
  )
  .unwrap();
  std::fs::write(
    p.join("budget.toml"),
    "max_total_bytes = 999999999\nmax_per_feature_bytes = 1\nmax_webview_bundle_bytes = 9\n\
         max_native_lib_bytes = 9\nmax_debug_info_ratio = 1.0\n",
  )
  .unwrap();
  dir
}

#[test]
fn per_feature_budget_fires_on_mangled_rust_symbols() {
  for mangling in ["v0", "legacy"] {
    let dir = project(mangling);
    let o = guardian(
      dir.path(),
      &[
        "check",
        "app",
        "--budget",
        "budget.toml",
        "--cargo-toml",
        "Cargo.toml",
      ],
    );
    assert!(
      !o.status.success() && text(&o).contains("feature:mycrate"),
      "{mangling}: {}",
      text(&o)
    );
  }
}

#[test]
fn report_names_dependencies_without_symbols() {
  let dir = project("v0");
  let o = guardian(
    dir.path(),
    &["analyze", "app", "--cargo-toml", "Cargo.toml"],
  );
  assert!(text(&o).contains("neverused"), "{}", text(&o));
}

#[test]
fn tauri_version_is_the_framework_version() {
  let dir = project("v0");
  let p = dir.path();
  std::fs::write(
    p.join("Cargo.lock"),
    "[[package]]\nname = \"tauri\"\nversion = \"2.1.0\"\n",
  )
  .unwrap();
  std::fs::write(
    p.join("tauri.conf.json"),
    r#"{"productName":"A","version":"9.9.9"}"#,
  )
  .unwrap();
  let o = guardian(
    p,
    &[
      "analyze",
      "app",
      "--cargo-toml",
      "Cargo.toml",
      "--tauri-conf",
      "tauri.conf.json",
      "--json",
    ],
  );
  let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
  assert_eq!(v["tauri_meta"]["tauri_version"], "2.1.0");
  assert_eq!(v["tauri_meta"]["app_version"], "9.9.9");
}

#[test]
fn a_file_that_cannot_be_read_is_an_error() {
  let dir = project("v0");
  for args in [
    ["analyze", "app", "--cargo-toml", "missing.toml"],
    ["analyze", "app", "--tauri-conf", "missing.json"],
    ["analyze", "app", "--assets-dir", "missing"],
  ] {
    assert!(!guardian(dir.path(), &args).status.success(), "{args:?}");
  }
}

#[test]
fn init_does_not_overwrite_a_budget() {
  let dir = tempfile::tempdir().unwrap();
  std::fs::write(dir.path().join("b.toml"), "mine").unwrap();
  assert!(!guardian(dir.path(), &["init", "b.toml"]).status.success());
  assert_eq!(
    std::fs::read_to_string(dir.path().join("b.toml")).unwrap(),
    "mine"
  );
}
