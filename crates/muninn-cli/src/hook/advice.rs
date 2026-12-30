//! Advisory feedback on successful edits. No project scan, graph builds,
//! command execution from project configuration or changes to the exit code.
pub(crate) mod regression;
use super::*;
use crate::verify::locales;
use muninn_rules::contract::{anchor_matches_any_path, SharedContractManifest};
use std::collections::{BTreeMap, BTreeSet};

fn patch_lines<'a>(
    repo: &GitRepoPaths,
    ev: &'a NormalizedEvent,
) -> Option<BTreeMap<String, Vec<&'a str>>> {
    if ev.tool_name != "apply_patch" {
        return None;
    }
    let patch = ev.tool_args["command"].as_str()?;
    let mut files = BTreeMap::<String, Vec<&str>>::new();
    let mut section = None;
    for line in patch.lines() {
        if line.starts_with("*** ") {
            section = line.strip_prefix("*** Update File: ").map(|name| {
                let p = Path::new(name.trim());
                let rel = p.strip_prefix(&repo.repo_top).unwrap_or(p);
                files
                    .entry(
                        rel.strip_prefix(".")
                            .unwrap_or(rel)
                            .to_string_lossy()
                            .replace('\\', "/"),
                    )
                    .or_default()
            });
        } else if line.starts_with(['+', '-', ' ', '@']) {
            if let Some(lines) = &mut section {
                lines.push(line);
            }
        }
    }
    Some(files)
}

