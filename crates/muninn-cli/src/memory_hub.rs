#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use muninn_polyglot::fingerprint::extract_fingerprint_cached;
use muninn_protocol::cortex::{
    AtomPayload, AtomScope, MemoryAtom, MutationOp, SlotToken, Stimulus, TraitMask, TRAIT_CARGO,
    TRAIT_CLOUDFLARE, TRAIT_DB_INTEGRATION, TRAIT_ESLINT, TRAIT_I18N_LOCALES, TRAIT_JS_ESM,
    TRAIT_NEXTJS, TRAIT_NODE_TEST, TRAIT_PREVIEW_SCRIPT, TRAIT_PRE_GUARD, TRAIT_PYTEST,
    TRAIT_PYTHON, TRAIT_PY_UNITTEST, TRAIT_RUST, TRAIT_TS, TRAIT_VITEST,
};
use muninn_recorder::git_store::discover_git_repo;
use serde::Serialize;

use crate::cortex::CortexStore;

const STALE_SECS: i64 = 90 * 86_400;

#[derive(Debug, Clone, Serialize)]
pub struct MemoryCardView {
    pub short_id: String,
    pub tier: &'static str,
    pub tier_label: &'static str,
    pub stack_tags: Vec<&'static str>,
    pub trigger_label: String,
    pub action_summary: String,
    pub verified_passes: u32,
    pub rollbacks: u32,
    pub distinct_repos: u32,
    pub last_verified_age_days: i64,
    pub scope_origin: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryInventoryReport {
    pub total_count: usize,
    pub pinned_count: usize,
    pub verified_count: usize,
    pub candidate_count: usize,
    pub cleanup_count: usize,
    pub cards: Vec<MemoryCardView>,
}

pub fn build_inventory(
    ws_root: Option<&Path>,
    muninn_home: &Path,
    query: Option<&str>,
) -> MemoryInventoryReport {
    let now = Utc::now().timestamp();
    let local_dir = ws_root
        .and_then(discover_git_repo)
        .map(|r| r.common_git_dir.join("muninn"));

    let mut cards = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for atom in CortexStore::load_local(local_dir.as_deref()) {
        if seen_ids.insert(atom.id) {
            cards.push(atom_to_card(&atom, "本仓专属", now));
        }
    }
    for atom in CortexStore::load_global(muninn_home) {
        if seen_ids.insert(atom.id) {
            cards.push(atom_to_card(&atom, "跨项目共享", now));
        }
    }

    if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        let q_low = q.to_ascii_lowercase();
        cards.retain(|c| {
            c.short_id.contains(&q_low)
                || c.tier_label.to_ascii_lowercase().contains(&q_low)
                || c.trigger_label.to_ascii_lowercase().contains(&q_low)
                || c.action_summary.to_ascii_lowercase().contains(&q_low)
                || c.stack_tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&q_low))
        });
    }

    // Sort order: Pinned -> Verified -> Candidate -> Cleanup, then by verified_passes desc
    cards.sort_by(|a, b| {
        let rank = |t: &str| match t {
            "pinned" => 0,
            "verified" => 1,
            "candidate" => 2,
            _ => 3,
        };
        rank(a.tier)
            .cmp(&rank(b.tier))
            .then_with(|| b.verified_passes.cmp(&a.verified_passes))
    });

    let pinned_count = cards.iter().filter(|c| c.tier == "pinned").count();
    let verified_count = cards.iter().filter(|c| c.tier == "verified").count();
    let candidate_count = cards.iter().filter(|c| c.tier == "candidate").count();
    let cleanup_count = cards.iter().filter(|c| c.tier == "cleanup").count();

    MemoryInventoryReport {
        total_count: cards.len(),
        pinned_count,
        verified_count,
        candidate_count,
        cleanup_count,
        cards,
    }
}

