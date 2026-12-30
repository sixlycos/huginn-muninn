#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{bail, Result};
use muninn_protocol::canon_path;
use muninn_protocol::cortex::{
    hash_facet, shell_words_split, ContextVector, LocalLexicon, MemoryAtom, TraitMask,
    TRAIT_BROWSER_EXT, TRAIT_BUN, TRAIT_CARGO, TRAIT_CLOUDFLARE, TRAIT_DB_INTEGRATION,
    TRAIT_ESLINT, TRAIT_GO, TRAIT_I18N_LOCALES, TRAIT_JS_ESM, TRAIT_MACOS, TRAIT_MONOREPO,
    TRAIT_NEXTJS, TRAIT_NODE_TEST, TRAIT_NON_TTY, TRAIT_NPM, TRAIT_PNPM, TRAIT_PREVIEW_SCRIPT,
    TRAIT_PRE_GUARD, TRAIT_PYTEST, TRAIT_PYTHON, TRAIT_PY_UNITTEST, TRAIT_RUST, TRAIT_TS,
    TRAIT_TSX_LOADER, TRAIT_UV, TRAIT_VITEST, TRAIT_YARN,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const FP_MAGIC: &[u8; 8] = b"MUNFP001";
const CORTEX_MAGIC: &[u8; 8] = b"MUNCTX01";

const ROOT_WATCH_PATHS: &[&str] = &[
    "package.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "tsconfig.json",
    "jsconfig.json",
    "wrangler.toml",
    "wrangler.jsonc",
    "next.config.js",
    "next.config.mjs",
    "next.config.ts",
    "Cargo.toml",
    "Cargo.lock",
    "pyproject.toml",
    "uv.lock",
    "pytest.ini",
    "requirements.txt",
    "go.mod",
    ".env.example",
    ".env.sample",
    ".env.template",
    "locales",
    "messages",
    "i18n",
    "extensions",
    "scripts/preview-local.mjs",
];

const SUBWORKSPACE_CONTAINERS: &[&str] = &[
    "crates", "apps", "packages", "services", "adapters", "workers",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedFingerprint {
    stamp: [u8; 16],
    context: ContextVector,
    lexicon: LocalLexicon,
}

pub fn encode_atoms_blob(atoms: &[MemoryAtom]) -> Result<Vec<u8>> {
    let payload = postcard::to_stdvec(atoms)?;
    let crc = crc32fast::hash(&payload);
    let mut out = Vec::with_capacity(12 + payload.len());
    out.extend_from_slice(CORTEX_MAGIC);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_atoms_blob(bytes: &[u8]) -> Result<Vec<MemoryAtom>> {
    if bytes.len() < 12 || &bytes[..8] != CORTEX_MAGIC {
        bail!("invalid cortex magic");
    }
    let expected_crc = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let body = &bytes[12..];
    if crc32fast::hash(body) != expected_crc {
        bail!("cortex crc mismatch");
    }
    Ok(postcard::from_bytes(body)?)
}

fn compute_fast_stamp(ws_root: &Path) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(ws_root.to_string_lossy().as_bytes());
    let record_meta = |hasher: &mut blake3::Hasher, label: &str, p: &Path| {
        if let Ok(meta) = fs::metadata(p) {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            hasher.update(label.as_bytes());
            hasher.update(&mtime.to_le_bytes());
            hasher.update(&meta.len().to_le_bytes());
        }
    };
    for rel in ROOT_WATCH_PATHS {
        record_meta(&mut hasher, rel, &ws_root.join(rel));
    }
    for container in SUBWORKSPACE_CONTAINERS {
        let cdir = ws_root.join(container);
        if let Ok(rd) = fs::read_dir(&cdir) {
            let mut sub_names: Vec<String> = rd
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            sub_names.sort();
            for sub in sub_names {
                for mf in [
                    "Cargo.toml",
                    "package.json",
                    "tsconfig.json",
                    "pyproject.toml",
                ] {
                    let rel = format!("{container}/{sub}/{mf}");
                    record_meta(&mut hasher, &rel, &ws_root.join(&rel));
                }
            }
        }
    }
    let digest = hasher.finalize();
    let mut stamp = [0u8; 16];
    stamp.copy_from_slice(&digest.as_bytes()[..16]);
    stamp
}

/// Extract `(ContextVector, LocalLexicon)` in `< 0.4ms` warm / `< 10ms` cold,
/// storing cache only in `cache_dir` (never mutating `ws_root`!).
pub fn extract_fingerprint_cached(
    ws_root: &Path,
    cache_dir: Option<&Path>,
) -> (ContextVector, LocalLexicon) {
    let stamp = compute_fast_stamp(ws_root);
    let repo_key = {
        let h = blake3::hash(canon_path(ws_root).as_bytes());
        let mut b = [0u8; 8];
        b.copy_from_slice(&h.as_bytes()[..8]);
        u64::from_le_bytes(b)
    };
    let cache_file = cache_dir.map(|d| d.join(format!("fp-{repo_key:016x}.bin")));

    if let Some(cf) = &cache_file {
        if let Ok(bytes) = fs::read(cf) {
            if bytes.len() > 12 && &bytes[..8] == FP_MAGIC {
                let crc = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
                let body = &bytes[12..];
                if crc32fast::hash(body) == crc {
                    if let Ok(cached) = postcard::from_bytes::<CachedFingerprint>(body) {
                        if cached.stamp == stamp {
                            return (cached.context, cached.lexicon);
                        }
                    }
                }
            }
        }
    }

    let (context, lexicon) = extract_fingerprint_cold(ws_root, repo_key);

    if let Some(cf) = &cache_file {
        if let Some(parent) = cf.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let rec = CachedFingerprint {
            stamp,
            context: context.clone(),
            lexicon: lexicon.clone(),
        };
        if let Ok(body) = postcard::to_stdvec(&rec) {
            let crc = crc32fast::hash(&body);
            let mut buf = Vec::with_capacity(12 + body.len());
            buf.extend_from_slice(FP_MAGIC);
            buf.extend_from_slice(&crc.to_le_bytes());
            buf.extend_from_slice(&body);
            let tmp = cf.with_extension(format!("tmp.{}", std::process::id()));
            if fs::write(&tmp, buf).is_ok() {
                let _ = fs::rename(&tmp, cf);
            }
        }
    }

    (context, lexicon)
}

fn extract_fingerprint_cold(ws_root: &Path, repo_id_hash: u64) -> (ContextVector, LocalLexicon) {
    let mut traits: TraitMask = TRAIT_NON_TTY;
    if cfg!(target_os = "macos") {
        traits |= TRAIT_MACOS;
    }

    let mut facets_set = BTreeSet::new();
    let mut pkg_names = BTreeSet::new();
    let mut script_entries = Vec::new();
    let mut dangerous_scripts = BTreeSet::new();
    let mut guard_commands = Vec::new();
    let mut preview_command: Option<Vec<String>> = None;
    let mut rel_prefixes = BTreeSet::new();
    let mut env_keys = BTreeSet::new();

    let repo_dir_name = ws_root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !repo_dir_name.is_empty() {
        pkg_names.insert(repo_dir_name.clone());
    }

    // Collect top-level directory names for LocalLexicon scrubbing
    if let Ok(rd) = fs::read_dir(ws_root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with('.') && name != "node_modules" && name != "target" {
                rel_prefixes.insert(name);
            }
        }
    }

    // Check `.env.example` keys if present (read keys only, NEVER values!)
    for env_sample in [".env.example", ".env.sample", ".env.template"] {
        if let Ok(raw) = fs::read_to_string(ws_root.join(env_sample)) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, _)) = trimmed.split_once('=') {
                    let key = k.trim();
                    if !key.is_empty() {
                        env_keys.insert(key.to_string());
                    }
                }
            }
        }
    }

    // 1. Rust detection (`Cargo.toml`)
    let cargo_toml = ws_root.join("Cargo.toml");
    if cargo_toml.is_file() {
        traits |= TRAIT_RUST | TRAIT_CARGO;
        if let Ok(raw) = fs::read_to_string(&cargo_toml) {
            if raw.contains("[workspace]") {
                traits |= TRAIT_MONOREPO;
            }
            extract_toml_package_name(&raw, &mut pkg_names);
        }
    }

    // 2. Python detection
    if ws_root.join("uv.lock").is_file() {
        traits |= TRAIT_PYTHON | TRAIT_UV;
    }
    for py_mf in [
        "pyproject.toml",
        "pytest.ini",
        "requirements.txt",
        "setup.py",
    ] {
        let p = ws_root.join(py_mf);
        if p.is_file() {
            traits |= TRAIT_PYTHON;
            if py_mf == "pytest.ini" {
                traits |= TRAIT_PYTEST;
            } else if let Ok(raw) = fs::read_to_string(&p) {
                if raw.contains("pytest") {
                    traits |= TRAIT_PYTEST;
                }
            }
        }
    }

    // 3. Go detection
    if ws_root.join("go.mod").is_file() {
        traits |= TRAIT_GO;
    }

    // 4. Locale & Browser Extension & Cloudflare config presence
    if ws_root.join("locales").is_dir()
        || ws_root.join("messages").is_dir()
        || ws_root.join("i18n").is_dir()
    {
        traits |= TRAIT_I18N_LOCALES;
    }
    if ws_root.join("extensions").is_dir() {
        traits |= TRAIT_BROWSER_EXT;
    }
    if ws_root.join("wrangler.toml").is_file() || ws_root.join("wrangler.jsonc").is_file() {
        traits |= TRAIT_CLOUDFLARE;
    }
    if ws_root.join("next.config.js").is_file()
        || ws_root.join("next.config.mjs").is_file()
        || ws_root.join("next.config.ts").is_file()
    {
        traits |= TRAIT_NEXTJS;
    }
    if ws_root.join("tsconfig.json").is_file() {
        traits |= TRAIT_TS;
    }
    if ws_root.join("scripts/preview-local.mjs").is_file() {
        traits |= TRAIT_PREVIEW_SCRIPT;
        preview_command = Some(vec![
            "node".to_string(),
            "scripts/preview-local.mjs".to_string(),
        ]);
    }

    // 5. JS/TS Package Manager & `package.json` deep analysis
    let pkg_json = ws_root.join("package.json");
    if pkg_json.is_file() {
        if ws_root.join("pnpm-lock.yaml").is_file() || ws_root.join("pnpm-workspace.yaml").is_file()
        {
            traits |= TRAIT_PNPM;
            if ws_root.join("pnpm-workspace.yaml").is_file() {
                traits |= TRAIT_MONOREPO;
            }
        } else if ws_root.join("bun.lock").is_file() || ws_root.join("bun.lockb").is_file() {
            traits |= TRAIT_BUN;
        } else if ws_root.join("yarn.lock").is_file() {
            traits |= TRAIT_YARN;
        } else {
            traits |= TRAIT_NPM;
        }

        if let Ok(raw) = fs::read_to_string(&pkg_json) {
            if let Ok(doc) = serde_json::from_str::<Value>(&raw) {
                if let Some(name) = doc.get("name").and_then(Value::as_str) {
                    if !name.trim().is_empty() {
                        pkg_names.insert(name.trim().to_string());
                    }
                }
                if doc.get("workspaces").is_some() {
                    traits |= TRAIT_MONOREPO;
                }
                if doc.get("type").and_then(Value::as_str) == Some("module") {
                    traits |= TRAIT_JS_ESM;
                }

                // Dependencies & DevDependencies -> Traits + Version Facets
                for section in ["dependencies", "devDependencies"] {
                    if let Some(deps) = doc.get(section).and_then(Value::as_object) {
                        for (dep, ver_val) in deps {
                            let ver = ver_val.as_str().unwrap_or("");
                            let major = extract_major_version(ver);
                            if !major.is_empty() {
                                facets_set.insert(format!("dep:{dep}@{major}"));
                            }
                            match dep.as_str() {
                                "next" => traits |= TRAIT_NEXTJS,
                                "typescript" => traits |= TRAIT_TS,
                                "tsx" => traits |= TRAIT_TS | TRAIT_TSX_LOADER,
                                "vitest" => traits |= TRAIT_VITEST,
                                "eslint" => traits |= TRAIT_ESLINT,
                                "wrangler" | "@opennextjs/cloudflare" => {
                                    traits |= TRAIT_CLOUDFLARE;
                                }
                                "drizzle-orm" | "drizzle-kit" | "prisma" | "@prisma/client" => {
                                    traits |= TRAIT_DB_INTEGRATION;
                                }
                                d if d.starts_with("@cloudflare/") => {
                                    traits |= TRAIT_CLOUDFLARE;
                                }
                                _ => {}
                            }
                        }
                    }
                }

                // Scripts -> Guard chains, Dangerous fence, Runner traits, Preview entry
                if let Some(scripts) = doc.get("scripts").and_then(Value::as_object) {
                    for (sname, sbody_val) in scripts {
                        let Some(sbody) = sbody_val.as_str() else {
                            continue;
                        };
                        let trimmed = sbody.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        script_entries.push((sname.clone(), trimmed.to_string()));

                        if is_dangerous_side_effect_script(sname, trimmed) {
                            dangerous_scripts.insert(sname.clone());
                        }
                        if trimmed.contains(".mjs") {
                            traits |= TRAIT_JS_ESM;
                        }
                        if trimmed.contains("--test")
                            && (trimmed.contains("node ")
                                || trimmed.starts_with("node ")
                                || trimmed.contains("tsx ")
                                || trimmed.starts_with("tsx "))
                        {
                            traits |= TRAIT_NODE_TEST;
                        }
                        if trimmed.contains("--import tsx") || trimmed.starts_with("tsx ") {
                            traits |= TRAIT_TS | TRAIT_TSX_LOADER;
                        }
                        if trimmed.contains("vitest") {
                            traits |= TRAIT_VITEST;
                        }
                        if trimmed.contains("eslint") {
                            traits |= TRAIT_ESLINT;
                        }
                        if trimmed.contains("wrangler") || trimmed.contains("opennextjs-cloudflare")
                        {
                            traits |= TRAIT_CLOUDFLARE;
                        }
                        if trimmed.contains("python") && trimmed.contains("unittest") {
                            traits |= TRAIT_PYTHON | TRAIT_PY_UNITTEST;
                        }
                        if trimmed.contains("pytest") {
                            traits |= TRAIT_PYTHON | TRAIT_PYTEST;
                        }
                        if trimmed.contains(".integration.test.") || sname.ends_with(":db") {
                            traits |= TRAIT_DB_INTEGRATION;
                        }
                        if trimmed.contains("localization.test") {
                            traits |= TRAIT_I18N_LOCALES;
                        }
                    }

                    // Extract ordered pre-test guards from `test` script
                    if let Some(test_body) = scripts.get("test").and_then(Value::as_str) {
                        for seg in test_body.split("&&") {
                            let words = shell_words_split(seg);
                            if is_pre_test_guard_segment(&words) {
                                traits |= TRAIT_PRE_GUARD;
                                if !guard_commands.contains(&words) {
                                    guard_commands.push(words);
                                }
                            }
                        }
                    }

                    // Extract preview command preference (`preview` > `dev`)
                    if preview_command.is_none() {
                        if let Some(prev) = scripts
                            .get("preview")
                            .or_else(|| scripts.get("dev"))
                            .and_then(Value::as_str)
                        {
                            let words = shell_words_split(prev);
                            if !words.is_empty() {
                                if prev.contains("preview-local") {
                                    traits |= TRAIT_PREVIEW_SCRIPT;
                                }
                                preview_command = Some(words);
                            }
                        }
                    }
                }
            }
        }
    }

    // 6. Shallow sub-workspace package scan (depth <= 2 under standard containers)
    let mut sub_zone_count = 0usize;
    for container in SUBWORKSPACE_CONTAINERS {
        let cdir = ws_root.join(container);
        let Ok(rd) = fs::read_dir(&cdir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(p.join("Cargo.toml")) {
                sub_zone_count += 1;
                traits |= TRAIT_RUST | TRAIT_CARGO;
                extract_toml_package_name(&raw, &mut pkg_names);
            }
            if let Ok(raw) = fs::read_to_string(p.join("package.json")) {
                sub_zone_count += 1;
                if p.join("tsconfig.json").is_file() {
                    traits |= TRAIT_TS;
                }
                if let Ok(doc) = serde_json::from_str::<Value>(&raw) {
                    if let Some(name) = doc.get("name").and_then(Value::as_str) {
                        if !name.trim().is_empty() {
                            pkg_names.insert(name.trim().to_string());
                        }
                    }
                }
            }
            if p.join("pyproject.toml").is_file() {
                sub_zone_count += 1;
                traits |= TRAIT_PYTHON;
            }
        }
    }
    if sub_zone_count > 1 {
        traits |= TRAIT_MONOREPO;
    }

    let facets: Vec<String> = facets_set.into_iter().collect();
    let facet_hashes = facets.iter().map(|f| hash_facet(f)).collect();

    (
        ContextVector {
            traits,
            facets,
            facet_hashes,
            repo_id_hash,
        },
        LocalLexicon {
            repo_dir_name,
            package_names: pkg_names.into_iter().collect(),
            script_entries,
            dangerous_scripts: dangerous_scripts.into_iter().collect(),
            guard_commands,
            preview_command,
            known_rel_prefixes: rel_prefixes.into_iter().collect(),
            env_keys: env_keys.into_iter().collect(),
        },
    )
}

