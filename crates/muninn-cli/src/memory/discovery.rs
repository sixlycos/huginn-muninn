use std::cmp::Reverse;
use std::path::Path;

use muninn_protocol::PolyglotScanReport;
use muninn_recorder::cochange::CochangeCache;

use super::learned::{safe_path, source_path, test_path};
use super::{recipe, target};

// Only surface known checks, never copy scripts, expressions or arbitrary YAML.
fn ci_test(root: &Path) -> Option<(String, String)> {
    let dir = root.join(".github/workflows");
    if !dir
        .canonicalize()
        .ok()?
        .starts_with(root.canonicalize().ok()?)
    {
        return None;
    }
    let mut files: Vec<_> = dir
        .read_dir()
        .ok()?
        .flatten()
        .take(64)
        .map(|e| e.path())
        .filter(|p| matches!(p.extension().and_then(|s| s.to_str()), Some("yml" | "yaml")))
        .collect();
    files.sort();
    files.iter().find_map(|path| {
        let name = path.file_name()?.to_str()?;
        if !safe_path(name) {
            return None;
        }
        recipe::manifest(path)?.lines().take(4096).find_map(|line| {
            let line = line.trim_start();
            let cmd = line
                .strip_prefix("- ")
                .unwrap_or(line)
                .strip_prefix("run: ")?;
            let check = recipe::literal(cmd).filter(|r| r.key.ends_with(".test"))?;
            recipe::recognize(&check.command, root)?;
            Some((format!(".github/workflows/{name}"), check.command))
        })
    })
}

fn manifest_test(root: &Path, scan: &PolyglotScanReport) -> Option<(String, String)> {
    scan.zones
        .iter()
        .filter(|z| z.rel_root.is_empty())
        .find_map(|z| {
            let test = recipe::recognize(z.test_cmd.as_deref()?, root)?;
            Some((z.manifest.clone(), test.command))
        })
}

pub(crate) fn first_check(root: &Path, scan: &PolyglotScanReport) -> Vec<String> {
    let mut lines = vec![String::from("\nFirst check (preview only, nothing run)")];
    let mut focused = None;
    if let Some(cache) = root
        .join(".git")
        .exists()
        .then(|| CochangeCache::preview(root))
        .flatten()
    {
        let mut pairs = Vec::new();
        for (a, partners) in &cache.partners {
            for b in partners {
                let test = source_path(a) && !test_path(a) && source_path(b) && test_path(b);
                let review = (a.ends_with(".md") && b.ends_with(".md"))
                    || (a.ends_with("Cargo.toml") && b.ends_with("Cargo.lock"));
                if !(test || review && safe_path(a) && safe_path(b)) {
                    continue;
                }
                pairs.push((!test, Reverse(cache.together(a, b)), a, b));
            }
        }
        pairs.sort_unstable();
        for review in [false, true] {
            let Some((_, Reverse(count), a, b)) = pairs.iter().copied().find(|(other, _, a, b)| {
                *other == review && root.join(a).is_file() && root.join(b).is_file()
            }) else {
                continue;
            };
            let action = if review {
                "Review together"
            } else {
                "Related test"
            };
            lines.push(format!(
                "  {action}: {a} -> {b} ({count}/{} commits together)",
                cache.file_commits[a]
            ));
            if !review {
                focused = target::for_file(root, b).map(|recipe| (a.clone(), recipe.command));
            }
        }
    }
    let baseline = ci_test(root).or_else(|| manifest_test(root, scan));
    if let Some((file, cmd)) = &baseline {
        lines.push(format!("  From {file}: `{cmd}`"));
    }
    if let Some((source, command)) = focused.filter(|(s, _)| s.ends_with(".rs")) {
        lines.push(format!("  Related check: `{command}`"));
        lines.push(format!(
            "  Try once in a trusted checkout: muninn auto try {source}"
        ));
        lines.push("  A passing trial gives you the option to run it after edits. See `muninn auto list` for more.".into());
    } else if let Some((_, check)) = baseline {
        lines.push(format!(
            "  Try from the root: muninn run --receipt -- {check}"
        ));
        if root.join(".git").exists() && super::learned::learning_enabled() {
            lines.push("  After two independent passes, find the command with `muninn recall --auto test`.".into());
        }
    } else if lines.len() == 1 {
        lines.push(
            "  No supported root test or frequent file pair found yet. Nothing enabled.".into(),
        );
    }
    lines.push(String::new());
    lines
}
