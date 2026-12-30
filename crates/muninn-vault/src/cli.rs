#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde_json::json;

use crate::eval::{format_vault_eval_human, run_vault_corpus_eval};
use crate::firewall::VaultPolicy;
use crate::index::ProjectIndex;
use crate::resolve_vault_root;
use crate::resolver::{resolve_project_for_cwd, ProjectLifecycle, ProjectsRegistry};
use crate::store::{
    complete_todo_item, list_all_project_dirs, list_non_private_project_dirs, migrate_vault,
    search_vault, show_card_formatted, update_brief_section, upsert_card,
    validate_project_one_pager, UpsertRequest,
};
use crate::types::parse_one_pager;

pub fn handle_memory_cli(cwd: &Path, args: &[String]) -> Result<i32> {
    let vault_root = resolve_vault_root().context(
        "未找到雾尼 Markdown 记忆库根目录（请设置 MUNINN_MEMORY_ROOT、在 ~/.muninn/vault.path 中指定路径，或初始化 ~/.muninn/vault）",
    )?;

    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &[] } else { &args[1..] };

    match sub {
        "-h" | "--help" | "help" => {
            print_memory_help();
            Ok(0)
        }

        "search" => {
            let mut project_opt: Option<String> = None;
            let mut as_json = false;
            let mut limit = 6usize;
            let mut query_parts = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--project" | "-p" | "--项目" => {
                        let val = rest
                            .get(i + 1)
                            .context("`--project` 需要传项目标识（如 `my-app`）")?;
                        project_opt = Some(val.clone());
                        i += 2;
                    }
                    "--limit" | "-n" => {
                        let val = rest.get(i + 1).context("`--limit` 需要传整数")?;
                        limit = val.parse::<usize>().unwrap_or(6).max(1);
                        i += 2;
                    }
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    other => {
                        query_parts.push(other.to_string());
                        i += 1;
                    }
                }
            }
            if project_opt.is_none() {
                let policy = VaultPolicy::load_cached(Some(&vault_root));
                if let Some(res) = resolve_project_for_cwd(&vault_root, cwd, &policy) {
                    if matches!(
                        res.lifecycle,
                        ProjectLifecycle::Active
                            | ProjectLifecycle::Paused
                            | ProjectLifecycle::Retired
                    ) {
                        project_opt = Some(res.dir);
                    }
                }
            }
            let query = query_parts.join(" ");
            ensure!(
                !query.trim().is_empty(),
                "用法：muninn memory search [--project <dir>] [--json] <关键词>"
            );
            let hits = search_vault(&vault_root, project_opt.as_deref(), &query, limit)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "project": project_opt,
                        "query": query,
                        "count": hits.len(),
                        "hits": hits,
                    }))?
                );
            } else if hits.is_empty() {
                println!("未找到匹配的现行主题卡：`{query}`");
            } else {
                for h in &hits {
                    println!(
                        "• {} {} | {} [score={}]\n  {}",
                        h.badge, h.slug, h.title, h.score, h.summary
                    );
                }
            }
            Ok(0)
        }

        "show" => {
            let target = rest
                .first()
                .context("用法：muninn memory show <project>/<slug>")?;
            let formatted = show_card_formatted(&vault_root, target)?;
            println!("{formatted}");
            Ok(0)
        }

        "upsert" => {
            let mut project = String::new();
            let mut slug = String::new();
            let mut kind = "decision".to_string();
            let mut title: Option<String> = None;
            let mut summary = String::new();
            let mut body = String::new();
            let mut keywords = Vec::new();
            let mut status = "decided".to_string();
            let mut decided_at: Option<String> = None;
            let mut verified_at: Option<String> = None;
            let mut evidence: Option<String> = None;
            let mut unverified_items = Vec::new();
            let mut supersede: Option<String> = None;
            let mut supersede_reason: Option<String> = None;
            let mut is_project_rule = false;
            let mut as_json = false;

            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--project" | "-p" => {
                        project = rest.get(i + 1).context("缺少 `--project` 参数值")?.clone();
                        i += 2;
                    }
                    "--slug" => {
                        slug = rest.get(i + 1).context("缺少 `--slug` 参数值")?.clone();
                        i += 2;
                    }
                    "--kind" => {
                        kind = rest.get(i + 1).context("缺少 `--kind` 参数值")?.clone();
                        i += 2;
                    }
                    "--title" => {
                        title = Some(rest.get(i + 1).context("缺少 `--title` 参数值")?.clone());
                        i += 2;
                    }
                    "--summary" | "--description" => {
                        summary = rest.get(i + 1).context("缺少 `--summary` 参数值")?.clone();
                        i += 2;
                    }
                    "--body" => {
                        body = rest.get(i + 1).context("缺少 `--body` 参数值")?.clone();
                        i += 2;
                    }
                    "--keywords" => {
                        let raw = rest.get(i + 1).context("缺少 `--keywords` 参数值")?;
                        keywords = raw
                            .split([',', '，'])
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        i += 2;
                    }
                    "--status" => {
                        status = rest.get(i + 1).context("缺少 `--status` 参数值")?.clone();
                        i += 2;
                    }
                    "--decided-at" => {
                        decided_at = Some(
                            rest.get(i + 1)
                                .context("缺少 `--decided-at` 参数值")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--verified-at" => {
                        verified_at = Some(
                            rest.get(i + 1)
                                .context("缺少 `--verified-at` 参数值")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--evidence" => {
                        evidence =
                            Some(rest.get(i + 1).context("缺少 `--evidence` 参数值")?.clone());
                        i += 2;
                    }
                    "--unverified" => {
                        unverified_items.push(
                            rest.get(i + 1)
                                .context("缺少 `--unverified` 参数值")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--supersede" => {
                        supersede = Some(
                            rest.get(i + 1)
                                .context("缺少 `--supersede` 参数值")?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--reason" => {
                        supersede_reason =
                            Some(rest.get(i + 1).context("缺少 `--reason` 参数值")?.clone());
                        i += 2;
                    }
                    "--project-rule" => {
                        is_project_rule = true;
                        i += 1;
                    }
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    other => bail!("未知 `upsert` 参数 `{other}`"),
                }
            }

            if project.is_empty() {
                let policy = VaultPolicy::load_cached(Some(&vault_root));
                if let Some(res) = resolve_project_for_cwd(&vault_root, cwd, &policy) {
                    project = res.dir;
                }
            }

            let receipt = upsert_card(
                &vault_root,
                &UpsertRequest {
                    project,
                    slug,
                    kind,
                    title,
                    summary,
                    body,
                    keywords,
                    status,
                    decided_at,
                    verified_at,
                    evidence,
                    unverified_items,
                    supersede,
                    supersede_reason,
                    is_project_rule,
                },
            )?;

            if as_json {
                println!("{}", serde_json::to_string_pretty(&receipt)?);
            } else {
                println!(
                    "OK {} 已原子写入 `{}` -> {}",
                    receipt.badge, receipt.slug, receipt.path
                );
                if let Some(arch) = receipt.archived_old {
                    println!("  已自动归档旧决定 -> {arch}");
                }
            }
            Ok(0)
        }

        "brief-set" => {
            let mut project = String::new();
            let mut section = String::new();
            let mut content = String::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--project" | "-p" => {
                        project = rest.get(i + 1).context("缺少 `--project`")?.clone();
                        i += 2;
                    }
                    "--section" | "-s" => {
                        section = rest.get(i + 1).context("缺少 `--section`")?.clone();
                        i += 2;
                    }
                    "--content" | "-c" => {
                        content = rest.get(i + 1).context("缺少 `--content`")?.clone();
                        i += 2;
                    }
                    other => bail!("未知 `brief-set` 参数 `{other}`"),
                }
            }
            if project.is_empty() {
                let policy = VaultPolicy::load_cached(Some(&vault_root));
                if let Some(res) = resolve_project_for_cwd(&vault_root, cwd, &policy) {
                    project = res.dir;
                }
            }
            let p = update_brief_section(&vault_root, &project, &section, &content)?;
            println!("OK 已原子更新一页纸章节 `{section}` -> {p}");
            Ok(0)
        }

        "todo-done" => {
            let mut project = String::new();
            let mut needle_parts = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--project" | "-p" => {
                        project = rest.get(i + 1).context("缺少 `--project`")?.clone();
                        i += 2;
                    }
                    other => {
                        needle_parts.push(other.to_string());
                        i += 1;
                    }
                }
            }
            if project.is_empty() {
                let policy = VaultPolicy::load_cached(Some(&vault_root));
                if let Some(res) = resolve_project_for_cwd(&vault_root, cwd, &policy) {
                    project = res.dir;
                }
            }
            let needle = needle_parts.join(" ");
            let removed = complete_todo_item(&vault_root, &project, &needle)?;
            println!("OK 已从 `{project}` 一页纸结项移除 {removed} 条待办。");
            Ok(0)
        }

        "pending" => {
            let mut project_filter: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--project" | "-p" => {
                        project_filter = Some(rest.get(i + 1).context("缺少 `--project`")?.clone());
                        i += 2;
                    }
                    other => bail!("未知 `pending` 参数 `{other}`"),
                }
            }
            let policy = VaultPolicy::load_cached(Some(&vault_root));
            let reg = ProjectsRegistry::load_cached(&vault_root);
            let dirs = if let Some(p) = project_filter {
                vec![p]
            } else {
                list_all_project_dirs(&vault_root)
                    .into_iter()
                    .filter(|d| {
                        !matches!(
                            reg.lifecycle_for_dir(d, &policy),
                            ProjectLifecycle::Private | ProjectLifecycle::Retired
                        )
                    })
                    .collect()
            };
            for d in dirs {
                let mp = vault_root.join("projects").join(&d).join("MEMORY.md");
                if let Ok(raw) = fs::read_to_string(&mp) {
                    let parsed = parse_one_pager(&raw);
                    if !parsed.todos_section.trim().is_empty() {
                        println!("=== {d} ===");
                        for ln in parsed.todos_section.lines().take(12) {
                            println!("  {ln}");
                        }
                    }
                }
            }
            Ok(0)
        }

        "validate" => {
            let mut project_filter: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--project" | "-p" => {
                        project_filter = Some(rest.get(i + 1).context("缺少 `--project`")?.clone());
                        i += 2;
                    }
                    other => bail!("未知 `validate` 参数 `{other}`"),
                }
            }
            let policy = VaultPolicy::load_cached(Some(&vault_root));
            let reg = ProjectsRegistry::load_cached(&vault_root);
            let dirs = if let Some(p) = project_filter {
                vec![p]
            } else {
                list_non_private_project_dirs(&vault_root, &reg, &policy)
            };
            let mut failed = 0usize;
            for d in dirs {
                let v = validate_project_one_pager(&vault_root, &d)?;
                if v.is_empty() {
                    println!("PASS {d}");
                } else {
                    failed += 1;
                    println!("FAIL {d} ({} 项违规):", v.len());
                    for item in v {
                        println!("  • {item}");
                    }
                }
            }
            Ok(if failed == 0 { 0 } else { 1 })
        }

        "migrate" => {
            let apply = rest.iter().any(|a| a == "--apply");
            let rep = migrate_vault(&vault_root, apply)?;
            println!(
                "雾尼记忆库无损瘦身{}（共扫描 {} 个活跃项目）：",
                if apply {
                    "已执行"
                } else {
                    "预览 (--dry-run)"
                },
                rep.len()
            );
            for r in &rep {
                println!(
                    "  • {:<16} MEMORY.md {} B -> {} B | 自动识别被取代旧卡 {} 张",
                    r.project_dir,
                    r.before_bytes,
                    r.after_bytes,
                    r.superseded_cards_detected.len()
                );
            }
            Ok(0)
        }

        "warm" => {
            let mut project = String::new();
            let mut i = 0;
            while i < rest.len() {
                if matches!(rest[i].as_str(), "--project" | "-p") && i + 1 < rest.len() {
                    project = rest[i + 1].clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if !project.is_empty() {
                let _ = ProjectIndex::load_or_build_arc(&vault_root, &project);
                if validate_project_one_pager(&vault_root, &project).is_ok_and(|v| v.is_empty()) {
                    crate::store::write_clean_stamp(&vault_root, &project);
                }
                let _ = fs::remove_file(
                    crate::index::project_cache_dir(&vault_root)
                        .join(format!("proj-{project}.warming")),
                );
            }
            Ok(0)
        }

        "eval" => {
            let as_json = rest.iter().any(|a| a == "--json");
            let rep = run_vault_corpus_eval(&vault_root)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!("{}", format_vault_eval_human(&rep));
            }
            Ok(0)
        }

        "status" => {
            let policy = VaultPolicy::load_cached(Some(&vault_root));
            let reg = ProjectsRegistry::load_cached(&vault_root);
            let all_dirs = list_all_project_dirs(&vault_root);
            let non_priv = list_non_private_project_dirs(&vault_root, &reg, &policy);
            let mut total_active = 0usize;
            let mut total_superseded = 0usize;
            for d in &non_priv {
                let (active, total) = ProjectIndex::read_counts_or_build(&vault_root, d);
                let sup = total.saturating_sub(active);
                total_active += active;
                total_superseded += sup;
            }
            println!(
                "雾尼（Muninn）纯 Rust 记忆库状态：\n  • 根目录：{}\n  • 项目数：{}\n  • 现行有效主题卡：{} 张（已自动隔离旧废案 {} 张）\n  • 后台进程：0 常驻 / 0 夜间模型整理",
                vault_root.display(),
                all_dirs.len(),
                total_active,
                total_superseded
            );
            Ok(0)
        }

        other => {
            bail!("未知 `muninn memory` 子命令 `{other}`（运行 `muninn memory --help` 查看用法）")
        }
    }
}