fn extract_toml_package_name(raw: &str, out: &mut BTreeSet<String>) {
    if let Ok(val) = toml::from_str::<toml::Value>(raw) {
        if let Some(name) = val
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
        {
            if !name.trim().is_empty() {
                out.insert(name.trim().to_string());
            }
        }
    }
}

fn extract_major_version(ver: &str) -> String {
    let digits: String = ver
        .trim_start_matches(['^', '~', '>', '=', '<', ' ', 'v'])
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let mut parts = digits.split('.');
    match (parts.next(), parts.next()) {
        (Some("0"), Some(minor)) if !minor.is_empty() => format!("0.{minor}"),
        (Some(maj), _) if !maj.is_empty() => maj.to_string(),
        _ => String::new(),
    }
}

fn is_pre_test_guard_segment(words: &[String]) -> bool {
    if words.len() < 2 {
        return false;
    }
    let prog = words[0].as_str();
    if !matches!(prog, "node" | "python" | "python3" | "tsx") {
        return false;
    }
    // Must not itself be a unit test runner invocation
    if words
        .iter()
        .any(|w| w == "--test" || w == "unittest" || w == "pytest")
    {
        return false;
    }
    let script = &words[1];
    let lower = script.to_ascii_lowercase();
    (lower.ends_with(".mjs")
        || lower.ends_with(".js")
        || lower.ends_with(".py")
        || lower.ends_with(".ts"))
        && (lower.contains("guard")
            || lower.contains("verify")
            || lower.contains("released-data")
            || lower.contains("check")
            || lower.contains("sync-data"))
}

