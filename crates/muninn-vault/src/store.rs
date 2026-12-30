#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::firewall::VaultPolicy;
use crate::index::{
    compute_project_fingerprint, project_cache_dir, DirFingerprint, ProjectIndex, SearchHit,
};
use crate::resolver::{ProjectLifecycle, ProjectsRegistry, ResolvedProject};
use crate::today_local_ymd;
use crate::types::{
    collect_all_cited_slugs, parse_one_pager, strip_auto_cards_block, validate_one_pager,
    CanonicalSlug, CardKind, OnePagerViolation, VerificationState, ONEPAGER_MAX_LINES,
};

static WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Pure-Rust `#![forbid(unsafe_code)]` exclusive file lock using `create_new(true)` atomic lockfile
/// with owner-token verification so `Drop` and stale-lock eviction never delete another process's lock.
pub struct VaultLock {
    lock_path: PathBuf,
    owner_token: String,
}

struct TempFileCleanup<'a>(&'a Path);

impl Drop for TempFileCleanup<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

impl VaultLock {
    pub fn acquire(vault_root: &Path, timeout: Duration) -> Result<Self> {
        let dir = project_cache_dir(vault_root);
        fs::create_dir_all(&dir)?;
        let lock_path = dir.join("vault-write.lock");
        let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
        let now_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let owner_token = format!("pid={};seq={seq};ns={now_ns}\n", std::process::id());
        let prelock_tmp = dir.join(format!(".vault-write.tmp.{}.{seq}", std::process::id()));
        let _cleanup = TempFileCleanup(&prelock_tmp);
        {
            let mut tf = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&prelock_tmp)
                .with_context(|| format!("无法在锁目录创建预写锁文件 {}", prelock_tmp.display()))?;
            tf.write_all(owner_token.as_bytes())
                .with_context(|| format!("写入雾尼记忆库写锁令牌失败 {}", prelock_tmp.display()))?;
        }

        let start = Instant::now();
        let mut sleep_us = 120u64;

