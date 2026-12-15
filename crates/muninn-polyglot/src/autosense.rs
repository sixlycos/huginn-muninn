#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use muninn_protocol::{canon_path, PolyglotScanReport, SubProjectZone};
use serde_json::Value;

use crate::languages::{detect_extended_language, BuiltinLang};

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".wrangler",
    ".cloudflare",
    ".vercel",
    ".netlify",
    ".output",
    ".cache",
    ".pytest_cache",
    ".venv",
    "venv",
    "vendor",
    "__pycache__",
    ".cm",
    ".muninn",
    ".raven",
    ".orca",
];

/// Auto-sense every sub-project manifest & language across a polyglot repository.
pub fn scan_workspace_topology(ws_root: &Path) -> PolyglotScanReport {
    let mut zones = Vec::new();
    let mut builtin_set = BTreeSet::new();
    let mut extended_set = BTreeSet::new();
    let mut dir_budget = 2500usize;
    let mut file_budget = 8000usize;

    walk_topology(
        ws_root,
        ws_root,
        0,
        &mut dir_budget,
        &mut file_budget,
        &mut zones,
        &mut builtin_set,
        &mut extended_set,
    );

    // Sort zones deepest-first so `zone_for_file` matches the most specific sub-package
    zones.sort_by_key(|zone| std::cmp::Reverse(zone.rel_root.len()));

    PolyglotScanReport {
        workspace_root: canon_path(ws_root),
        zones,
        builtin_languages_found: builtin_set.into_iter().collect(),
        extended_languages_found: extended_set.into_iter().collect(),
    }
}

pub fn find_zone_for_rel_path<'a>(
    report: &'a PolyglotScanReport,
    rel_path: &str,
) -> Option<&'a SubProjectZone> {
    let norm = rel_path.replace('\\', "/");
    report.zones.iter().find(|z| {
        z.rel_root.is_empty()
            || z.rel_root == "."
            || norm == z.rel_root
            || norm.starts_with(&format!("{}/", z.rel_root))
    })
}

#[allow(clippy::too_many_arguments)]
fn walk_topology(
    base: &Path,
    cur: &Path,
    depth: usize,
    dir_budget: &mut usize,
    file_budget: &mut usize,
    zones: &mut Vec<SubProjectZone>,
    builtin: &mut BTreeSet<String>,
    extended: &mut BTreeSet<String>,
) {
    if *dir_budget == 0 || depth > 5 || !cur.exists() {
        return;
    }
    *dir_budget = dir_budget.saturating_sub(1);
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };

    let rel_root = cur
        .strip_prefix(base)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();

    detect_manifests_in_dir(cur, &rel_root, zones);

    for entry in rd.flatten() {
        let name = entry.file_name();
        let ns = name.to_string_lossy();
        if IGNORED_DIRS.contains(&ns.as_ref()) {
            continue;
        }
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if *dir_budget > 0 {
                walk_topology(
                    base,
                    &p,
                    depth + 1,
                    dir_budget,
                    file_budget,
                    zones,
                    builtin,
                    extended,
                );
            }
        } else if ft.is_file() && *file_budget > 0 {
            *file_budget = file_budget.saturating_sub(1);
            if let Some(bl) = BuiltinLang::from_path(&p) {
                builtin.insert(bl.as_str().to_string());
            } else if let Some(ext_lang) = detect_extended_language(&p) {
                extended.insert(ext_lang.to_string());
            }
        }
    }
}