fn split_shell_subcommands(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let sep_len = match bytes[i] {
            b';' | b'\n' | b'\r' => 1,
            b'&' if bytes.get(i + 1) == Some(&b'&') => 2,
            b'|' if bytes.get(i + 1) == Some(&b'|') => 2,
            b'|' => 1,
            // Background `&`, excluding fd redirections like `2>&1` or `<&0`
            b'&' if i == 0 || !matches!(bytes[i - 1], b'>' | b'<') => 1,
            _ => 0,
        };
        if sep_len > 0 {
            let seg = body[start..i].trim();
            if !seg.is_empty() {
                segments.push(seg);
            }
            i += sep_len;
            start = i;
        } else {
            i += 1;
        }
    }
    let tail = body[start..].trim();
    if !tail.is_empty() {
        segments.push(tail);
    }
    segments
}

fn segment_has_dangerous_operation(seg: &str) -> bool {
    seg.contains("drizzle-kit push")
        || seg.contains("drizzle-kit migrate")
        || seg.contains("prisma migrate deploy")
        || seg.contains("git push")
        || seg.contains("npm publish")
        || seg.contains("cargo publish")
        || seg.contains("wrangler deploy")
        || seg.contains(" --submit")
        || seg.contains("\t--submit")
        || seg.contains(" --apply")
        || seg.contains("\t--apply")
        || seg.contains("danger-")
}