// Reconstruct the previous text only in memory. Require an unambiguous
// postimage per hunk, using unchanged context. If files moved on, stay quiet.
fn restore(raw: &str, lines: &[&str]) -> Option<String> {
    let mut text = raw.replace("\r\n", "\n");
    for hunk in lines.split(|l| l.starts_with("@@")).rev() {
        if !hunk.iter().any(|l| l.starts_with(['+', '-'])) {
            continue;
        }
        let side = |sign| {
            hunk.iter()
                .filter_map(|l| l.strip_prefix(sign).or_else(|| l.strip_prefix(' ')))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let post = side('+');
        if post.is_empty() || text.matches(&post).count() != 1 {
            return None;
        }
        let at = text.find(&post)?;
        text.replace_range(at..at + post.len(), &side('-'));
        if text.len() > 300 * 1024 {
            return None;
        }
    }
    Some(text)
}

fn remember(
    repo: &GitRepoPaths,
    home: &Path,
    scope: &str,
    ev: &NormalizedEvent,
    topic: &str,
) -> bool {
    let topic = blake3::hash(format!("edit-review\0{scope}\0{topic}").as_bytes()).to_hex();
    let event = ev
        .tool_use_id
        .as_deref()
        .map(|id| blake3::hash(format!("edit-event\0{scope}\0{id}").as_bytes()).to_hex());
    let mut keys = vec![topic.as_str()];
    if let Some(id) = &event {
        keys.push(id.as_str());
    }
    memory::auto::turn::remember_notice(repo, home, &keys)
}

pub(super) fn edit_hint(
    repo: &GitRepoPaths,
    home: &Path,
    ev: &NormalizedEvent,
    scope: &str,
    paths: &[&str],
    original: Option<&HashMap<String, String>>,
) -> Option<String> {
    let edits = patch_lines(repo, ev);
    let prior = |rel: &str, raw: &str| {
        if let Some(map) = &edits {
            return restore(raw, map.get(rel)?);
        }
        if let Some(text) = original.and_then(|o| o.get(&canon_path(repo.repo_top.join(rel)))) {
            return Some(text.clone());
        }
        let post = ev.tool_args["new_string"].as_str()?;
        let old = ev.tool_args["old_string"].as_str()?;
        (!post.is_empty() && raw.matches(post).count() == 1).then(|| raw.replacen(post, old, 1))
    };
    if let Some(note) = regression::edited(
        repo,
        home,
        paths,
        edits.as_ref(),
        &prior,
        original.is_none(),
    ) {
        return deliver(repo, home, ev, scope, note);
    }
    let mut candidates: Vec<_> = paths
        .iter()
        .filter(|p| locales::family(p).is_some())
        .map(|p| p.to_string())
        .collect();
    if candidates.is_empty() {
        return None;
    }
    if let Some(edits) = &edits {
        candidates.retain(|rel| {
            edits.get(rel).is_some_and(|lines| {
                let delta: Vec<_> = lines
                    .iter()
                    .filter(|s| s.starts_with(['+', '-']))
                    .copied()
                    .collect();
                if rel.ends_with(".html") {
                    delta.iter().any(|s| {
                        let lower = s.to_ascii_lowercase();
                        lower.contains("?v=")
                            || lower.contains("data-")
                            || lower.contains("hreflang")
                            || lower
                                .trim_start_matches(['+', '-'])
                                .trim_start()
                                .starts_with("href")
                    })
                } else {
                    !delta.is_empty() && !locales::prose_only(&delta)
                }
            })
        });
    }
    if candidates.is_empty() {
        return None;
    }
    first_hint(
        repo,
        home,
        ev,
        scope,
        locales::after_edit(repo, &candidates, &prior),
    )
}

fn deliver(
    repo: &GitRepoPaths,
    home: &Path,
    ev: &NormalizedEvent,
    scope: &str,
    note: String,
) -> Option<String> {
    (note.len() <= 360
        && !note.chars().any(char::is_control)
        && !muninn_rules::local_safety::contains_secret(&note)
        && remember(repo, home, scope, ev, &note))
    .then_some(note)
}

pub(crate) fn main_agent(p: &Value) -> bool {
    ["agent_id", "agent_type", "parent_thread_id", "subagent_id"]
        .iter()
        .all(|k| p[*k].is_null())
        && p["is_subagent"] != true
        && p["tool_target_is_remote"].as_bool() != Some(true)
}

#[derive(Clone, Copy)]
pub(super) enum Delivery {
    Working,
    Head,
    Staged,
}

// A commit hook is an observation. Never rewrite, run or authorize the command.
// Only handle plain whole-index commits, without pathspecs or shell composition.
pub(super) fn delivery(cmd: &str) -> Option<Delivery> {
    match cmd.trim() {
        "git diff --check" => Some(Delivery::Working),
        "git diff --check HEAD" => Some(Delivery::Head),
        "git commit" => Some(Delivery::Staged),
        plain if plain.starts_with("git commit ") => {
            static COMMIT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r#"^git commit (?:-q )?(?:-q?m |--message[= ])(?:'[^'\r\n]+'|"[^"$\x60\\\r\n]+"|[a-zA-Z0-9._-]+)$"#).unwrap()
            });
            COMMIT.is_match(plain).then_some(Delivery::Staged)
        }
        _ => None,
    }
}

pub(super) fn diff_hint(
    repo: &GitRepoPaths,
    home: &Path,
    ev: &NormalizedEvent,
    scope: &str,
    cmd: &str,
    primary: bool,
) -> Option<String> {
    let scope_kind = delivery(cmd)?;
    if !primary && matches!(scope_kind, Delivery::Staged) {
        return None;
    }
    let status = locales::diff_candidates(&repo.repo_top)?;
    let discovery = match regression::checked(repo, home, scope_kind, &status) {
        Some(regression::CheckResult::Review(note)) => return deliver(repo, home, ev, scope, note),
        Some(regression::CheckResult::Discovery(finding)) => Some(finding),
        None => None,
    };
    if !matches!(scope_kind, Delivery::Staged) {
        let reviews =
            locales::checked_diff(repo, matches!(scope_kind, Delivery::Head), &status.entries);
        if !reviews.is_empty() {
            return first_hint(repo, home, ev, scope, reviews);
        }
    }
    if !primary || scope.len() != 32 || !scope.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let note = discovery?.note();
    let token = blake3::hash(format!("discovery\0{scope}").as_bytes()).to_hex();
    (note.len() <= 360
        && !note.chars().any(char::is_control)
        && !muninn_rules::local_safety::contains_secret(&note)
        && memory::auto::turn::remember_notice(repo, home, &[token.as_str()]))
    .then_some(note)
}