fn detect_manifests_in_dir(dir: &Path, rel_root: &str, zones: &mut Vec<SubProjectZone>) {
    // 1. JS / TS / Web ecosystem (`package.json`)
    let pkg_json = dir.join("package.json");
    if pkg_json.is_file() {
        let pm = detect_js_pm(dir);
        let raw = fs::read_to_string(&pkg_json).unwrap_or_default();
        let val: Value = serde_json::from_str(&raw).unwrap_or_default();
        let scripts = val.get("scripts").and_then(Value::as_object);

        let has_script = |k: &str| {
            scripts
                .and_then(|s| s.get(k))
                .and_then(Value::as_str)
                .is_some_and(|cmd| !cmd.trim().is_empty() && !cmd.contains("no test specified"))
        };
        let tsconfig = dir
            .join("tsconfig.json")
            .is_file()
            .then(|| join_rel(rel_root, "tsconfig.json"))
            .or_else(|| {
                dir.join("jsconfig.json")
                    .is_file()
                    .then(|| join_rel(rel_root, "jsconfig.json"))
            });

        let local_tsc = if cfg!(windows) {
            dir.join("node_modules/.bin/tsc.cmd")
        } else {
            dir.join("node_modules/.bin/tsc")
        };
        let default_tsc_cmd = if local_tsc.is_file() {
            if cfg!(windows) {
                ".\\node_modules\\.bin\\tsc.cmd --noEmit".to_string()
            } else {
                "./node_modules/.bin/tsc --noEmit".to_string()
            }
        } else {
            "npx tsc --noEmit".to_string()
        };

        let check_cmd = if has_script("typecheck") {
            Some(format!("{pm} run typecheck"))
        } else if has_script("type-check") {
            Some(format!("{pm} run type-check"))
        } else if has_script("check") {
            Some(format!("{pm} run check"))
        } else if tsconfig.is_some() {
            Some(default_tsc_cmd)
        } else if has_script("test") {
            Some(format!("{pm} test"))
        } else {
            None
        };

        let test_cmd = has_script("test").then(|| format!("{pm} test"));
        let dev_cmd = if has_script("dev") {
            Some(format!("{pm} run dev"))
        } else if has_script("start") {
            Some(format!("{pm} start"))
        } else {
            None
        };

        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "node/ts".to_string(),
            manifest: join_rel(rel_root, "package.json"),
            check_cmd,
            test_cmd,
            dev_cmd,
            tsconfig_path: tsconfig,
            go_module: None,
        });
    } else if dir.join("tsconfig.json").is_file() {
        let local_tsc = if cfg!(windows) {
            dir.join("node_modules/.bin/tsc.cmd")
        } else {
            dir.join("node_modules/.bin/tsc")
        };
        let tsc_cmd = if local_tsc.is_file() {
            if cfg!(windows) {
                ".\\node_modules\\.bin\\tsc.cmd --noEmit".to_string()
            } else {
                "./node_modules/.bin/tsc --noEmit".to_string()
            }
        } else {
            "npx tsc --noEmit".to_string()
        };
        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "typescript".to_string(),
            manifest: join_rel(rel_root, "tsconfig.json"),
            check_cmd: Some(tsc_cmd),
            test_cmd: None,
            dev_cmd: None,
            tsconfig_path: Some(join_rel(rel_root, "tsconfig.json")),
            go_module: None,
        });
    }

    // 2. Rust (`Cargo.toml`)
    if dir.join("Cargo.toml").is_file() {
        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "rust".to_string(),
            manifest: join_rel(rel_root, "Cargo.toml"),
            check_cmd: Some("cargo check".to_string()),
            test_cmd: Some("cargo test".to_string()),
            dev_cmd: None,
            tsconfig_path: None,
            go_module: None,
        });
    }

    // 3. Python (`pyproject.toml` / `pytest.ini` / `setup.py` / `setup.cfg` / `requirements.txt`)
    let py_manifest = [
        "pyproject.toml",
        "pytest.ini",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
    ]
    .into_iter()
    .find(|mf| dir.join(mf).is_file());
    if let Some(mf) = py_manifest {
        let runner = if dir.join("uv.lock").is_file() {
            "uv run pytest -q"
        } else {
            "pytest -q"
        };
        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "python".to_string(),
            manifest: join_rel(rel_root, mf),
            check_cmd: Some(runner.to_string()),
            test_cmd: Some(runner.to_string()),
            dev_cmd: None,
            tsconfig_path: None,
            go_module: None,
        });
    }

    // 4. Go (`go.mod`)
    let go_mod = dir.join("go.mod");
    if go_mod.is_file() {
        let mod_name = fs::read_to_string(&go_mod).ok().and_then(|txt| {
            txt.lines().find_map(|l| {
                l.trim()
                    .strip_prefix("module ")
                    .map(|m| m.trim().to_string())
            })
        });
        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "go".to_string(),
            manifest: join_rel(rel_root, "go.mod"),
            check_cmd: Some("go vet ./...".to_string()),
            test_cmd: Some("go test ./...".to_string()),
            dev_cmd: None,
            tsconfig_path: None,
            go_module: mod_name,
        });
    }

    // 5. Java / JVM (`pom.xml` / `build.gradle` / `build.gradle.kts`)
    if dir.join("pom.xml").is_file() {
        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "java/maven".to_string(),
            manifest: join_rel(rel_root, "pom.xml"),
            check_cmd: Some("mvn test-compile".to_string()),
            test_cmd: Some("mvn test".to_string()),
            dev_cmd: None,
            tsconfig_path: None,
            go_module: None,
        });
    } else if dir.join("build.gradle").is_file() || dir.join("build.gradle.kts").is_file() {
        let mf = if dir.join("build.gradle.kts").is_file() {
            "build.gradle.kts"
        } else {
            "build.gradle"
        };
        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "jvm/gradle".to_string(),
            manifest: join_rel(rel_root, mf),
            check_cmd: Some("./gradlew classes".to_string()),
            test_cmd: Some("./gradlew test".to_string()),
            dev_cmd: None,
            tsconfig_path: None,
            go_module: None,
        });
    }

    // 6. C / C++ (`CMakeLists.txt` / `compile_commands.json`) & C# (`*.csproj`)
    if dir.join("CMakeLists.txt").is_file() {
        zones.push(SubProjectZone {
            rel_root: rel_root.to_string(),
            ecosystem: "c/cpp".to_string(),
            manifest: join_rel(rel_root, "CMakeLists.txt"),
            check_cmd: None,
            test_cmd: Some("ctest --output-on-failure".to_string()),
            dev_cmd: None,
            tsconfig_path: None,
            go_module: None,
        });
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let fn_str = e.file_name().to_string_lossy().to_string();
            if fn_str.ends_with(".csproj") {
                zones.push(SubProjectZone {
                    rel_root: rel_root.to_string(),
                    ecosystem: "csharp/dotnet".to_string(),
                    manifest: join_rel(rel_root, &fn_str),
                    check_cmd: Some("dotnet build --nologo".to_string()),
                    test_cmd: Some("dotnet test --nologo".to_string()),
                    dev_cmd: None,
                    tsconfig_path: None,
                    go_module: None,
                });
                break;
            }
        }
    }
}

fn detect_js_pm(dir: &Path) -> &'static str {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join("pnpm-lock.yaml").is_file() || d.join("pnpm-workspace.yaml").is_file() {
            return "pnpm";
        }
        if d.join("bun.lock").is_file() || d.join("bun.lockb").is_file() {
            return "bun";
        }
        if d.join("yarn.lock").is_file() {
            return "yarn";
        }
        cur = d.parent();
    }
    "npm"
}

fn join_rel(rel_root: &str, file: &str) -> String {
    if rel_root.is_empty() || rel_root == "." {
        file.to_string()
    } else {
        format!("{rel_root}/{file}")
    }
}