fn atom_to_card(atom: &MemoryAtom, scope_origin: &'static str, now: i64) -> MemoryCardView {
    let short_id = hex_prefix(&atom.id);
    let age_secs = if atom.vitality.last_verified_at > 0 {
        (now - atom.vitality.last_verified_at).max(0)
    } else {
        0
    };
    let is_stale = atom.vitality.last_verified_at > 0 && age_secs > STALE_SECS;

    let (tier, tier_label) = match atom.scope {
        AtomScope::Pinned => ("pinned", "已钉死铁律"),
        AtomScope::Quarantined => ("cleanup", "冲突已隔离（建议清理）"),
        _ if is_stale => ("cleanup", "超90天未用（建议清理）"),
        AtomScope::GlobalVerified => ("verified", "跨站主力（多仓已验）"),
        AtomScope::LocalOnly => ("verified", "本仓已验专属经验"),
        AtomScope::GlobalCandidate => ("candidate", "新晋观察（带回退保护）"),
    };

    let stack_tags = decode_trait_tags(atom.gate.req_traits);
    let trigger_label = match &atom.stimulus {
        Stimulus::PipelineIntent(intent) => match intent.as_str() {
            "check" => "执行静态检查时".to_string(),
            "test" => "执行测试 / 完工终检时".to_string(),
            "build" => "执行项目构建打包时".to_string(),
            "preview" => "启动本地预览服务时".to_string(),
            "ship_dry" => "执行上线前预检时".to_string(),
            _ => "自动管线触发时".to_string(),
        },
        Stimulus::FailureSignature { tool, pattern } => {
            format!("当 `{tool}` 报错命中 `{pattern}` 时")
        }
    };

    let action_summary = match &atom.payload {
        AtomPayload::PipelineGene(op) => describe_mutation_op(op),
        AtomPayload::PitfallPrescription { hint, fix_hint } => match fix_hint {
            Some(fx) if !fx.is_empty() => format!("{hint}（处方：{fx}）"),
            _ => hint.clone(),
        },
    };

    MemoryCardView {
        short_id,
        tier,
        tier_label,
        stack_tags,
        trigger_label,
        action_summary,
        verified_passes: atom.vitality.alpha.saturating_sub(1),
        rollbacks: atom.vitality.beta.saturating_sub(1),
        distinct_repos: atom.vitality.repo_bloom.count_ones().max(1),
        last_verified_age_days: age_secs / 86_400,
        scope_origin,
    }
}