        loop {
            match fs::hard_link(&prelock_tmp, &lock_path) {
                Ok(()) => {
                    return Ok(Self {
                        lock_path,
                        owner_token,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                    // Fallback for filesystems without hard-link support: never leave an empty lock file on write failure
                    match OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&lock_path)
                    {
                        Ok(mut f) => {
                            if let Err(we) = f.write_all(owner_token.as_bytes()) {
                                let _ = fs::remove_file(&lock_path);
                                bail!(
                                    "写入雾尼记忆库写锁令牌失败 {}，已清理空锁: {we}",
                                    lock_path.display()
                                );
                            }
                            return Ok(Self {
                                lock_path,
                                owner_token,
                            });
                        }
                        Err(ae) if ae.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(oe) => {
                            bail!("无法创建雾尼记忆库写锁 {}: {oe}", lock_path.display());
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    bail!("无法创建雾尼记忆库写锁 {}: {e}", lock_path.display());
                }
            }

            // Safely evict crashed/stale lock older than 10 seconds by verifying token stability
            if let Ok(meta) = fs::metadata(&lock_path) {
                if let Ok(mtime) = meta.modified() {
                    if SystemTime::now()
                        .duration_since(mtime)
                        .is_ok_and(|age| age > Duration::from_secs(10))
                    {
                        if let Ok(stale_tok) = fs::read_to_string(&lock_path) {
                            let evict_tmp = dir
                                .join(format!(".vault-write.evict.{}.{seq}", std::process::id()));
                            if fs::read_to_string(&lock_path).ok().as_deref()
                                == Some(stale_tok.as_str())
                                && fs::rename(&lock_path, &evict_tmp).is_ok()
                            {
                                let _ = fs::remove_file(&evict_tmp);
                                continue;
                            }
                        }
                    }
                }
            }
            if start.elapsed() >= timeout {
                bail!(
                    "获取雾尼记忆库写锁超时（{} ms）：{}",
                    timeout.as_millis(),
                    lock_path.display()
                );
            }
            thread::sleep(Duration::from_micros(sleep_us));
            sleep_us = (sleep_us * 3 / 2).min(2_000);
        }
    }
}

impl Drop for VaultLock {
    fn drop(&mut self) {
        if fs::read_to_string(&self.lock_path).ok().as_deref() == Some(self.owner_token.as_str()) {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

/// Fast crash-safe atomic temp-write + rename for ephemeral cache files under `~/.muninn/vault-cache/`
/// (omits hardware journal `sync_data()` so `< 5ms` lifecycle hooks never stall on SSD `F_FULLFSYNC`).
pub fn atomic_cache_write_bytes(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("cache.bin");
    let tmp = target.with_file_name(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, target)?;
    Ok(())
}

pub fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("state.bin");
    let tmp = target.with_file_name(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_data()?;
    }
    fs::rename(&tmp, target)?;
    Ok(())
}

pub fn atomic_write_str(target: &Path, contents: &str) -> Result<()> {
    atomic_write_bytes(target, contents.as_bytes())
}

#[derive(Debug, Clone)]
pub struct UpsertRequest {
    pub project: String,
    pub slug: String,
    pub kind: String,
    pub title: Option<String>,
    pub summary: String,
    pub body: String,
    pub keywords: Vec<String>,
    pub status: String,
    pub decided_at: Option<String>,
    pub verified_at: Option<String>,
    pub evidence: Option<String>,
    pub unverified_items: Vec<String>,
    pub supersede: Option<String>,
    pub supersede_reason: Option<String>,
    pub is_project_rule: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertReceipt {
    pub project_dir: String,
    pub slug: String,
    pub path: String,
    pub status: String,
    pub badge: String,
    pub archived_old: Option<String>,
}

fn ensure_project_writable(
    vault_root: &Path,
    project_arg: &str,
    policy: &VaultPolicy,
) -> Result<ResolvedProject> {
    let p_trim = project_arg.trim();
    ensure!(!p_trim.is_empty(), "必须提供 `--project <dir>`");

    if policy.is_retired_slug(p_trim) {
        bail!(
            "已停用项目写保护：项目 `{p_trim}` 已停用锁死，严禁写入或修改任何记忆卡片（0 字节落盘）。"
        );
    }

    let reg = ProjectsRegistry::load_cached(vault_root);
    if reg.corrupt {
        bail!(
            "项目注册表 `.config/projects.json` 损坏或无法解析（fail-closed 写保护）：拒绝盲目将 `{p_trim}` 当作活跃项目写入或覆盖（0 字节落盘）。"
        );
    }
    if let Some(resolved) = reg.find_by_dir_or_name(p_trim, policy) {
        if resolved.lifecycle == ProjectLifecycle::Retired {
            bail!(
                "已停用项目写保护：项目 `{}` ({}) 已标记停用，严禁写入新卡片（0 字节落盘）。",
                resolved.display,
                resolved.dir
            );
        }
        return Ok(resolved);
    }

    let pdir = vault_root.join("projects").join(p_trim);
    if pdir.is_dir() {
        return Ok(ResolvedProject {
            dir: p_trim.to_string(),
            display: p_trim.to_string(),
            safe_display: p_trim.to_string(),
            lifecycle: ProjectLifecycle::Active,
            via: "direct",
            configured_path: None,
        });
    }

    bail!("未找到记忆项目 `{p_trim}`（请核对 `.config/projects.json` 中的 `dir`）");
}

pub fn upsert_card(vault_root: &Path, req: &UpsertRequest) -> Result<UpsertReceipt> {
    let policy = VaultPolicy::load_cached(Some(vault_root));

    // 1. Invariant D: Pre-write two-pass de-obfuscation zero-secret & private-path check BEFORE touching disk!
    for (field_name, text) in [
        ("slug", req.slug.as_str()),
        ("title", req.title.as_deref().unwrap_or("")),
        ("summary", req.summary.as_str()),
        ("body", req.body.as_str()),
        ("evidence", req.evidence.as_deref().unwrap_or("")),
        (
            "supersede_reason",
            req.supersede_reason.as_deref().unwrap_or(""),
        ),
    ] {
        if let Some(rule_id) = policy.inspect_text(text) {
            bail!(
                "违反不变量 D（零密钥与禁区外泄防火墙）：字段 `{field_name}` 命中安全规则 `{rule_id}`，已在落盘前硬性拒收（磁盘 0 字节写入）。"
            );
        }
    }
    for kw in &req.keywords {
        if let Some(rule_id) = policy.inspect_text(kw) {
            bail!(
                "违反不变量 D（零密钥外泄）：关键词命中安全规则 `{rule_id}`，硬性拒收（0 字节写入）。"
            );
        }
    }

    // 2. Retired project write protection!
    let proj = ensure_project_writable(vault_root, &req.project, &policy)?;

    // 3. Invariant A: Canonical slug (forbids trailing date/version suffixes on new writes)
    let slug = CanonicalSlug::parse_for_write(&req.slug)?;
    let kind = CardKind::parse(&req.kind)?;
    ensure!(
        !req.summary.trim().is_empty(),
        "卡片 `--summary`（一句话现行结论）不能为空"
    );

    // 4. Invariant B: Decided != Production-Verified type construction
    let today = today_local_ymd();
    let decided_at = req
        .decided_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&today)
        .to_string();

    let verification = match req.status.trim().to_ascii_lowercase().as_str() {
        "" | "decided" | "unverified" => {
            VerificationState::new_decided(decided_at, req.unverified_items.clone())?
        }
        "verified" => {
            let v_at = req
                .verified_at
                .as_deref()
                .unwrap_or(&today)
                .trim()
                .to_string();
            let ev = req.evidence.as_deref().unwrap_or("").to_string();
            VerificationState::new_verified(decided_at, v_at, ev, &today)?
        }
        other => bail!("无效 `--status {other}`（只允许 `decided` 或 `verified`）"),
    };

    // 5. Acquire exclusive vault write lock for atomic check + archive + overwrite
    let _lock = VaultLock::acquire(vault_root, Duration::from_secs(5))?;
    let proj_dir_path = vault_root.join("projects").join(&proj.dir);
    fs::create_dir_all(&proj_dir_path)?;

    let mut idx = ProjectIndex::load_or_build_thorough(vault_root, &proj.dir);

    // Invariant A duplicate-topic check
    if kind == CardKind::Decision && req.supersede.is_none() {
        let my_stem = slug.topic_stem(&proj.dir);
        if let Some(conflict) = idx.active_cards().find(|c| {
            c.slug != slug.as_str() && c.kind == CardKind::Decision && c.topic_stem == my_stem
        }) {
            bail!(
                "违反不变量 A（同题唯一）：项目 `{}` 中已存在同主题活跃决策卡 `{}`；请直接覆盖它或传 `--supersede {} --reason \"推翻原因\"` 原子归档旧卡。",
                proj.dir,
                conflict.slug,
                conflict.slug
            );
        }
    }

    let mut archived_old: Option<String> = None;
    let mut removed_old_rel_path: Option<String> = None;
    if let Some(old_raw) = req
        .supersede
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let old_slug = old_raw.trim_end_matches(".md");
        let reason = req
            .supersede_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("由最新拍板原子取代");
        let old_path = proj_dir_path.join(format!("{old_slug}.md"));
        if fs::symlink_metadata(&old_path).is_ok() && old_slug != slug.as_str() {
            let archive_dir = vault_root.join("archive").join(&proj.dir);
            fs::create_dir_all(&archive_dir)?;
            let archive_target = archive_dir.join(format!(
                "{old_slug}.superseded-by-{}-{today}.md",
                slug.as_str()
            ));
            let mut old_content = fs::read_to_string(&old_path).with_context(|| {
                format!(
                    "归档被取代旧卡前读取 `{}` 失败，已中止删除原卡",
                    old_path.display()
                )
            })?;
            old_content.push_str(&format!(
                "\n\n---\n> 已于 {today} 由〔{}〕原子取代并归档。原因：{reason}\n",
                slug.as_str()
            ));
            atomic_write_str(&archive_target, &old_content)?;
            fs::remove_file(&old_path)?;
            archived_old = Some(archive_target.to_string_lossy().into_owned());
            removed_old_rel_path = Some(format!("projects/{}/{old_slug}.md", proj.dir));
        }
    }

    let target_path = proj_dir_path.join(format!("{}.md", slug.as_str()));
    if fs::symlink_metadata(&target_path).is_ok()
        && req.supersede_reason.is_some()
        && archived_old.is_none()
    {
        let archive_dir = vault_root.join("archive").join(&proj.dir);
        fs::create_dir_all(&archive_dir)?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let snap = archive_dir.join(format!("{}.rev-{today}-{ts}.md", slug.as_str()));
        let prev = fs::read_to_string(&target_path).with_context(|| {
            format!(
                "覆盖前归档备份现行卡 `{}` 失败，已中止覆盖",
                target_path.display()
            )
        })?;
        atomic_write_str(&snap, &prev)?;
        archived_old = Some(snap.to_string_lossy().into_owned());
    }

    let title_str = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| req.summary.trim());

    let markdown = render_card_markdown(
        slug.as_str(),
        title_str,
        req.summary.trim(),
        &req.body,
        &req.keywords,
        kind,
        req.is_project_rule,
        &today,
        &verification,
        req.supersede.as_deref(),
        req.supersede_reason.as_deref(),
    );

    atomic_write_str(&target_path, &markdown)?;
    let new_fp = compute_project_fingerprint(&proj_dir_path);
    idx.apply_upserted_card(
        &target_path,
        &markdown,
        removed_old_rel_path.as_deref(),
        new_fp,
    );
    let _ = idx.save_cache(vault_root);
    remove_clean_stamp(vault_root, &proj.dir);

    Ok(UpsertReceipt {
        project_dir: proj.dir,
        slug: slug.as_str().to_string(),
        path: target_path.to_string_lossy().into_owned(),
        status: verification.status_str().to_string(),
        badge: verification.badge(),
        archived_old,
    })
}

#[allow(clippy::too_many_arguments)]
fn render_card_markdown(
    slug: &str,
    title: &str,
    summary: &str,
    body: &str,
    keywords: &[String],
    kind: CardKind,
    is_project_rule: bool,
    modified: &str,
    verification: &VerificationState,
    supersedes: Option<&str>,
    supersede_reason: Option<&str>,
) -> String {
    let mut out = String::with_capacity(512 + body.len());
    out.push_str("---\n");
    out.push_str(&format!("name: {slug}\n"));
    out.push_str(&format!("description: {}\n", yaml_quote(summary)));
    out.push_str(&format!("status: {}\n", verification.status_str()));
    match verification {
        VerificationState::Decided { decided_at, .. } => {
            out.push_str(&format!("decided_at: {decided_at}\n"));
        }
        VerificationState::Verified {
            decided_at,
            verified_at,
            evidence,
        } => {
            out.push_str(&format!("decided_at: {decided_at}\n"));
            out.push_str(&format!("verified_at: {verified_at}\n"));
            out.push_str(&format!("evidence: {}\n", yaml_quote(evidence)));
        }
    }
    if let Some(old) = supersedes.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "supersedes: {}\n",
            yaml_quote(old.trim_end_matches(".md"))
        ));
    }
    out.push_str("metadata:\n");
    out.push_str("  type: project\n");
    out.push_str(&format!("  title: {}\n", yaml_quote(title)));
    if !keywords.is_empty() {
        out.push_str(&format!(
            "  keywords: {}\n",
            yaml_quote(&keywords.join(", "))
        ));
    }
    out.push_str(&format!("  group: {}\n", kind.cn_group()));
    if is_project_rule {
        out.push_str("  profile: 项目\n");
    }
    out.push_str(&format!("  modified: {modified}\n"));
    out.push_str("---\n\n");

    match verification {
        VerificationState::Decided {
            decided_at,
            unverified_items,
        } => {
            out.push_str(&format!(
                "> **验证状态**：`[⚠️ 已定未验]`（决策日期：{decided_at}）\n"
            ));
            for item in unverified_items {
                out.push_str(&format!("> - 未验证项：{item}\n"));
            }
            out.push('\n');
        }
        VerificationState::Verified {
            decided_at,
            verified_at,
            evidence,
        } => {
            out.push_str(&format!(
                "> **验证状态**：`[✅ 生产已验 {verified_at}]`（拍板日：{decided_at} · 证据：{evidence}）\n\n"
            ));
        }
    }

    if let Some(old) = supersedes.map(str::trim).filter(|s| !s.is_empty()) {
        let reason = supersede_reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("最新拍板更新");
        out.push_str(&format!(
            "**取代记录**：正式取代旧决定 `{}`（原因：{reason}）。\n\n",
            old.trim_end_matches(".md")
        ));
    }

    if !body.trim().is_empty() {
        out.push_str(body.trim());
        out.push('\n');
    } else {
        out.push_str(summary);
        out.push('\n');
    }
    out
}