fn first_hint(
    repo: &GitRepoPaths,
    home: &Path,
    ev: &NormalizedEvent,
    scope: &str,
    reviews: Vec<locales::LocaleReview>,
) -> Option<String> {
    for item in reviews {
        let text = item.summary();
        if text.len() <= 360 && !muninn_rules::local_safety::contains_secret(&text) {
            if remember(repo, home, scope, ev, &item.topic()) {
                return Some(text.trim().to_owned());
            }
            // Rechecking the same diff must not cycle through the other half
            // of a rename. A fresh patch can introduce another field.
            if ev.tool_name == "Bash" {
                return None;
            }
        }
    }
    None
}

// Query only the paths of matching rules. Already staged work and untracked
// partners both count. Avoid index refreshes and inherited worktree overrides.
pub(super) fn partners(
    root: &Path,
    shared: &SharedContractManifest,
    private: &PrivateImmunityStore,
    paths: &[String],
) -> Option<Vec<String>> {
    let mut names = BTreeSet::new();
    for tw in &shared.twins {
        if anchor_matches_any_path(&tw.anchor, paths)
            || tw.sync.iter().any(|s| anchor_matches_any_path(s, paths))
        {
            names.insert(tw.anchor.as_str());
            names.extend(tw.sync.iter().map(String::as_str));
        }
    }
    for a in &private.antibodies {
        if a.retired || a.category != AntibodyCategory::ForgottenTwin {
            continue;
        }
        if let Some(peer) = &a.twin_partner {
            if paths.contains(&a.anchor_file) || paths.contains(peer) {
                names.insert(a.anchor_file.as_str());
                names.insert(peer);
            }
        }
    }
    if names.is_empty() || names.len() > 128 || !locales::status_without_filters(root) {
        return None;
    }
    let mut cmd = locales::local_git(root);
    cmd.args([
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "-uall",
        "--",
    ]);
    // Git and globset disagree about **, braces and separator matching.
    // Ask Git only for the literal prefix, then apply the contract matcher.
    for pattern in names {
        let prefix = match pattern.find(['*', '?', '[', '{']) {
            Some(i) => pattern[..i].rsplit_once('/').map_or(".", |(d, _)| d),
            None => pattern,
        };
        if prefix == "." {
            cmd.arg(".");
        } else {
            cmd.arg(format!(":(top,literal){prefix}"));
        }
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        out.stdout
            .split(|b| *b == 0)
            .filter_map(|r| std::str::from_utf8(r.get(3..)?).ok().map(str::to_owned))
            .collect(),
    )
}

pub(super) fn workflow_twins(
    repo: &GitRepoPaths,
    home: &Path,
    scope: &str,
    paths: &[PathBuf],
    ev: &NormalizedEvent,
) -> Option<String> {
    let shared = SharedContractManifest::load(&repo.repo_top).ok()?;
    if shared.twins.is_empty() {
        return None;
    }
    let rel: Vec<_> = paths
        .iter()
        .filter_map(|p| {
            p.strip_prefix(&repo.repo_top)
                .ok()?
                .to_str()
                .map(|s| s.replace('\\', "/"))
        })
        .collect();
    let dirty = partners(
        &repo.repo_top,
        &shared,
        &PrivateImmunityStore::default(),
        &rel,
    )?
    .into_iter()
    .collect();
    let eligible = eligibility::eligible(repo, paths.to_vec())
        .iter()
        .map(|p| repo_relative_path(repo, p))
        .collect();
    for tw in &shared.twins {
        let Some((file, missing)) = tw.missing(&eligible, &dirty) else {
            continue;
        };
        // Only surface paths. Free-form reasons and file contents stay private.
        let peer = missing.join(", ");
        let text = format!("? project pairing · {file} changed · review {peer}");
        if text.len() <= 360
            && !text.chars().any(char::is_control)
            && !muninn_rules::local_safety::contains_secret(&text)
            && remember(repo, home, scope, ev, &format!("twin:{}", tw.anchor))
        {
            return Some(text);
        }
    }
    None
}