fn describe_mutation_op(op: &MutationOp) -> String {
    let render_slots = |slots: &[SlotToken]| -> String {
        slots
            .iter()
            .map(|s| match s {
                SlotToken::Lit(v) => v.clone(),
                SlotToken::LocalBin(k) => format!("<项目本地:{k}>"),
                SlotToken::ZonePkgName => "<当前子包>".to_string(),
                SlotToken::ZoneRelRoot => "<当前子目录>".to_string(),
                SlotToken::AffectedTargets => "<受影响测试集>".to_string(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };

    match op {
        MutationOp::PatchArgs {
            tool,
            add,
            integration_only,
            ..
        } => {
            let scope = if *integration_only {
                "（仅数据库集成测试）"
            } else {
                ""
            };
            format!("为 `{tool}` 自动补齐参数 `{}`{scope}", render_slots(add))
        }
        MutationOp::SetEnv { tool, key, value } => {
            format!("运行 `{tool}` 时自动注入环境变量 `{key}={value}`")
        }
        MutationOp::WrapRunner { tool, prefix } => {
            format!("使用 `{}` 包装运行 `{tool}`", render_slots(prefix))
        }
        MutationOp::InjectPreStage { program, args, .. } => {
            format!("前置自动执行 `{program} {}`", render_slots(args))
        }
        MutationOp::OverrideCommand { program, args, .. } => {
            format!("升级命令为 `{program} {}`", render_slots(args))
        }
        MutationOp::EnforceNonInteractive {
            tool, add_flags, ..
        } => {
            format!(
                "防止 `{tool}` 卡在交互等待界面，自动注入 `{}`",
                add_flags.join(" ")
            )
        }
    }
}

fn decode_trait_tags(mask: TraitMask) -> Vec<&'static str> {
    let table: &[(TraitMask, &str)] = &[
        (TRAIT_NEXTJS, "Next.js"),
        (TRAIT_CLOUDFLARE, "Cloudflare"),
        (TRAIT_VITEST, "Vitest"),
        (TRAIT_NODE_TEST, "Node原生测试"),
        (TRAIT_ESLINT, "ESLint"),
        (TRAIT_TS, "TypeScript"),
        (TRAIT_JS_ESM, "ESM轻静态站"),
        (TRAIT_I18N_LOCALES, "多语言站点"),
        (TRAIT_DB_INTEGRATION, "数据库集成"),
        (TRAIT_PRE_GUARD, "带前置守卫"),
        (TRAIT_PREVIEW_SCRIPT, "本地预览脚本"),
        (TRAIT_PYTHON, "Python"),
        (TRAIT_PY_UNITTEST, "unittest"),
        (TRAIT_PYTEST, "pytest"),
        (TRAIT_RUST, "Rust"),
        (TRAIT_CARGO, "Cargo"),
    ];
    let mut tags: Vec<&'static str> = table
        .iter()
        .filter_map(|(bit, name)| ((mask & *bit) != 0).then_some(*name))
        .collect();
    if tags.is_empty() {
        tags.push("全项目通用");
    }
    tags
}

fn hex_prefix(id: &[u8; 16]) -> String {
    id[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// CLI entry point: `muninn cortex [list|search <q>|pin <id>|drop <id>|prune|dashboard <file.html>] [--json]`
pub fn handle_cortex_cli(ws_root: &Path, muninn_home: &Path, args: &[String]) -> Result<i32> {
    let as_json = args.iter().any(|a| a == "--json");
    let clean_args: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "--json")
        .collect();
    let sub = clean_args.first().copied().unwrap_or("list");

    let local_dir = discover_git_repo(ws_root).map(|r| r.common_git_dir.join("muninn"));

    match sub {
        "list" | "ls" => {
            let q = clean_args.get(1).copied();
            let rep = build_inventory(Some(ws_root), muninn_home, q);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!("{}", format_inventory_human(&rep));
            }
            Ok(0)
        }
        "search" | "find" => {
            let q = clean_args.get(1..).map(|s| s.join(" ")).unwrap_or_default();
            let rep = build_inventory(Some(ws_root), muninn_home, Some(&q));
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!("{}", format_inventory_human(&rep));
            }
            Ok(0)
        }
        "pin" => {
            let prefix = clean_args
                .get(1)
                .context("用法: muninn cortex pin <记忆短编号>")?;
            let count = CortexStore::pin_by_prefix(muninn_home, local_dir.as_deref(), prefix)?;
            println!("已将 {count} 条记忆钉为长期铁律（永不自动衰减淘汰）。");
            Ok(0)
        }
        "drop" | "rm" | "delete" => {
            let prefix = clean_args
                .get(1)
                .context("用法: muninn cortex drop <记忆短编号>")?;
            let removed = CortexStore::delete_by_prefix(muninn_home, local_dir.as_deref(), prefix)?;
            println!("已删除 {removed} 条匹配 `{prefix}` 的记忆。");
            Ok(0)
        }
        "prune" | "clean" => {
            let now = Utc::now().timestamp();
            let pruned = CortexStore::prune_quarantined_and_stale(
                muninn_home,
                local_dir.as_deref(),
                now,
                STALE_SECS,
            )?;
            println!("盘点清理完成：已移除 {pruned} 条冲突隔离或超 90 天未命中的陈旧记忆。");
            Ok(0)
        }
        "dashboard" | "html" => {
            let out_path = clean_args
                .get(1)
                .context("用法: muninn cortex dashboard <输出路径.html>")?;
            let rep = build_inventory(Some(ws_root), muninn_home, None);
            let html = render_inventory_dashboard_html(&rep, Some(ws_root));
            fs::write(out_path, html)?;
            println!("已导出可视化记忆盘点与整理看板：{}", out_path);
            Ok(0)
        }
        "-h" | "--help" => {
            println!(
                "muninn cortex — 跨项目记忆随时召回、盘点与整理中心\n\n用法:\n  muninn cortex [list] [--json]          盘点全部记忆（按铁律/主力/观察/待清理分档）\n  muninn cortex search <关键词>          按技术栈、场景或报错词即时召回记忆\n  muninn cortex pin <短编号>             将某条高价值记忆钉为长期铁律\n  muninn cortex drop <短编号>            手动删除指定记忆\n  muninn cortex prune                    一键清理所有冲突已隔离及超90天未用的旧记忆\n  muninn cortex dashboard <FILE.html>    导出交互式可视化记忆盘点网页"
            );
            Ok(0)
        }
        other => bail!("未知 cortex 子命令 `{other}`，运行 `muninn cortex --help` 查看说明"),
    }
}

pub fn format_inventory_human(rep: &MemoryInventoryReport) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Muninn 记忆盘点总览 · 共 {} 条（铁律 {} · 跨站主力 {} · 新晋观察 {} · 待清理 {}）",
        rep.total_count,
        rep.pinned_count,
        rep.verified_count,
        rep.candidate_count,
        rep.cleanup_count
    ));
    if rep.cards.is_empty() {
        lines.push("  （当前无匹配记忆）".to_string());
        return lines.join("\n");
    }
    for c in &rep.cards {
        lines.push(format!(
            "  [#{:<8} · {}] [{}] {} => {} (验证 {} 次 / 回退 {} 次 · 覆盖 {} 仓)",
            c.short_id,
            c.tier_label,
            c.stack_tags.join(" + "),
            c.trigger_label,
            c.action_summary,
            c.verified_passes,
            c.rollbacks,
            c.distinct_repos
        ));
    }
    lines.join("\n")
}