fn yaml_quote(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ");
    format!("\"{escaped}\"")
}

pub fn show_card_formatted(vault_root: &Path, target: &str) -> Result<String> {
    let trimmed = target.trim();
    ensure!(
        !trimmed.is_empty(),
        "用法：muninn memory show <project>/<slug>"
    );

    let policy = VaultPolicy::load_cached(Some(vault_root));
    let reg = ProjectsRegistry::load_cached(vault_root);

    let (proj_opt, slug_query) = if let Some((p, s)) = trimmed.split_once('/') {
        (Some(p.trim()), s.trim())
    } else {
        (None, trimmed)
    };

    let dirs_to_check: Vec<String> = if let Some(p) = proj_opt {
        if let Some(res) = reg.find_by_dir_or_name(p, &policy) {
            vec![res.dir]
        } else {
            vec![p.to_string()]
        }
    } else {
        // Cross-project lookup without explicit project MUST exclude all `Private` projects!
        list_non_private_project_dirs(vault_root, &reg, &policy)
    };

    for d in dirs_to_check {
        if let Some(card) = ProjectIndex::find_card_partial(vault_root, &d, slug_query) {
            let full_path = vault_root.join(&card.rel_path);
            let raw = fs::read_to_string(&full_path).unwrap_or_default();
            let body = extract_body_only(&raw);

            let mut lines = Vec::new();
            lines.push(format!("# {} {}", card.title, card.verification.badge()));
            lines.push(format!("project: {d}"));
            lines.push(format!("slug: {}", card.slug));
            lines.push(format!(
                "kind: {} ({})",
                card.kind.en_str(),
                card.kind.cn_group()
            ));
            match &card.verification {
                VerificationState::Decided {
                    decided_at,
                    unverified_items,
                } => {
                    lines.push(format!("status: decided (已定未验 · 拍板日 {decided_at})"));
                    lines.push(format!("summary: {}", card.summary));
                    lines.push("未验证项：".to_string());
                    let items = if unverified_items.is_empty() {
                        crate::index::extract_unverified_items_from_body(body)
                    } else {
                        unverified_items.clone()
                    };
                    for item in items {
                        lines.push(format!("  - {item}"));
                    }
                }
                VerificationState::Verified {
                    decided_at,
                    verified_at,
                    evidence,
                } => {
                    lines.push(format!(
                        "status: verified (生产已验 · 拍板日 {decided_at} · 验证日 {verified_at})"
                    ));
                    lines.push(format!("evidence: {evidence}"));
                    lines.push(format!("summary: {}", card.summary));
                }
            }
            if let Some(sup) = &card.superseded_by {
                lines.push(format!(
                    "⚠️ 历史旧卡警告：本卡已被 `{sup}` 取代，不代表现行结论！"
                ));
            }
            if !card.supersedes.is_empty() {
                lines.push(format!("supersedes: {}", card.supersedes.join(", ")));
            }
            lines.push("---".to_string());
            lines.push(body.trim().to_string());
            return Ok(lines.join("\n"));
        }
    }

    bail!("未找到主题卡 `{trimmed}`")
}

