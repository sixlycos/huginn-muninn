//! Bounded follow-up search for a threshold repeated in explanatory copy.
//! These are review suggestions only. Never add an import or a verifier.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedLocation {
    pub file: String,
    pub line: usize,
    pub reason: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub excerpt: String,
}

pub(super) fn rank_tests(root: &Path, tests: &mut [CallerSiteSnippet], symbols: &BTreeSet<String>) {
    tests.sort_by_key(|cs| {
        (
            !symbols.contains(&cs.callee),
            !cs.excerpt.contains("assert"),
            cs.line,
        )
    });
    // Include the setup values as well as the assertion. Do not promote
    // neighbouring, unrelated uses of the same namespace.
    for cs in tests
        .iter_mut()
        .take(2)
        .filter(|cs| symbols.contains(&cs.callee))
    {
        let Some((_, path)) = resolve_confined_workspace_file(root, &cs.file) else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let start = cs.line.saturating_sub(4).max(1);
        let excerpt = extract_numbered_lines(&raw, start, cs.line + 3, 640);
        if excerpt.len() <= 720 && excerpt.lines().any(|line| line.contains(&cs.callee)) {
            cs.excerpt = excerpt;
        }
    }
}

pub(super) fn find(
    graph: &CausalWorkspaceGraph,
    root: &Path,
    focus: &FocalSnippet,
    direct: &BTreeSet<String>,
    twins: &[ExternalTwinNote],
    budget: usize,
) -> Vec<RelatedLocation> {
    static COMPARE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:>=|<=|>|<)\s*([0-9]{1,8})\b").unwrap());
    static KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"['"]([a-zA-Z_][a-zA-Z_0-9]{2,})['"]"#).unwrap());
    let Some((_, path)) = resolve_confined_workspace_file(root, &focus.file) else {
        return vec![];
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return vec![];
    };
    let body = slice_raw_lines(&raw, focus.start_line, focus.end_line);
    let mut rules = Vec::new();
    for line in body.lines().take(100) {
        let Some(cap) = COMPARE.captures(line) else {
            continue;
        };
        let number = cap.get(1).unwrap().as_str();
        let keys: BTreeSet<_> = KEY
            .captures_iter(line)
            .filter_map(|c| c.get(1).map(|s| s.as_str()))
            .collect();
        if !keys.is_empty() && number != "0" {
            rules.push((number, keys));
        }
        if rules.len() == 3 {
            break;
        }
    }
    if rules.is_empty() {
        return Vec::new();
    }
    // Prefer project/history links and resolved callers, then the same folder
    // and finally its immediate package. Only indexed, confined source files.
    let parent = Path::new(&focus.file).parent().unwrap_or(Path::new(""));
    let mut candidates = Vec::new();
    for (rel, node) in &graph.files {
        if rel == &focus.file || node.is_test_file || node.size > 192 * 1024 {
            continue;
        }
        let dir = Path::new(rel).parent().unwrap_or(Path::new(""));
        let rank = if twins.iter().any(|tw| tw.partner == *rel) {
            0
        } else if direct.contains(rel) {
            1
        } else if dir == parent {
            2
        } else if dir.parent() == Some(parent)
            || (parent.parent().is_some() && dir.parent() == parent.parent())
        {
            3
        } else {
            continue;
        };
        candidates.push((rank, rel));
    }
    candidates.sort();
    let mut found = Vec::new();
    let mut limit = (budget * 1024).clamp(256 * 1024, 2 * 1024 * 1024);
    let mut last_hit = None;
    for (rank, rel) in candidates.into_iter().take(48) {
        if last_hit.is_some_and(|r| rank > r) || found.len() >= 2 {
            break;
        }
        let Some((_, full)) = resolve_confined_workspace_file(root, rel) else {
            continue;
        };
        if graph.files[rel].size > limit as u64 {
            continue;
        }
        let Ok(text) = fs::read_to_string(full) else {
            continue;
        };
        limit = limit.saturating_sub(text.len());
        if !text.contains(&focus.symbol) {
            continue;
        }
        let lines: Vec<_> = text.lines().collect();
        'line: for (i, line) in lines.iter().enumerate() {
            if line.len() > 1024 || !(line.contains(['\'', '"', '`']) || line.contains("</")) {
                continue;
            }
            for (number, keys) in &rules {
                if !contains_word_ident(line, number) {
                    continue;
                }
                let area = &lines[i.saturating_sub(6)..(i + 3).min(lines.len())];
                // Require the same data key *and* symbol use nearby. A
                // shared number, a translated phrase or a homonym won't do.
                if !area.iter().any(|l| {
                    contains_word_ident(l, &focus.symbol)
                        && !l.trim_start().starts_with("def ")
                        && !l.trim_start().starts_with("function ")
                }) {
                    continue;
                }
                let Some(key) = keys
                    .iter()
                    .find(|key| area.iter().any(|l| contains_word_ident(l, key)))
                else {
                    continue;
                };
                if COMPARE.is_match(line) && !line.contains("</") {
                    continue;
                }
                let excerpt = if budget >= 512 && line.len() <= 400 {
                    line.trim().to_owned()
                } else {
                    String::new()
                };
                found.push(RelatedLocation {
                    file: rel.clone(),
                    line: i + 1,
                    reason: format!("possible copy of {number} near {} and {key}", focus.symbol),
                    excerpt,
                });
                last_hit = Some(rank);
                break 'line;
            }
        }
    }
    found
}