fn html_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn render_inventory_dashboard_html(
    rep: &MemoryInventoryReport,
    ws_root: Option<&Path>,
) -> String {
    let current_stack = html_escape(
        &ws_root
            .map(|r| {
                let (ctx, _) = extract_fingerprint_cached(r, None);
                decode_trait_tags(ctx.traits).join(" · ")
            })
            .unwrap_or_else(|| "全局视角".to_string()),
    );
    let cards_json = serde_json::to_string(&rep.cards)
        .unwrap_or_else(|_| "[]".to_string())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e");

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'" />
<title>Muninn 跨项目记忆盘点与整理台</title>
<style>
  * {{ box-sizing: border-box; }}
  html, body {{
    margin: 0;
    padding: 0;
    width: 100%;
    font-family: var(--font-sans, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
    background: var(--background, #ffffff);
    color: var(--foreground, #171717);
    line-height: 1.5;
  }}
  .stack {{
    display: flex;
    flex-direction: column;
    gap: 12px;
    width: 100%;
  }}
  .panel {{
    background: var(--card, #f8fafc);
    color: var(--card-foreground, #171717);
    border: 1px solid var(--border, #e2e8f0);
    border-radius: var(--radius, 10px);
    padding: 16px 18px;
  }}
  .top-row {{
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    margin-bottom: 14px;
  }}
  .title {{ font-size: 16px; font-weight: 700; margin: 0; }}
  .sub {{ font-size: 12px; color: var(--muted-foreground, #64748b); }}
  .kpi-grid {{
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(125px, 1fr));
    gap: 10px;
    margin-bottom: 14px;
  }}
  .kpi {{
    background: var(--background, #ffffff);
    border: 1px solid var(--border, #e2e8f0);
    border-radius: var(--radius, 8px);
    padding: 10px 12px;
  }}
  .kpi-num {{ font-size: 20px; font-weight: 700; }}
  .kpi-lbl {{ font-size: 12px; color: var(--muted-foreground, #64748b); }}
  .toolbar {{
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin-bottom: 14px;
  }}
  .search {{
    flex: 1 1 220px;
    padding: 7px 11px;
    border: 1px solid var(--border, #cbd5e1);
    border-radius: var(--radius, 8px);
    background: var(--background, #ffffff);
    color: var(--foreground, #171717);
    font-size: 13px;
  }}
  .tab {{
    padding: 6px 11px;
    border: 1px solid var(--border, #cbd5e1);
    border-radius: var(--radius, 8px);
    background: var(--background, #ffffff);
    color: var(--foreground, #171717);
    font-size: 12px;
    cursor: pointer;
  }}
  .tab.active {{
    background: var(--primary, #1e293b);
    color: var(--primary-foreground, #ffffff);
    border-color: var(--primary, #1e293b);
  }}
  .list {{ display: flex; flex-direction: column; gap: 10px; }}
  .card {{
    background: var(--background, #ffffff);
    border: 1px solid var(--border, #e2e8f0);
    border-radius: var(--radius, 8px);
    padding: 12px 14px;
  }}
  .card-head {{
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    margin-bottom: 6px;
  }}
  .badges {{ display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }}
  .badge {{
    font-size: 11px;
    padding: 2px 8px;
    border-radius: 999px;
    font-weight: 600;
    border: 1px solid var(--border, #e2e8f0);
  }}
  .b-pinned {{ background: #fef3c7; color: #92400e; border-color: #fde68a; }}
  .b-verified {{ background: #dcfce7; color: #166534; border-color: #bbf7d0; }}
  .b-candidate {{ background: #e0f2fe; color: #075985; border-color: #bae6fd; }}
  .b-cleanup {{ background: #fee2e2; color: #991b1b; border-color: #fecaca; }}
  .tag {{
    font-size: 11px;
    padding: 1px 7px;
    border-radius: 6px;
    background: var(--muted, #f1f5f9);
    color: var(--muted-foreground, #475569);
  }}
  .action-text {{ font-size: 13.5px; font-weight: 600; margin: 4px 0; }}
  .meta {{
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--muted-foreground, #64748b);
  }}
  .btns {{ display: flex; gap: 6px; }}
  .mini-btn {{
    padding: 3px 9px;
    font-size: 11px;
    border-radius: 6px;
    border: 1px solid var(--border, #cbd5e1);
    background: var(--card, #f8fafc);
    color: var(--foreground, #171717);
    cursor: pointer;
  }}
  .mini-btn:hover {{
    background: var(--accent, #e2e8f0);
    color: var(--accent-foreground, #0f172a);
  }}
  .toast {{
    margin-top: 10px;
    padding: 9px 12px;
    border-radius: 8px;
    background: var(--muted, #f1f5f9);
    font-family: var(--font-mono, monospace);
    font-size: 12px;
    display: none;
  }}
</style>
</head>
<body>
<div class="stack">
<div class="panel">
  <div class="top-row">
    <div>
      <h2 class="title">Muninn 跨项目记忆随时召回与盘点整理台</h2>
      <div class="sub">当前识别环境：{current_stack} · 自动脱敏零私货 · 直接对 AI 说“钉死 #编号”或“清理待清理记忆”即可落盘</div>
    </div>
  </div>
  <div class="kpi-grid" style="margin-bottom:0">
    <div class="kpi"><div class="kpi-num" id="k-all">{total}</div><div class="kpi-lbl">全部跨站/本仓记忆</div></div>
    <div class="kpi"><div class="kpi-num" id="k-pin">{pinned}</div><div class="kpi-lbl">已钉死长期铁律</div></div>
    <div class="kpi"><div class="kpi-num" id="k-ver">{verified}</div><div class="kpi-lbl">多仓/本仓主力记忆</div></div>
    <div class="kpi"><div class="kpi-num" id="k-cand">{candidate}</div><div class="kpi-lbl">新晋观察（带回退保护）</div></div>
    <div class="kpi"><div class="kpi-num" id="k-clean">{cleanup}</div><div class="kpi-lbl">隔离/过期建议清理</div></div>
  </div>
</div>
<div class="panel">
  <div class="toolbar">
    <input id="q" class="search" placeholder="即时召回：搜 Next.js / 多语言 / 锁库 / 预览 / Cloudflare / Rust..." />
    <button class="tab active" data-tier="all">全部</button>
    <button class="tab" data-tier="pinned">铁律</button>
    <button class="tab" data-tier="verified">跨站主力</button>
    <button class="tab" data-tier="candidate">观察中</button>
    <button class="tab" data-tier="cleanup">待清理</button>
  </div>
  <div id="list" class="list"></div>
  <div id="toast" class="toast"></div>
</div>
</div>
<script>
const INITIAL = {cards_json};
let items = INITIAL.map(x => Object.assign({{}}, x));
let activeTier = 'all';
const listEl = document.getElementById('list');
const qEl = document.getElementById('q');
const toastEl = document.getElementById('toast');

function esc(s) {{
  return String(s ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}}

function badgeClass(t) {{
  if (t === 'pinned') return 'b-pinned';
  if (t === 'verified') return 'b-verified';
  if (t === 'candidate') return 'b-candidate';
  return 'b-cleanup';
}}

function showNote(msg) {{
  toastEl.style.display = 'block';
  toastEl.textContent = msg;
}}

function render() {{
  const kw = qEl.value.trim().toLowerCase();
  const filtered = items.filter(it => {{
    if (activeTier !== 'all' && it.tier !== activeTier) return false;
    if (!kw) return true;
    const blob = (it.short_id + ' ' + it.tier_label + ' ' + it.stack_tags.join(' ') + ' ' + it.trigger_label + ' ' + it.action_summary).toLowerCase();
    return blob.includes(kw);
  }});
  document.getElementById('k-all').textContent = items.length;
  document.getElementById('k-pin').textContent = items.filter(x => x.tier === 'pinned').length;
  document.getElementById('k-ver').textContent = items.filter(x => x.tier === 'verified').length;
  document.getElementById('k-cand').textContent = items.filter(x => x.tier === 'candidate').length;
  document.getElementById('k-clean').textContent = items.filter(x => x.tier === 'cleanup').length;

  if (!filtered.length) {{
    listEl.innerHTML = '<div class="card"><div class="sub">没有匹配的记忆条目</div></div>';
    return;
  }}
  listEl.innerHTML = filtered.map(it => `
    <div class="card">
      <div class="card-head">
        <div class="badges">
          <span class="badge ${{badgeClass(it.tier)}}">${{esc(it.tier_label)}}</span>
          <span class="tag">#${{esc(it.short_id)}}</span>
          ${{it.stack_tags.map(t => `<span class="tag">${{esc(t)}}</span>`).join('')}}
        </div>
        <span class="sub">${{esc(it.scope_origin)}} · 已覆盖 ${{Number(it.distinct_repos) || 1}} 个项目</span>
      </div>
      <div class="sub">${{esc(it.trigger_label)}}</div>
      <div class="action-text">${{esc(it.action_summary)}}</div>
      <div class="meta">
        <span>实战绿灯 ${{Number(it.verified_passes) || 0}} 次 · 自动回退 ${{Number(it.rollbacks) || 0}} 次</span>
        <div class="btns">
          ${{it.tier !== 'cleanup' ? `<button class="mini-btn" data-act="pin" data-id="${{esc(it.short_id)}}">钉为铁律</button>` : ''}}
          <button class="mini-btn" data-act="drop" data-id="${{esc(it.short_id)}}">归档移除</button>
        </div>
      </div>
    </div>
  `).join('');
  listEl.querySelectorAll('.mini-btn').forEach(btn => {{
    btn.addEventListener('click', () => {{
      const id = btn.getAttribute('data-id') || '';
      if (btn.getAttribute('data-act') === 'pin') window.pinItem(id);
      else window.dropItem(id);
    }});
  }});
}}

window.pinItem = function(id) {{
  const t = items.find(x => x.short_id === id);
  if (t) {{ t.tier = 'pinned'; t.tier_label = '已钉死铁律'; render(); }}
  showNote('预览已置顶 #' + id + '；直接告诉 AI「把记忆 #' + id + ' 钉为铁律」即可同步落盘（底层执行 muninn cortex pin ' + id + '）');
}};

window.dropItem = function(id) {{
  items = items.filter(x => x.short_id !== id);
  render();
  showNote('预览已移除 #' + id + '；直接告诉 AI「删掉记忆 #' + id + '」或「清理待清理记忆」即可落盘（底层执行 muninn cortex drop ' + id + '）');
}};

document.querySelectorAll('.tab').forEach(btn => {{
  btn.addEventListener('click', () => {{
    document.querySelectorAll('.tab').forEach(b => b.classList.remove('active'));
    btn.classList.add('active');
    activeTier = btn.dataset.tier;
    render();
  }});
}});
qEl.addEventListener('input', render);
render();
</script>
</body>
</html>"#,
        current_stack = current_stack,
        total = rep.total_count,
        pinned = rep.pinned_count,
        verified = rep.verified_count,
        candidate = rep.candidate_count,
        cleanup = rep.cleanup_count,
        cards_json = cards_json,
    )
}