pub fn list_non_private_project_dirs(
    vault_root: &Path,
    reg: &ProjectsRegistry,
    policy: &VaultPolicy,
) -> Vec<String> {
    if reg.corrupt {
        return Vec::new();
    }
    list_all_project_dirs(vault_root)
        .into_iter()
        .filter(|d| reg.lifecycle_for_dir(d, policy) != ProjectLifecycle::Private)
        .collect()
}

pub fn search_vault(
    vault_root: &Path,
    project_opt: Option<&str>,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let policy = VaultPolicy::load_cached(Some(vault_root));
    let reg = ProjectsRegistry::load_cached(vault_root);

    let target_dirs: Vec<String> = if let Some(p) = project_opt {
        if let Some(res) = reg.find_by_dir_or_name(p, &policy) {
            vec![res.dir]
        } else {
            vec![p.trim().to_string()]
        }
    } else {
        list_non_private_project_dirs(vault_root, &reg, &policy)
    };

    let mut all_hits = Vec::new();
    for d in target_dirs {
        all_hits.extend(ProjectIndex::search_partial(vault_root, &d, query, limit));
    }
    all_hits.sort_by(|a, b| b.score.cmp(&a.score));
    all_hits.truncate(limit.max(1));
    Ok(all_hits)
}

pub fn update_brief_section(
    vault_root: &Path,
    project_arg: &str,
    section: &str,
    new_content: &str,
) -> Result<String> {
    update_brief_section_with_opts(vault_root, project_arg, section, new_content, false)
}

fn update_brief_section_with_opts(
    vault_root: &Path,
    project_arg: &str,
    section: &str,
    new_content: &str,
    strip_auto_cards: bool,
) -> Result<String> {
    let policy = VaultPolicy::load_cached(Some(vault_root));
    if let Some(rule_id) = policy.inspect_text(new_content) {
        bail!(
            "违反不变量 D（零密钥外泄）：简报内容命中安全规则 `{rule_id}`，硬性拒收（0 字节写入）。"
        );
    }
    let proj = ensure_project_writable(vault_root, project_arg, &policy)?;
    let _lock = VaultLock::acquire(vault_root, Duration::from_secs(5))?;
    update_brief_section_locked(
        vault_root,
        &proj,
        section,
        new_content,
        strip_auto_cards,
        None,
    )
}

fn update_brief_section_locked(
    vault_root: &Path,
    proj: &ResolvedProject,
    section: &str,
    new_content: &str,
    strip_auto_cards: bool,
    preread_raw: Option<String>,
) -> Result<String> {
    let proj_dir_path = vault_root.join("projects").join(&proj.dir);
    let mem_path = proj_dir_path.join("MEMORY.md");
    let raw = match preread_raw {
        Some(r) => r,
        None => fs::read_to_string(&mem_path).unwrap_or_else(|_| {
            format!(
                "# {}\n\n## 简报\n### 现状\n- 待补充\n### 生效中的决定\n- 待补充\n### 未了事项\n- 无\n### 名词表\n- 无：暂无\n",
                proj.display
            )
        }),
    };
    let parsed = parse_one_pager(&raw);
    let title = if parsed.title.is_empty() {
        proj.display.clone()
    } else {
        parsed.title.clone()
    };

    let mut status_sec = parsed.status_section;
    let mut decisions_sec = parsed.decisions_section;
    let mut todos_sec = parsed.todos_section;
    let mut glossary_sec = parsed.glossary_section;

    match section.trim().to_ascii_lowercase().as_str() {
        "status" | "现状" => status_sec = new_content.trim().to_string(),
        "decisions" | "生效决定" | "生效中的决定" => {
            decisions_sec = new_content.trim().to_string()
        }
        "todos" | "未了事项" | "待办" => todos_sec = new_content.trim().to_string(),
        "glossary" | "名词表" => glossary_sec = new_content.trim().to_string(),
        other => bail!(
            "未知一页纸章节 `{other}`（可选：status/现状, decisions/生效决定, todos/未了事项, glossary/名词表）"
        ),
    }

    let mut idx = ProjectIndex::load_or_build_thorough(vault_root, &proj.dir);
    let core_slugs = idx.active_core_rule_slugs();
    let ordered_cores: Vec<(String, String)> = idx
        .active_core_rules_ordered()
        .into_iter()
        .map(|c| (c.slug.clone(), c.summary.clone()))
        .collect();

    // Build initial Markdown preserving `<!-- auto:cards -->` (unless `strip_auto_cards == true`)
    // AND preserving all custom `extra_sections` losslessly!
    let today = today_local_ymd();
    let assemble = |dec_body: &str| -> String {
        let mut buf = format!("# {title}\n\n");
        if !strip_auto_cards {
            if let Some(auto_blk) = &parsed.raw_auto_cards_block {
                buf.push_str(auto_blk);
                buf.push_str("\n\n");
            }
        }
        buf.push_str(&format!("## 简报（更新 {today}）\n"));
        buf.push_str("### 现状\n");
        buf.push_str(if status_sec.is_empty() {
            "- 暂无"
        } else {
            &status_sec
        });
        buf.push('\n');
        if !dec_body.is_empty() {
            buf.push_str("### 生效中的决定\n");
            buf.push_str(dec_body);
            buf.push('\n');
        }
        buf.push_str("### 未了事项\n");
        buf.push_str(if todos_sec.is_empty() {
            "- 无"
        } else {
            &todos_sec
        });
        buf.push('\n');
        buf.push_str("### 名词表\n");
        buf.push_str(if glossary_sec.is_empty() {
            "- 无：暂无"
        } else {
            &glossary_sec
        });
        buf.push('\n');
        for (extra_hdr, extra_body) in &parsed.extra_sections {
            if extra_hdr.starts_with("## ") {
                buf.push_str(&format!("{extra_hdr}\n"));
            } else {
                buf.push_str(&format!("### {extra_hdr}\n"));
            }
            if !extra_body.is_empty() {
                buf.push_str(extra_body);
                buf.push('\n');
            }
        }
        buf
    };

    let mut rebuilt = assemble(&decisions_sec);

    // Ensure ALL active `profile: 项目` core rules (ordered newest-first!) remain cited even when
    // `decisions_sec` is non-empty or `auto:cards` was stripped — preventing any 38-orphan deadlock!
    let missing_cores: Vec<_> = {
        let cited = collect_all_cited_slugs(&rebuilt);
        ordered_cores
            .into_iter()
            .filter(|(slug, _)| !cited.contains(slug.as_str()))
            .collect()
    };
    if !missing_cores.is_empty() {
        let dec_lines: Vec<String> = if decisions_sec.is_empty() {
            let mut auto_dec = Vec::new();
            for (slug, summary) in missing_cores.iter().take(15) {
                let short: String = summary.chars().take(70).collect();
                auto_dec.push(format!("- {short}〔{slug}〕"));
            }
            if missing_cores.len() > 15 {
                let rest_cites: Vec<String> = missing_cores
                    .iter()
                    .skip(15)
                    .map(|(slug, _)| format!("〔{slug}〕"))
                    .collect();
                auto_dec.push(format!("- 其余生效硬规则索引：{}", rest_cites.join("")));
            }
            auto_dec
        } else {
            let mut lines: Vec<String> = decisions_sec.lines().map(str::to_string).collect();
            let rest_cites: Vec<String> = missing_cores
                .iter()
                .map(|(slug, _)| format!("〔{slug}〕"))
                .collect();
            lines.push(format!("- 其余生效硬规则索引：{}", rest_cites.join("")));
            lines
        };
        decisions_sec = dec_lines.join("\n");
        rebuilt = assemble(&decisions_sec);
    }

    let (_, violations) = validate_one_pager(&rebuilt, &core_slugs);
    if !violations.is_empty() {
        let msg = violations
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("；");
        bail!("一页纸更新未通过门禁校验（上限 {ONEPAGER_MAX_LINES} 行）：{msg}");
    }

    atomic_write_str(&mem_path, &rebuilt)?;
    let new_fp = compute_project_fingerprint(&proj_dir_path);
    idx.apply_updated_memory_md(&rebuilt, new_fp.clone());
    let _ = idx.save_cache(vault_root);
    write_clean_stamp_with_fp(vault_root, &proj.dir, &new_fp);
    Ok(mem_path.to_string_lossy().into_owned())
}