pub fn is_dangerous_side_effect_script(name: &str, body: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let b = body.to_ascii_lowercase();

    if matches!(
        n.as_str(),
        "release" | "deploy" | "publish" | "db:push" | "db:migrate" | "migrate:deploy"
    ) || n.starts_with("reconcile:")
        || n.starts_with("process:payment")
        || n.starts_with("replay:payment")
        || n.starts_with("purge:")
        || n.starts_with("cleanup:")
        || n.starts_with("sync:")
        || n.starts_with("rbac:")
        || n.ends_with(":publish")
        || n.ends_with(":submit")
        || n.ends_with(":import")
        || n.ends_with(":resume")
    {
        return true;
    }

    for seg in split_shell_subcommands(&b) {
        if segment_has_dangerous_operation(seg) && !seg.contains("--dry-run") {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::is_dangerous_side_effect_script;

    #[test]
    fn dry_run_only_exempts_the_exact_subcommand_carrying_it() {
        assert!(is_dangerous_side_effect_script(
            "check",
            "node check.mjs --dry-run && wrangler deploy"
        ));
        assert!(is_dangerous_side_effect_script(
            "check",
            "node check.mjs --dry-run || git push origin main"
        ));
        assert!(is_dangerous_side_effect_script(
            "check",
            "node check.mjs --dry-run; prisma migrate deploy"
        ));
        assert!(is_dangerous_side_effect_script(
            "check",
            "echo --dry-run | npm publish"
        ));
        assert!(
            !is_dangerous_side_effect_script(
                "verify-deploy",
                "node check.mjs && wrangler deploy --dry-run"
            ),
            "subcommand that itself carries --dry-run remains safe"
        );
        assert!(
            !is_dangerous_side_effect_script("verify-deploy", "wrangler deploy 2>&1 --dry-run"),
            "2>&1 redirection inside a single --dry-run subcommand must stay grouped"
        );
    }
}