fn print_memory_help() {
    println!(
        "muninn memory — 纯 Rust 零常驻 Markdown 记忆引擎（左右脑合体版）

USAGE:
  muninn memory status                               查看全库项目与活跃/隔离卡片统计
  muninn memory search [--project DIR] [--json] Q    同义词+名词表扩展检索唯一现行结论（0% 旧废案）
  muninn memory show [DIR/]SLUG                      读取主题卡与强类型验证状态（已定未验 vs 生产已验）
  muninn memory upsert --project DIR --slug SLUG --kind <decision|lesson|practice|reference|module> \\
                       --summary \"一句话现行结论\" [--body \"...\"] [--keywords \"a,b\"] \\
                       [--status <decided|verified> --verified-at YYYY-MM-DD --evidence \"...\"] \\
                       [--supersede OLD_SLUG --reason \"推翻原因\"] [--project-rule]
  muninn memory brief-set --project DIR --section <status|decisions|todos|glossary> --content \"...\"
  muninn memory todo-done [--project DIR] <匹配词>   从一页纸未了事项原子结项
  muninn memory pending [--project DIR]              跨项目查看未了待办
  muninn memory validate [--project DIR]             校验四段一页纸结构、120 行上限与孤儿决策闭环
  muninn memory migrate [--apply]                    预览或执行一页纸剥离 auto:cards 瘦身
  muninn memory eval [--json]                        基于本机真实卡片与检索日志跑离线回放基准"
    );
}