pub fn complete_todo_item(vault_root: &Path, project_arg: &str, needle: &str) -> Result<usize> {
    let q = needle.trim();
    ensure!(!q.is_empty(), "请提供待结项的匹配关键词");
    let policy = VaultPolicy::load_cached(Some(vault_root));
    let proj = ensure_project_writable(vault_root, project_arg, &policy)?;
    let _lock = VaultLock::acquire(vault_root, Duration::from_secs(5))?;
    let mem_path = vault_root
        .join("projects")
        .join(&proj.dir)
        .join("MEMORY.md");
    let raw = fs::read_to_string(&mem_path)
        .with_context(|| format!("读取 {} 失败", mem_path.display()))?;
    let parsed = parse_one_pager(&raw);
    let mut kept = Vec::new();
    let mut removed = 0usize;
    for line in parsed.todos_section.lines() {
        if line.trim().starts_with("- ") && line.contains(q) {
            removed += 1;
        } else {
            kept.push(line);
        }
    }
    if removed > 0 {
        let new_todos = kept.join("\n");
        if let Some(rule_id) = policy.inspect_text(&new_todos) {
            bail!(
                "违反不变量 D（零密钥外泄）：简报内容命中安全规则 `{rule_id}`，硬性拒收（0 字节写入）。"
            );
        }
        update_brief_section_locked(vault_root, &proj, "todos", &new_todos, false, Some(raw))?;
    }
    Ok(removed)
}

/// Unified orphan & structural validation backed directly by `MetaAndCoreSection`
/// (0 card body deserializations when cold, 0 brain-split with supersession graph).
pub fn validate_project_one_pager(
    vault_root: &Path,
    project_dir: &str,
) -> Result<Vec<OnePagerViolation>> {
    let proj_path = vault_root.join("projects").join(project_dir);
    let mem_path = proj_path.join("MEMORY.md");
    if !mem_path.is_file() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&mem_path)?;
    let meta = ProjectIndex::read_meta_or_build(vault_root, project_dir);
    let active_core_slugs = meta.active_core_rule_slugs();
    let (_, violations) = validate_one_pager(&raw, &active_core_slugs);
    Ok(violations)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationProjectSummary {
    pub project_dir: String,
    pub before_bytes: usize,
    pub after_bytes: usize,
    pub superseded_cards_detected: Vec<String>,
}

/// Lossless migration preview (`apply = false`) or execution (`apply = true`) for `Active` projects only.
pub fn migrate_vault(vault_root: &Path, apply: bool) -> Result<Vec<MigrationProjectSummary>> {
    let policy = VaultPolicy::load_cached(Some(vault_root));
    let reg = ProjectsRegistry::load_cached(vault_root);
    let mut report = Vec::new();

    for d in list_all_project_dirs(vault_root) {
        if reg.lifecycle_for_dir(&d, &policy) != ProjectLifecycle::Active {
            continue;
        }
        let mem_path = vault_root.join("projects").join(&d).join("MEMORY.md");
        if !mem_path.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&mem_path)?;
        let before_bytes = raw.len();
        let idx = ProjectIndex::load_or_build_arc(vault_root, &d);
        let superseded: Vec<String> = idx
            .cards
            .iter()
            .filter(|c| c.superseded_by.is_some())
            .map(|c| c.slug.clone())
            .collect();
        let stripped = strip_auto_cards_block(&raw);
        let after_bytes = stripped.len();

        if apply && raw.contains("<!-- auto:cards -->") {
            let parsed = parse_one_pager(&raw);
            update_brief_section_with_opts(vault_root, &d, "status", &parsed.status_section, true)?;
        }

        report.push(MigrationProjectSummary {
            project_dir: d,
            before_bytes,
            after_bytes,
            superseded_cards_detected: superseded,
        });
    }
    Ok(report)
}

pub fn list_all_project_dirs(vault_root: &Path) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Ok(rd) = fs::read_dir(vault_root.join("projects")) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                if let Some(name) = e.file_name().to_str() {
                    if !name.starts_with('.') {
                        dirs.push(name.to_string());
                    }
                }
            }
        }
    }
    dirs.sort();
    dirs
}

