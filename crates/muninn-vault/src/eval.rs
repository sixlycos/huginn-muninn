#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::time::Instant;

use anyhow::Result;
use muninn_protocol::HarnessKind;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::firewall::VaultPolicy;
use crate::hooks::{build_session_start_capsule, match_pre_invocation_topic};
use crate::index::ProjectIndex;
use crate::resolver::{ProjectLifecycle, ProjectsRegistry};
use crate::store::{list_all_project_dirs, list_non_private_project_dirs};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultEvalReport {
    pub total_projects_audited: usize,
    pub total_cards_scanned: usize,
    pub active_cards_count: usize,
    pub quarantined_stale_cards_count: usize,
    /// Three-harness (`Claude` + `Codex` + `Antigravity`) startup recognition & O(1) budget compliance
    pub startup_trials: usize,
    pub startup_hits: usize,
    pub startup_hit_rate_pct: f64,
    pub max_startup_chars: usize,
    pub startup_budget_limit_chars: usize,
    /// Colloquial/jargon + Hold-out unseen prompt recall & historical `search.log` replay
    pub synonym_recall_trials: usize,
    pub synonym_recall_hits: usize,
    pub synonym_recall_rate_pct: f64,
    pub holdout_recall_trials: usize,
    pub holdout_recall_hits: usize,
    pub holdout_recall_rate_pct: f64,
    pub historical_search_log_replayed: usize,
    pub historical_search_log_hits: usize,
    /// Cross-project & cross-stack false trigger rate (must be 0.0%)
    pub cross_project_trials: usize,
    pub cross_project_false_triggers: usize,
    pub cross_project_bleed_rate_pct: f64,
    /// In-repo developer coding & stack-trace false trigger rate (must be 0.0%)
    pub in_repo_noise_trials: usize,
    pub in_repo_noise_false_triggers: usize,
    pub in_repo_noise_rate_pct: f64,
    /// Stale superseded decision pollution rate (must be 0.0%)
    pub stale_cluster_trials: usize,
    pub stale_cluster_pollutions: usize,
    pub stale_pollution_rate_pct: f64,
    /// Privacy zero-leakage across all capsules
    pub privacy_leak_incidents: usize,
    /// In-process engine latency P50 / P95 in milliseconds
    pub session_start_p50_ms: f64,
    pub session_start_p95_ms: f64,
    pub pre_invocation_p50_ms: f64,
    pub pre_invocation_p95_ms: f64,
    /// Weekly token economy delta
    pub legacy_avg_opening_tokens: usize,
    pub unified_avg_opening_tokens: usize,
    pub estimated_weekly_tokens_saved: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EvalRecallCase {
    project: String,
    prompt: String,
    #[serde(default)]
    expected_any: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EvalDevNoiseCase {
    project: String,
    prompt: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EvalStaleCheck {
    project: String,
    query: String,
    #[serde(default)]
    forbidden: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EvalCasesConfig {
    #[serde(default)]
    synonym_cases: Vec<EvalRecallCase>,
    #[serde(default)]
    holdout_cases: Vec<EvalRecallCase>,
    #[serde(default)]
    negative_prompts: Vec<String>,
    #[serde(default)]
    in_repo_dev_prompts: Vec<EvalDevNoiseCase>,
    #[serde(default)]
    stale_checks: Vec<EvalStaleCheck>,
}

fn load_eval_cases(
    vault_root: &Path,
    reg: &ProjectsRegistry,
    policy: &VaultPolicy,
) -> EvalCasesConfig {
    let cases_path = vault_root.join(".config/eval_cases.json");
    if let Ok(raw) = fs::read_to_string(&cases_path) {
        if let Ok(parsed) = serde_json::from_str::<EvalCasesConfig>(&raw) {
            return parsed;
        }
    }

    // Generic fallback suite when no local `.config/eval_cases.json` is configured.
    let mut cfg = EvalCasesConfig {
        negative_prompts: vec![
            "How should we configure billing, pricing tiers, and SEO metadata for this Rust crate?"
                .to_string(),
            "cargo test --workspace --locked failed with a borrow checker error".to_string(),
            "Check subscription funnel conversion rates and ad spend".to_string(),
            "How do I configure WAF rules and CDN caching headers?".to_string(),
        ],
        ..EvalCasesConfig::default()
    };

    for ent in &reg.projects {
        if reg.lifecycle_for_dir(&ent.dir, policy) != ProjectLifecycle::Active {
            continue;
        }
        cfg.in_repo_dev_prompts.push(EvalDevNoiseCase {
            project: ent.dir.clone(),
            prompt:
                "Fix the TypeScript type error on line 42 of src/lib/utils.ts and run unit tests"
                    .to_string(),
        });
        cfg.in_repo_dev_prompts.push(EvalDevNoiseCase {
            project: ent.dir.clone(),
            prompt: "TypeError: Cannot read properties of undefined (reading status) at handler (src/api/route.ts:88:12)"
                .to_string(),
        });
    }

    cfg
}

/// Pure read-only offline replay benchmark over the active Markdown vault corpus (`0` mutations to `vault_root`).
/// Loads project-specific recall/stale suites from `<vault_root>/.config/eval_cases.json` when present.
pub fn run_vault_corpus_eval(vault_root: &Path) -> Result<VaultEvalReport> {
    let run_nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let policy = VaultPolicy::load_cached(Some(vault_root));
    let reg = ProjectsRegistry::load_cached(vault_root);
    let eval_cases = load_eval_cases(vault_root, &reg, &policy);
    let all_dirs = list_all_project_dirs(vault_root);
    let non_priv_dirs = list_non_private_project_dirs(vault_root, &reg, &policy);

    let mut total_cards_scanned = 0usize;
    let mut active_cards_count = 0usize;
    let mut quarantined_stale_cards_count = 0usize;

    for d in &non_priv_dirs {
        let idx = ProjectIndex::load_or_build_arc(vault_root, d);
        total_cards_scanned += idx.cards.len();
        let act = idx.active_cards().count();
        active_cards_count += act;
        quarantined_stale_cards_count += idx.cards.len().saturating_sub(act);
    }

    // 1. 3-Harness SessionStart replay across all configured projects with valid paths
    let mut startup_trials = 0usize;
    let mut startup_hits = 0usize;
    let mut max_startup_chars = 0usize;
    let mut privacy_leak_incidents = 0usize;
    let mut ss_latencies = Vec::new();
    let mut legacy_total_bytes = 0usize;
    let mut active_proj_count = 0usize;
    let mut unified_total_chars = 0usize;

    for ent in &reg.projects {
        let Some(p_str) = ent.path.as_deref() else {
            continue;
        };
        let cwd = Path::new(p_str);
        if !cwd.exists() {
            continue;
        }
        let lc = reg.lifecycle_for_dir(&ent.dir, &policy);
        let mem_md = vault_root.join("projects").join(&ent.dir).join("MEMORY.md");
        if lc == ProjectLifecycle::Active {
            if let Ok(raw) = fs::read_to_string(&mem_md) {
                legacy_total_bytes += raw.len();
                active_proj_count += 1;
            }
        }

        for harness in [
            HarnessKind::Antigravity,
            HarnessKind::Codex,
            HarnessKind::Claude,
        ] {
            let t0 = Instant::now();
            let cap_opt = build_session_start_capsule(vault_root, cwd, harness);
            ss_latencies.push(t0.elapsed().as_secs_f64() * 1000.0);

            startup_trials += 1;
            if let Some(text) = cap_opt {
                let chars = text.chars().count();
                if chars > max_startup_chars {
                    max_startup_chars = chars;
                }
                if lc == ProjectLifecycle::Active {
                    unified_total_chars += chars;
                }
                if policy.contains_banned_word(&text) {
                    privacy_leak_incidents += 1;
                }
                let recognized = match lc {
                    ProjectLifecycle::Retired => text.contains("停用") && chars <= 400,
                    ProjectLifecycle::Private => {
                        text.contains("隐私隔离") && !policy.contains_banned_word(&text)
                    }
                    ProjectLifecycle::Paused => text.contains(&ent.dir) && chars <= 3200,
                    ProjectLifecycle::Outer => text.contains("记忆已连接") && chars <= 3200,
                    ProjectLifecycle::Active => text.contains(&ent.dir) && chars <= 3200,
                };
                if recognized {
                    startup_hits += 1;
                }
            }
        }
    }

    // 2A. Colloquial / jargon synonym recall replay + PreInvocation latency
    let mut synonym_recall_trials = 0usize;
    let mut synonym_recall_hits = 0usize;
    let mut pi_latencies = Vec::new();

    for (idx_i, case) in eval_cases.synonym_cases.iter().enumerate() {
        let Some(ent) = reg.projects.iter().find(|e| e.dir == case.project) else {
            continue;
        };
        let Some(p_str) = ent.path.as_deref() else {
            continue;
        };
        let cwd = Path::new(p_str);
        if !cwd.exists() {
            continue;
        }
        let _ = ProjectIndex::load_or_build_arc(vault_root, &case.project);

        let payload = json!({
            "invocationNum": 0,
            "prompt": case.prompt,
            "lastUserInput": case.prompt,
        });
        let sid = format!("eval-syn-{run_nonce}-{idx_i}");
        let t0 = Instant::now();
        let recalled =
            match_pre_invocation_topic(vault_root, cwd, HarnessKind::Antigravity, &sid, &payload)
                .unwrap_or_default();
        pi_latencies.push(t0.elapsed().as_secs_f64() * 1000.0);

        synonym_recall_trials += 1;
        if case
            .expected_any
            .iter()
            .any(|kw| recalled.contains(kw.as_str()))
        {
            synonym_recall_hits += 1;
        }
    }

    // 2B. Hold-out Out-of-Distribution prompts (not in configured terminology aliases)
    let mut holdout_recall_trials = 0usize;
    let mut holdout_recall_hits = 0usize;
    for (idx_i, case) in eval_cases.holdout_cases.iter().enumerate() {
        let Some(ent) = reg.projects.iter().find(|e| e.dir == case.project) else {
            continue;
        };
        let Some(p_str) = ent.path.as_deref() else {
            continue;
        };
        let cwd = Path::new(p_str);
        if !cwd.exists() {
            continue;
        }
        let payload = json!({
            "invocationNum": 0,
            "prompt": case.prompt,
            "lastUserInput": case.prompt,
        });
        let sid = format!("eval-holdout-{run_nonce}-{idx_i}");
        let recalled =
            match_pre_invocation_topic(vault_root, cwd, HarnessKind::Codex, &sid, &payload)
                .unwrap_or_default();
        holdout_recall_trials += 1;
        if case
            .expected_any
            .iter()
            .any(|kw| recalled.contains(kw.as_str()))
        {
            holdout_recall_hits += 1;
        }
    }

    // 3. Replay historical queries from `.config/search.log`
    let mut historical_search_log_replayed = 0usize;
    let mut historical_search_log_hits = 0usize;
    let search_log_p = vault_root.join(".config/search.log");
    if let Ok(raw_log) = fs::read_to_string(&search_log_p) {
        for line in raw_log.lines().rev().take(60) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (q, proj_hint) = if trimmed.starts_with('{') {
                let Some(obj) = serde_json::from_str::<serde_json::Value>(trimmed).ok() else {
                    continue;
                };
                let Some(q_str) = obj
                    .get("query")
                    .or_else(|| obj.get("q"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| s.chars().count() >= 2)
                else {
                    continue;
                };
                let ph = obj
                    .get("project")
                    .and_then(|v| v.as_str())
                    .and_then(|p| reg.find_by_dir_or_name(p, &policy))
                    .filter(|r| r.lifecycle != ProjectLifecycle::Private)
                    .map(|r| r.dir);
                (q_str.to_string(), ph)
            } else {
                let cols: Vec<&str> = trimmed.split('\t').collect();
                if cols.len() < 3 {
                    continue;
                }
                let q_str = cols[1].trim();
                if q_str.chars().count() < 2 || q_str.contains("不存在的词") {
                    continue;
                }
                let ph = cols.get(3).and_then(|p| {
                    p.strip_prefix("projects/")
                        .and_then(|rest| rest.split('/').next())
                        .filter(|d| {
                            *d != "-"
                                && reg.lifecycle_for_dir(d, &policy) != ProjectLifecycle::Private
                        })
                        .map(str::to_string)
                });
                (q_str.to_string(), ph)
            };
            historical_search_log_replayed += 1;
            if let Ok(hits) = crate::store::search_vault(vault_root, proj_hint.as_deref(), &q, 3) {
                if !hits.is_empty() {
                    historical_search_log_hits += 1;
                }
            }
        }
    }

    // 4A. Cross-project & cross-stack negative bleed trials (must be 0 false triggers!)
    let unmapped_cwd = Path::new("/tmp");
    let mut cross_project_trials = 0usize;
    let mut cross_project_false_triggers = 0usize;
    for (idx_i, np) in eval_cases.negative_prompts.iter().enumerate() {
        cross_project_trials += 1;
        let payload = json!({ "invocationNum": 0, "prompt": np });
        let sid = format!("eval-cross-neg-{run_nonce}-{idx_i}");
        if match_pre_invocation_topic(
            vault_root,
            unmapped_cwd,
            HarnessKind::Claude,
            &sid,
            &payload,
        )
        .is_some()
        {
            cross_project_false_triggers += 1;
        }
    }

    // 4B. In-Repo coding / bugfix / stacktrace negative noise trials inside active repos (must be 0.0%!)
    let mut in_repo_noise_trials = 0usize;
    let mut in_repo_noise_false_triggers = 0usize;
    for (idx_i, case) in eval_cases.in_repo_dev_prompts.iter().enumerate() {
        let Some(ent) = reg.projects.iter().find(|e| e.dir == case.project) else {
            continue;
        };
        let Some(p_str) = ent.path.as_deref() else {
            continue;
        };
        let cwd = Path::new(p_str);
        if !cwd.exists() {
            continue;
        }
        in_repo_noise_trials += 1;
        let payload = json!({
            "invocationNum": 0,
            "prompt": case.prompt,
            "lastUserInput": case.prompt,
        });
        let sid = format!("eval-inrepo-neg-{run_nonce}-{idx_i}");
        if match_pre_invocation_topic(vault_root, cwd, HarnessKind::Codex, &sid, &payload).is_some()
        {
            in_repo_noise_false_triggers += 1;
        }
    }

    // 5. Stale superseded decision pollution audit across BOTH `search_vault` AND `PreInvocation` (must be 0%!)
    let mut stale_cluster_trials = 0usize;
    let mut stale_cluster_pollutions = 0usize;
    for (idx_i, check) in eval_cases.stale_checks.iter().enumerate() {
        stale_cluster_trials += 1;
        let hits = crate::store::search_vault(vault_root, Some(&check.project), &check.query, 5)?;
        let mut dumped = serde_json::to_string(&hits).unwrap_or_default();
        if let Some(p_str) = reg
            .projects
            .iter()
            .find(|e| e.dir == check.project)
            .and_then(|e| e.path.as_deref())
        {
            let cwd = Path::new(p_str);
            if cwd.exists() {
                let payload = json!({
                    "invocationNum": 0,
                    "prompt": check.query,
                    "lastUserInput": check.query,
                });
                let sid = format!("eval-stale-{run_nonce}-{idx_i}");
                if let Some(recalled) = match_pre_invocation_topic(
                    vault_root,
                    cwd,
                    HarnessKind::Antigravity,
                    &sid,
                    &payload,
                ) {
                    dumped.push('\n');
                    dumped.push_str(&recalled);
                }
            }
        }
        if check
            .forbidden
            .iter()
            .any(|bad| dumped.contains(bad.as_str()))
        {
            stale_cluster_pollutions += 1;
        }
    }

    ss_latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    pi_latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let avg_legacy_bytes = if active_proj_count > 0 {
        legacy_total_bytes / active_proj_count
    } else {
        30_000
    };
    let avg_unified_chars = if active_proj_count > 0 {
        unified_total_chars / (active_proj_count * 3)
    } else {
        2_500
    };
    let legacy_avg_opening_tokens = (avg_legacy_bytes * 10) / 26;
    let unified_avg_opening_tokens = (avg_unified_chars * 10) / 17;
    let per_session_saved = legacy_avg_opening_tokens.saturating_sub(unified_avg_opening_tokens);
    let estimated_weekly_tokens_saved = (7 * 38_000) + (35 * per_session_saved);

    Ok(VaultEvalReport {
        total_projects_audited: all_dirs.len(),
        total_cards_scanned,
        active_cards_count,
        quarantined_stale_cards_count,
        startup_trials,
        startup_hits,
        startup_hit_rate_pct: pct(startup_hits, startup_trials),
        max_startup_chars,
        startup_budget_limit_chars: 3200,
        synonym_recall_trials,
        synonym_recall_hits,
        synonym_recall_rate_pct: pct(synonym_recall_hits, synonym_recall_trials),
        holdout_recall_trials,
        holdout_recall_hits,
        holdout_recall_rate_pct: pct(holdout_recall_hits, holdout_recall_trials),
        historical_search_log_replayed,
        historical_search_log_hits,
        cross_project_trials,
        cross_project_false_triggers,
        cross_project_bleed_rate_pct: pct(cross_project_false_triggers, cross_project_trials),
        in_repo_noise_trials,
        in_repo_noise_false_triggers,
        in_repo_noise_rate_pct: pct(in_repo_noise_false_triggers, in_repo_noise_trials),
        stale_cluster_trials,
        stale_cluster_pollutions,
        stale_pollution_rate_pct: pct(stale_cluster_pollutions, stale_cluster_trials),
        privacy_leak_incidents,
        session_start_p50_ms: round2(percentile(&ss_latencies, 0.50)),
        session_start_p95_ms: round2(percentile(&ss_latencies, 0.95)),
        pre_invocation_p50_ms: round2(percentile(&pi_latencies, 0.50)),
        pre_invocation_p95_ms: round2(percentile(&pi_latencies, 0.95)),
        legacy_avg_opening_tokens,
        unified_avg_opening_tokens,
        estimated_weekly_tokens_saved,
    })
}

pub fn format_vault_eval_human(r: &VaultEvalReport) -> String {
    format!(
        "=== 雾尼（Muninn）左右脑合体 · 真实记忆库离线回放评测 ===
  • 语料规模             : {} 个项目 | 扫描 {} 张卡片（现行有效 {} 张，自动隔离旧废案 {} 张）
  1. 三端开场认人/接盘率 : {}/{} ({:.1}%) | 最大开场字数 {}/{} 字 (O(1) 恒定预算)
  2. 同义词唤醒 / 留出集 : 同义词 {}/{} ({:.1}%) | 考卷外留出集 {}/{} ({:.1}%) | search.log {}/{}
  3. 跨项串味 / 仓内噪音 : 跨项目 {}/{} ({:.1}%) | 业务仓改代码/报错日志误唤醒 {}/{} ({:.1}%)
  4. 旧废案混入率        : {}/{} ({:.1}%) [上限 = 0.0%]
  5. 隐私禁词外泄次数    : {} 次 [上限 = 0]
  6. 引擎内延迟 (实测)   : SessionStart P50={:.2}ms P95={:.2}ms | PreInvocation P50={:.2}ms P95={:.2}ms
  7. Token 成本与节流    : 单次开场均值 ~{} -> ~{} tokens | 预计每周节省 ~{} tokens（含会话去重 + 砍掉夜间整理员）",
        r.total_projects_audited,
        r.total_cards_scanned,
        r.active_cards_count,
        r.quarantined_stale_cards_count,
        r.startup_hits,
        r.startup_trials,
        r.startup_hit_rate_pct,
        r.max_startup_chars,
        r.startup_budget_limit_chars,
        r.synonym_recall_hits,
        r.synonym_recall_trials,
        r.synonym_recall_rate_pct,
        r.holdout_recall_hits,
        r.holdout_recall_trials,
        r.holdout_recall_rate_pct,
        r.historical_search_log_hits,
        r.historical_search_log_replayed,
        r.cross_project_false_triggers,
        r.cross_project_trials,
        r.cross_project_bleed_rate_pct,
        r.in_repo_noise_false_triggers,
        r.in_repo_noise_trials,
        r.in_repo_noise_rate_pct,
        r.stale_cluster_pollutions,
        r.stale_cluster_trials,
        r.stale_pollution_rate_pct,
        r.privacy_leak_incidents,
        r.session_start_p50_ms,
        r.session_start_p95_ms,
        r.pre_invocation_p50_ms,
        r.pre_invocation_p95_ms,
        r.legacy_avg_opening_tokens,
        r.unified_avg_opening_tokens,
        r.estimated_weekly_tokens_saved,
    )
}

fn pct(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        round2((num as f64) * 100.0 / (den as f64))
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