fn extract_body_only(raw: &str) -> &str {
    let t = raw.trim_start_matches('\u{feff}');
    if let Some(rest) = t
        .strip_prefix("---\n")
        .or_else(|| t.strip_prefix("---\r\n"))
    {
        if let Some(pos) = rest.find("\n---\n") {
            return &rest[pos + 5..];
        }
        if let Some(pos) = rest.find("\r\n---\r\n") {
            return &rest[pos + 7..];
        }
    }
    t
}

pub fn clean_stamp_path(vault_root: &Path, project_dir: &str) -> PathBuf {
    project_cache_dir(vault_root).join(format!("clean-{project_dir}.stamp"))
}

pub fn write_clean_stamp(vault_root: &Path, project_dir: &str) {
    let fp = compute_project_fingerprint(&vault_root.join("projects").join(project_dir));
    write_clean_stamp_with_fp(vault_root, project_dir, &fp);
}

fn write_clean_stamp_with_fp(vault_root: &Path, project_dir: &str, fp: &DirFingerprint) {
    if let Ok(bytes) = postcard::to_stdvec(fp) {
        let p = clean_stamp_path(vault_root, project_dir);
        let _ = atomic_cache_write_bytes(&p, &bytes);
    }
}

pub fn remove_clean_stamp(vault_root: &Path, project_dir: &str) {
    let _ = fs::remove_file(clean_stamp_path(vault_root, project_dir));
}

pub fn is_clean_stamp_current(vault_root: &Path, project_dir: &str) -> bool {
    let p = clean_stamp_path(vault_root, project_dir);
    let Ok(bytes) = fs::read(&p) else {
        return false;
    };
    let Ok(saved) = postcard::from_bytes::<DirFingerprint>(&bytes) else {
        return false;
    };
    let cur = compute_project_fingerprint(&vault_root.join("projects").join(project_dir));
    saved == cur
}

pub fn active_slug_set(vault_root: &Path, project_dir: &str) -> BTreeSet<String> {
    ProjectIndex::load_or_build_arc(vault_root, project_dir)
        .active_cards()
        .map(|c| c.slug.clone())
        .collect()
}

pub const SHARED_GLOBAL_PROJECT_DIR: &str = "shared-global";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliNote {
    pub key: String,
    pub text: String,
    pub revision: u64,
    pub at: i64,
    #[serde(skip)]
    pub is_topic_note: bool,
}

/// Deterministic, Invariant-A-safe `CanonicalSlug` for `muninn remember` keys (including Unicode,
/// 1-2 char keys like `"ci"`, dotted keys like `"rust.test"`, or numbered keys like `"topic0"`).
pub fn cli_note_slug(normalized_key: &str) -> String {
    let mut prefix = String::with_capacity(24);
    let mut prev_dash = false;
    for b in normalized_key.bytes() {
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            if prefix.len() >= 24 {
                break;
            }
            prefix.push(b as char);
            prev_dash = false;
        } else if !prefix.is_empty() && !prev_dash && prefix.len() < 23 {
            prefix.push('-');
            prev_dash = true;
        }
    }
    while prefix.ends_with('-') {
        prefix.pop();
    }
    let hex10 = &blake3::hash(normalized_key.as_bytes()).to_hex()[..10];
    if prefix.is_empty() {
        format!("note-k{hex10}")
    } else {
        format!("note-{prefix}-k{hex10}")
    }
}

/// Map a Git repository (`repo_top` + `common_git_dir`) to its canonical `muninn-vault` project directory:
/// 1. Uses `.config/projects.json` when registered as a non-outer project.
/// 2. Falls back to a deterministic `repo-<label>-<12hex>` derived strictly from `canon_path(common_git_dir)`
///    so linked `git worktree` checkouts always share the exact same project directory.
pub fn resolve_cli_project_dir(
    vault_root: &Path,
    repo_top: &Path,
    common_git_dir: &Path,
) -> String {
    if vault_root.join(".config/projects.json").is_file() {
        let policy = VaultPolicy::load_cached(Some(vault_root));
        if let Some(res) = crate::resolver::resolve_project_for_cwd(vault_root, repo_top, &policy) {
            if res.lifecycle != ProjectLifecycle::Outer {
                return res.dir;
            }
        }
    }

    let canon_common = muninn_protocol::canon_path(common_git_dir);
    let common_path = Path::new(&canon_common);
    let base_name = if common_path.file_name().and_then(|s| s.to_str()) == Some(".git") {
        common_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
    } else {
        common_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
    };

    let mut label = String::with_capacity(16);
    for ch in base_name.chars() {
        if ch.is_ascii_alphanumeric() {
            if label.len() >= 16 {
                break;
            }
            label.push(ch.to_ascii_lowercase());
        }
    }
    let hex12 = &blake3::hash(canon_common.as_bytes()).to_hex()[..12];
    if label.is_empty() {
        format!("repo-{hex12}")
    } else {
        format!("repo-{label}-{hex12}")
    }
}

fn indexed_card_to_cli_note(card: &crate::index::IndexedCard) -> CliNote {
    let kw = card.kw_slice();
    let mut rev_opt = None;
    let mut at_opt = None;
    for seg in kw.split('|') {
        if let Some(r) = seg.strip_prefix("rev-") {
            if let Ok(n) = r.parse::<u64>() {
                rev_opt = Some(n);
            }
        } else if let Some(a) = seg.strip_prefix("at-") {
            if let Ok(ms) = a.parse::<i64>() {
                at_opt = Some(ms);
            }
        }
    }
    let is_topic_note = rev_opt.is_some();
    let key = if is_topic_note {
        card.title.to_lowercase()
    } else {
        card.slug.clone()
    };
    CliNote {
        key,
        text: card.summary.clone(),
        revision: rev_opt.unwrap_or(1),
        at: at_opt.unwrap_or(0),
        is_topic_note,
    }
}

fn check_cli_project_writable(
    vault_root: &Path,
    project_dir: &str,
    policy: &VaultPolicy,
) -> Result<()> {
    if policy.is_retired_slug(project_dir) {
        bail!("Project `{project_dir}` is retired and write-protected.");
    }
    if policy.corrupt {
        bail!("Vault security policy under `.config/` is corrupt (fail-closed write protection).");
    }
    let reg = ProjectsRegistry::load_cached(vault_root);
    if reg.corrupt {
        bail!(
            "Project registry `.config/projects.json` is corrupt (fail-closed write protection)."
        );
    }
    if let Some(resolved) = reg.find_by_dir_or_name(project_dir, policy) {
        if resolved.lifecycle == ProjectLifecycle::Retired {
            bail!("Project `{}` is retired and write-protected.", resolved.dir);
        }
    }
    Ok(())
}

fn max_project_revision(vault_root: &Path, project_dir: &str, idx: &ProjectIndex) -> u64 {
    let mut max_rev = idx
        .cards
        .iter()
        .map(|c| indexed_card_to_cli_note(c).revision)
        .max()
        .unwrap_or(0);

    let archive_dir = vault_root.join("archive").join(project_dir);
    if let Ok(rd) = fs::read_dir(&archive_dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if let Some((_, rev_str)) = stem.rsplit_once(".rev-") {
                    if let Ok(r) = rev_str.parse::<u64>() {
                        max_rev = max_rev.max(r);
                        continue;
                    }
                }
            }
            if let Ok(raw) = fs::read_to_string(&path) {
                if let Some(card) = crate::index::parse_markdown_card(&path, project_dir, &raw) {
                    max_rev = max_rev.max(indexed_card_to_cli_note(&card).revision);
                }
            }
        }
    }
    max_rev
}

/// Upsert (`text = Some(fact)`) or archive (`text = None`) a declarative CLI memory card in `muninn-vault`.
/// Validates `VaultPolicy` and registry health BEFORE creating any directory or lockfile on disk.
pub fn update_cli_note(
    vault_root: &Path,
    project_dir: &str,
    normalized_key: &str,
    text: Option<&str>,
) -> Result<Option<u64>> {
    let policy = VaultPolicy::load_cached(vault_root.exists().then_some(vault_root));
    if policy.inspect_text(normalized_key).is_some()
        || text.is_some_and(|fact| policy.inspect_text(fact).is_some())
    {
        bail!("Possible credential. Remove it before saving a memory.");
    }
    check_cli_project_writable(vault_root, project_dir, &policy)?;

    let proj_dir_path = vault_root.join("projects").join(project_dir);
    if text.is_none() && !proj_dir_path.is_dir() {
        return Ok(None);
    }

    let slug = CanonicalSlug::parse_for_write(&cli_note_slug(normalized_key))?;
    let _lock = VaultLock::acquire(vault_root, Duration::from_secs(5))?;
    let locked_policy = VaultPolicy::load_cached(Some(vault_root));
    check_cli_project_writable(vault_root, project_dir, &locked_policy)?;

    let target_path = proj_dir_path.join(format!("{}.md", slug.as_str()));
    let existing_opt = if fs::symlink_metadata(&target_path).is_ok() {
        let raw = fs::read_to_string(&target_path)
            .with_context(|| format!("Cannot read {}", target_path.display()))?;
        let parsed = crate::index::parse_markdown_card(&target_path, project_dir, &raw)
            .with_context(|| format!("Damaged memory card {}", target_path.display()))?;
        Some((raw, indexed_card_to_cli_note(&parsed)))
    } else {
        None
    };

    match (&existing_opt, text) {
        (None, None) => return Ok(None),
        (Some((_, prev_note)), Some(new_fact)) if prev_note.text == new_fact => return Ok(None),
        _ => {}
    }

    fs::create_dir_all(&proj_dir_path)?;
    let mut idx = ProjectIndex::load_or_build_thorough(vault_root, project_dir);

    if let Some((prev_raw, prev_note)) = &existing_opt {
        let archive_dir = vault_root.join("archive").join(project_dir);
        fs::create_dir_all(&archive_dir)?;
        let archive_path =
            archive_dir.join(format!("{}.rev-{}.md", slug.as_str(), prev_note.revision));
        if archive_path.try_exists()? {
            ensure!(
                fs::read_to_string(&archive_path)? == *prev_raw,
                "Conflicting memory archive for {}",
                archive_path.display()
            );
        } else {
            atomic_write_str(&archive_path, prev_raw)?;
        }
    }

    match text {
        None => {
            let prev_rev = existing_opt.as_ref().map(|(_, n)| n.revision).unwrap_or(1);
            fs::remove_file(&target_path)?;
            let rel_path = format!("projects/{project_dir}/{}.md", slug.as_str());
            let new_fp = compute_project_fingerprint(&proj_dir_path);
            idx.apply_removed_card(&rel_path, new_fp);
            let _ = idx.save_cache(vault_root);
            remove_clean_stamp(vault_root, project_dir);
            Ok(Some(prev_rev))
        }
        Some(new_fact) => {
            let next_rev = max_project_revision(vault_root, project_dir, &idx)
                .checked_add(1)
                .context("Revision overflow")?;
            let prev_at = existing_opt.as_ref().map(|(_, n)| n.at).unwrap_or(0);
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0)
                .max(prev_at);
            let today = today_local_ymd();
            let verification = VerificationState::new_decided(today.clone(), Vec::new())?;
            let keywords = vec![
                normalized_key.to_string(),
                format!("rev-{next_rev}"),
                format!("at-{now_ms}"),
            ];
            let markdown = render_card_markdown(
                slug.as_str(),
                normalized_key,
                new_fact,
                new_fact,
                &keywords,
                CardKind::Reference,
                false,
                &today,
                &verification,
                None,
                None,
            );
            atomic_write_str(&target_path, &markdown)?;
            let new_fp = compute_project_fingerprint(&proj_dir_path);
            idx.apply_upserted_card(&target_path, &markdown, None, new_fp);
            let _ = idx.save_cache(vault_root);
            remove_clean_stamp(vault_root, project_dir);
            Ok(Some(next_rev))
        }
    }
}

/// Zero-touch read of active (`archived == false`) or archived (`archived == true`) notes in `muninn-vault`.
/// Never creates directories or cache files when `projects/<project_dir>` or `archive/<project_dir>` is absent.
pub fn read_cli_notes(
    vault_root: &Path,
    project_dir: &str,
    archived: bool,
) -> Result<Vec<CliNote>> {
    if !archived {
        let proj_path = vault_root.join("projects").join(project_dir);
        if !proj_path.is_dir() {
            return Ok(Vec::new());
        }
        let idx = ProjectIndex::load_or_build_arc(vault_root, project_dir);
        return Ok(idx.active_cards().map(indexed_card_to_cli_note).collect());
    }

    let archive_dir = vault_root.join("archive").join(project_dir);
    if !archive_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut history = Vec::new();
    for entry in fs::read_dir(&archive_dir)? {
        let path = entry?.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let raw = fs::read_to_string(&path)?;
        if let Some(card) = crate::index::parse_markdown_card(&path, project_dir, &raw) {
            history.push(indexed_card_to_cli_note(&card));
        }
    }
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::clear_process_index_cache;
    use serde_json::json;
    use tempfile::TempDir;

    fn make_req(slug: &str, summary: &str) -> UpsertRequest {
        UpsertRequest {
            project: "acme-app".to_string(),
            slug: slug.to_string(),
            kind: "decision".to_string(),
            title: Some(format!("标题 {slug}")),
            summary: summary.to_string(),
            body: format!("详细正文 {slug}：{summary}"),
            keywords: vec!["测试词".to_string(), slug.to_string()],
            status: "decided".to_string(),
            decided_at: Some("2026-12-20".to_string()),
            verified_at: None,
            evidence: None,
            unverified_items: vec!["待线上日志核验".to_string()],
            supersede: None,
            supersede_reason: None,
            is_project_rule: false,
        }
    }

    fn assert_incremental_matches_fresh(vault_root: &Path, project_dir: &str) {
        let proj_path = vault_root.join("projects").join(project_dir);
        let warm_idx = ProjectIndex::load_or_build(vault_root, project_dir);

        clear_process_index_cache();
        let disk_idx = ProjectIndex::try_load_cached(vault_root, project_dir)
            .expect("v16 .idx cache must exist and decode cleanly after write");
        let fp = compute_project_fingerprint(&proj_path);
        let fresh_idx = ProjectIndex::build_fresh(vault_root, project_dir, fp);

        assert_eq!(
            warm_idx, fresh_idx,
            "in-process incremental ProjectIndex diverged from build_fresh"
        );
        assert_eq!(
            disk_idx, fresh_idx,
            "on-disk v16 segmented .idx diverged from build_fresh"
        );
    }

    #[test]
    fn incremental_upsert_supersede_and_brief_match_build_fresh() {
        clear_process_index_cache();
        let tmp = TempDir::new().unwrap();
        let vault_root = tmp.path().join("memory");
        fs::create_dir_all(vault_root.join(".config")).unwrap();
        let proj_dir = vault_root.join("projects/acme-app");
        fs::create_dir_all(&proj_dir).unwrap();

        fs::write(
            vault_root.join(".config/projects.json"),
            serde_json::to_vec_pretty(&json!({
                "projects": [
                    { "display": "AcmeApp", "path": "/tmp/acme-inc-test", "dir": "acme-app" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            proj_dir.join("MEMORY.md"),
            "# AcmeApp\n\n## 简报\n### 现状\n- 服务运行稳定〔legacy-cited-card〕\n### 未了事项\n- 待办一：核对渠道转化\n- 待办二：补齐回归测试\n### 名词表\n- 年度报告：2027 年度总结报告\n",
        )
        .unwrap();

        // Seed a card carrying `旧计划（已暂停）` to verify `has_paused_legacy_marker` Pass 2 parity
        fs::write(
            proj_dir.join("paused-campaign-plan.md"),
            "---\nname: paused-campaign-plan\ndescription: \"早期推广草稿\"\nmetadata:\n  title: \"早期推广草稿\"\n  keywords: \"渠道预算, 早期推广\"\n  group: 决策\n  modified: 2026-10-05\n---\n\n以下为旧计划（已暂停）：暂停早期推广测试。\n",
        )
        .unwrap();

        // 1. Insert initial cards (including cited card, core project rule, and module card)
        let r_cited = make_req("legacy-cited-card", "被一页纸引用的早期规则");
        upsert_card(&vault_root, &r_cited).unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        let mut r_core = make_req("core-checkout-rule", "结账统一维持 USD 定价");
        r_core.is_project_rule = true;
        r_core.keywords = vec!["USD".to_string(), "结账定价".to_string()];
        upsert_card(&vault_root, &r_core).unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        let mut r_mod = make_req("module-billing-checkout", "结账模块避坑规范");
        r_mod.kind = "module".to_string();
        r_mod.body =
            "paths: src/checkout/**\n\n## 规范\n- 严禁硬编码币种\n## 勿重试\n- 勿开旧自适应开关\n"
                .to_string();
        upsert_card(&vault_root, &r_mod).unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        // 2. Overwrite existing card (`decided` -> `verified`) and trigger Pass 2 domain keyword match on `paused-campaign-plan`
        let mut r_ads_newer = make_req("active-campaign-gate", "渠道预算新版开闸线");
        r_ads_newer.keywords = vec!["渠道预算".to_string(), "开闸线".to_string()];
        r_ads_newer.status = "verified".to_string();
        r_ads_newer.decided_at = Some("2026-12-18".to_string());
        r_ads_newer.verified_at = Some("2026-12-19".to_string());
        r_ads_newer.evidence = Some("commit a9b1ce2a · live HTTP 200".to_string());
        upsert_card(&vault_root, &r_ads_newer).unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        r_ads_newer.summary = "渠道预算新版开闸线（二次修订）".to_string();
        upsert_card(&vault_root, &r_ads_newer).unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        // 3. Backward inline supersession of a card currently cited in `MEMORY.md` (`clause_superseded_by`)
        let mut r_clause_sup = make_req("newer-partial-rule", "部分取代早期规则");
        r_clause_sup.body = "本决定正式取代〔legacy-cited-card〕中的旧条款。".to_string();
        upsert_card(&vault_root, &r_clause_sup).unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        // 4. `update_brief_section` dropping `〔legacy-cited-card〕` from `现状` (flips `clause_superseded_by` -> `superseded_by`!)
        update_brief_section(
            &vault_root,
            "acme-app",
            "status",
            "- 服务运行稳定，核心规则〔core-checkout-rule〕已生效",
        )
        .unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        // 5. `upsert_card --supersede` archiving an active decision card and replacing it
        let mut r_sup = make_req("active-campaign-gate-next", "渠道预算第三版定案");
        r_sup.keywords = vec!["渠道预算".to_string()];
        r_sup.supersede = Some("active-campaign-gate".to_string());
        r_sup.supersede_reason = Some("阶段二实测调整".to_string());
        let receipt = upsert_card(&vault_root, &r_sup).unwrap();
        assert!(receipt.archived_old.is_some());
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        // 6. `complete_todo_item` and `glossary` update
        let removed = complete_todo_item(&vault_root, "acme-app", "待办一").unwrap();
        assert_eq!(removed, 1);
        assert_incremental_matches_fresh(&vault_root, "acme-app");

        update_brief_section(
            &vault_root,
            "acme-app",
            "glossary",
            "- 年度报告：2027 年度总结报告\n- 实验组：区域测试分组",
        )
        .unwrap();
        assert_incremental_matches_fresh(&vault_root, "acme-app");
    }
}
