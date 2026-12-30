#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt;

use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};

/// Canonical topic slug enforcing Invariant A ("one enduring topic = one active file"):
/// - New writes must be lowercase kebab-case `[a-z0-9]+(-[a-z0-9]+)*` (`3..=72` chars)
/// - New writes forbid trailing date stamps (`-2026-12-25`), version suffixes (`-v2`, `-final`, `-new`),
///   or trailing git short-SHAs (`-4b74d4a`) so updates overwrite the enduring topic file atomically.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CanonicalSlug(String);

impl CanonicalSlug {
    pub fn parse_for_write(raw: &str) -> Result<Self> {
        let s = raw.trim().trim_end_matches(".md");
        ensure!(
            s.len() >= 3 && s.len() <= 72,
            "无效卡片 slug `{s}`：长度须在 3..=72 字符之间"
        );
        ensure!(
            s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !s.starts_with('-')
                && !s.ends_with('-')
                && !s.contains("--"),
            "无效卡片 slug `{s}`：只允许小写字母、数字与单连字符（如 `stripe-local-payment`）"
        );

        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() >= 4 {
            let n = parts.len();
            let y = parts[n - 3];
            let m = parts[n - 2];
            let d = parts[n - 1];
            if y.len() == 4
                && y.starts_with("20")
                && y.bytes().all(|b| b.is_ascii_digit())
                && m.len() == 2
                && m.bytes().all(|b| b.is_ascii_digit())
                && d.len() == 2
                && d.bytes().all(|b| b.is_ascii_digit())
            {
                bail!(
                    "违反不变量 A（同题唯一）：新写卡片 slug `{s}` 禁止携带日期后缀 `-{y}-{m}-{d}`；请改为持久主题名（如 `{}`）并直接原子覆盖。",
                    parts[..n - 3].join("-")
                );
            }
        }

        if let Some(last) = parts.last() {
            if matches!(*last, "new" | "final" | "copy" | "old" | "bak" | "tmp") {
                bail!("违反不变量 A（同题唯一）：卡片 slug `{s}` 禁止携带 `-{last}` 版本后缀，请在原主题卡上原子覆盖。");
            }
            if last.len() >= 2
                && last.starts_with('v')
                && last[1..].bytes().all(|b| b.is_ascii_digit())
            {
                bail!("违反不变量 A（同题唯一）：卡片 slug `{s}` 禁止携带 `-{last}` 版本号后缀，请在原主题卡上原子覆盖。");
            }
        }

        Ok(Self(s.to_string()))
    }

    pub fn from_existing_unchecked(raw: impl Into<String>) -> Self {
        let mut s = raw.into();
        if let Some(stripped) = s.strip_suffix(".md") {
            s = stripped.to_string();
        }
        Self(s)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Strip project prefix and trailing `-YYYY-MM-DD` date suffix to derive the canonical topic stem.
    pub fn topic_stem(&self, project_dir: &str) -> String {
        let mut s = self.0.as_str();
        let proj_prefix = format!("{project_dir}-");
        if let Some(rest) = s.strip_prefix(&proj_prefix) {
            s = rest;
        }
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() >= 4 {
            let n = parts.len();
            if parts[n - 3].len() == 4
                && parts[n - 3].starts_with("20")
                && parts[n - 3].bytes().all(|b| b.is_ascii_digit())
                && parts[n - 2].len() == 2
                && parts[n - 2].bytes().all(|b| b.is_ascii_digit())
                && parts[n - 1].len() == 2
                && parts[n - 1].bytes().all(|b| b.is_ascii_digit())
            {
                return parts[..n - 3].join("-");
            }
        }
        s.to_string()
    }
}

impl fmt::Display for CanonicalSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    Decision,
    Lesson,
    Practice,
    Reference,
    Module,
}

impl CardKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "decision" | "决策" => Ok(Self::Decision),
            "lesson" | "教训" => Ok(Self::Lesson),
            "practice" | "做法" => Ok(Self::Practice),
            "reference" | "参考" | "ref" => Ok(Self::Reference),
            "module" | "模块" => Ok(Self::Module),
            other => bail!(
                "未知卡片类型 `{other}`（可选：decision/决策, lesson/教训, practice/做法, reference/参考, module/模块）"
            ),
        }
    }

    pub fn cn_group(&self) -> &'static str {
        match self {
            Self::Decision => "决策",
            Self::Lesson => "教训",
            Self::Practice => "做法",
            Self::Reference => "参考",
            Self::Module => "模块",
        }
    }

    pub fn en_str(&self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Lesson => "lesson",
            Self::Practice => "practice",
            Self::Reference => "reference",
            Self::Module => "module",
        }
    }
}

/// Invariant B ("已拍板 ≠ 已上线验证"):
/// Structurally separates owner decisions awaiting production verification from verified production facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationState {
    Decided {
        decided_at: String,
        #[serde(default)]
        unverified_items: Vec<String>,
    },
    Verified {
        decided_at: String,
        verified_at: String,
        evidence: String,
    },
}

impl VerificationState {
    pub fn new_decided(
        decided_at: impl Into<String>,
        unverified_items: Vec<String>,
    ) -> Result<Self> {
        let d = decided_at.into();
        ensure!(is_valid_ymd(&d), "无效拍板日期 `{d}`（须为 YYYY-MM-DD）");
        let items = if unverified_items.is_empty() {
            vec!["尚无生产线上日志或实测证据，严禁当成既成上线事实推理".to_string()]
        } else {
            unverified_items
        };
        Ok(Self::Decided {
            decided_at: d,
            unverified_items: items,
        })
    }

    pub fn new_verified(
        decided_at: impl Into<String>,
        verified_at: impl Into<String>,
        evidence: impl Into<String>,
        today_ymd: &str,
    ) -> Result<Self> {
        let d = decided_at.into();
        let v = verified_at.into();
        let ev = evidence.into().trim().to_string();

        ensure!(
            is_valid_ymd(&d),
            "违反不变量 B：无效拍板日期 `{d}`（须为 YYYY-MM-DD）"
        );
        ensure!(
            is_valid_ymd(&v),
            "违反不变量 B：无效验证日期 `{v}`（须为 YYYY-MM-DD）"
        );
        ensure!(
            v.as_str() <= today_ymd,
            "违反不变量 B（禁止预支未来验证）：`verified_at` ({v}) 晚于今天 ({today_ymd})，拒绝落盘。"
        );
        ensure!(
            d.as_str() <= v.as_str(),
            "违反不变量 B：`verified_at` ({v}) 不得早于 `decided_at` ({d})。"
        );
        ensure!(
            has_concrete_evidence(&ev),
            "违反不变量 B（无证据禁标已验证）：`--evidence` 过短或缺少可核查锚点（如提交 SHA、线上版本号、日志/接口读数或路径），当前值 `{ev}` 被拒。"
        );

        Ok(Self::Verified {
            decided_at: d,
            verified_at: v,
            evidence: ev,
        })
    }

    pub fn badge(&self) -> String {
        match self {
            Self::Decided { .. } => "[⚠️ 已定未验]".to_string(),
            Self::Verified { verified_at, .. } => format!("[✅ 生产已验 {verified_at}]"),
        }
    }

    pub fn status_str(&self) -> &'static str {
        match self {
            Self::Decided { .. } => "decided",
            Self::Verified { .. } => "verified",
        }
    }
}

pub fn is_valid_ymd(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    if !b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn has_concrete_evidence(ev: &str) -> bool {
    let t = ev.trim();
    if t.chars().count() < 8 {
        return false;
    }
    let low = t.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "ok" | "done" | "yes" | "true" | "tested" | "verified" | "已验证" | "已上线" | "没问题"
    ) {
        return false;
    }
    if !find_git_commit_shas(t).is_empty() {
        return true;
    }
    if t.contains("https://") || t.contains("http://") {
        return true;
    }
    let has_path = t
        .split_whitespace()
        .any(|w| w.contains('/') && w.len() >= 5 && !w.starts_with('/'));
    if has_path {
        return true;
    }
    let has_digits = t.chars().any(|c| c.is_ascii_digit());
    let has_ver_anchor = [
        "commit", "http", "version", "wrangler", "deploy", "passed", "提交", "版本", "迁移",
        "线上", "通过", "实测", "日志",
    ]
    .iter()
    .any(|kw| low.contains(kw) || t.contains(kw));
    has_digits && has_ver_anchor
}

pub const ONEPAGER_MAX_LINES: usize = 120;
pub const ONEPAGER_MAX_BYTES: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnePagerViolation {
    MissingSection(&'static str),
    LineBudgetExceeded { actual: usize, limit: usize },
    ByteBudgetExceeded { actual: usize, limit: usize },
    CommitHashInStatus(String),
    OrphanCoreDecisionCard(String),
}

impl fmt::Display for OnePagerViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSection(sec) => write!(f, "一页纸缺失必填章节 `{sec}`"),
            Self::LineBudgetExceeded { actual, limit } => {
                write!(
                    f,
                    "一页纸简报超行数上限（当前 {actual} 行 > 上限 {limit} 行，严禁堆砌流水账）"
                )
            }
            Self::ByteBudgetExceeded { actual, limit } => {
                write!(
                    f,
                    "一页纸简报超字节上限（当前 {actual} B > 上限 {limit} B）"
                )
            }
            Self::CommitHashInStatus(sha) => {
                write!(f, "一页纸 `### 现状` 混入裸提交号 `{sha}`（提交细节归主题卡证据栏，现状只写业务/系统当前态）")
            }
            Self::OrphanCoreDecisionCard(slug) => {
                write!(f, "核心决策/项目硬规则卡 `〔{slug}〕` 未同步引用进 MEMORY.md 一页纸（零夜间整理闭环违规）")
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedOnePager {
    pub title: String,
    pub status_section: String,
    pub decisions_section: String,
    pub todos_section: String,
    pub glossary_section: String,
    pub extra_sections: Vec<(String, String)>,
    pub raw_auto_cards_block: Option<String>,
    pub stripped_lines: usize,
    pub stripped_bytes: usize,
}

pub fn extract_auto_cards_block(raw_md: &str) -> Option<String> {
    if let (Some(start), Some(end)) = (
        raw_md.find("<!-- auto:cards -->"),
        raw_md.find("<!-- /auto:cards -->"),
    ) {
        if end >= start {
            let block_end = end + "<!-- /auto:cards -->".len();
            return Some(raw_md[start..block_end].trim().to_string());
        }
    }
    None
}

pub fn strip_auto_cards_block(raw_md: &str) -> String {
    if let (Some(start), Some(end)) = (
        raw_md.find("<!-- auto:cards -->"),
        raw_md.find("<!-- /auto:cards -->"),
    ) {
        if end >= start {
            let after = &raw_md[end + "<!-- /auto:cards -->".len()..];
            let mut combined = String::with_capacity(start + after.len());
            combined.push_str(raw_md[..start].trim_end());
            combined.push_str("\n\n");
            combined.push_str(after.trim_start());
            return combined.trim().to_string();
        }
    }
    raw_md.trim().to_string()
}

pub fn parse_one_pager(raw_md: &str) -> ParsedOnePager {
    let raw_auto_cards_block = extract_auto_cards_block(raw_md);
    let mut stripped_lines = 0usize;
    let mut stripped_bytes = 0usize;
    let mut in_auto_block = false;

    let mut title = String::new();
    let mut cur_sec = "";
    let mut cur_extra_idx: Option<usize> = None;
    let mut status_lines = Vec::new();
    let mut decision_lines = Vec::new();
    let mut todo_lines = Vec::new();
    let mut glossary_lines = Vec::new();
    let mut extra_sections: Vec<(String, Vec<&str>)> = Vec::new();

    for line in raw_md.lines() {
        let trimmed = line.trim();
        if trimmed.contains("<!-- auto:cards -->") {
            in_auto_block = true;
            continue;
        }
        if in_auto_block {
            if trimmed.contains("<!-- /auto:cards -->") {
                in_auto_block = false;
            }
            continue;
        }
        if stripped_lines == 0 && trimmed.is_empty() {
            continue;
        }
        stripped_lines += 1;
        stripped_bytes += line.len() + 1;

        if title.is_empty() && trimmed.starts_with("# ") {
            title = trimmed.trim_start_matches("# ").trim().to_string();
            continue;
        }
        if let Some(h3) = trimmed.strip_prefix("### ") {
            let h = h3.trim();
            cur_extra_idx = None;
            if h.starts_with("现状") {
                cur_sec = "status";
            } else if h.starts_with("生效") || h.contains("决定") {
                cur_sec = "decisions";
            } else if h.starts_with("未了事项") || h.starts_with("待办") {
                cur_sec = "todos";
            } else if h.starts_with("名词表") {
                cur_sec = "glossary";
            } else {
                cur_sec = "extra";
                extra_sections.push((h.to_string(), Vec::new()));
                cur_extra_idx = Some(extra_sections.len() - 1);
            }
            continue;
        }
        if let Some(h2) = trimmed.strip_prefix("## ") {
            let h2t = h2.trim();
            if h2t.starts_with("简报") {
                cur_sec = "";
                cur_extra_idx = None;
            } else {
                cur_sec = "extra";
                extra_sections.push((format!("## {h2t}"), Vec::new()));
                cur_extra_idx = Some(extra_sections.len() - 1);
            }
            continue;
        }
        match cur_sec {
            "status" => status_lines.push(line),
            "decisions" => decision_lines.push(line),
            "todos" => todo_lines.push(line),
            "glossary" => glossary_lines.push(line),
            "extra" => {
                if let Some(idx) = cur_extra_idx {
                    extra_sections[idx].1.push(line);
                }
            }
            _ => {}
        }
    }

    ParsedOnePager {
        title,
        status_section: status_lines.join("\n").trim().to_string(),
        decisions_section: decision_lines.join("\n").trim().to_string(),
        todos_section: todo_lines.join("\n").trim().to_string(),
        glossary_section: glossary_lines.join("\n").trim().to_string(),
        extra_sections: extra_sections
            .into_iter()
            .map(|(h, ls)| (h, ls.join("\n").trim().to_string()))
            .collect(),
        raw_auto_cards_block,
        stripped_lines,
        stripped_bytes,
    }
}

/// Validate `MEMORY.md` against Invariant C structural rules and orphan core-decision checks.
pub fn validate_one_pager(
    raw_md: &str,
    active_core_rule_slugs: &BTreeSet<String>,
) -> (ParsedOnePager, Vec<OnePagerViolation>) {
    let stripped = strip_auto_cards_block(raw_md);
    let parsed = parse_one_pager(raw_md);
    let mut violations = Vec::new();

    if !has_h3_heading(&stripped, &["现状"]) {
        violations.push(OnePagerViolation::MissingSection("### 现状"));
    }
    if !has_h3_heading(&stripped, &["未了事项", "待办"]) {
        violations.push(OnePagerViolation::MissingSection("### 未了事项"));
    }
    if !has_h3_heading(&stripped, &["名词表"]) {
        violations.push(OnePagerViolation::MissingSection("### 名词表"));
    }

    if parsed.stripped_lines > ONEPAGER_MAX_LINES {
        violations.push(OnePagerViolation::LineBudgetExceeded {
            actual: parsed.stripped_lines,
            limit: ONEPAGER_MAX_LINES,
        });
    }
    if parsed.stripped_bytes > ONEPAGER_MAX_BYTES {
        violations.push(OnePagerViolation::ByteBudgetExceeded {
            actual: parsed.stripped_bytes,
            limit: ONEPAGER_MAX_BYTES,
        });
    }

    for sha in find_git_commit_shas(&parsed.status_section) {
        violations.push(OnePagerViolation::CommitHashInStatus(sha));
    }

    let cited_in_md = collect_all_cited_slugs(raw_md);
    for slug in active_core_rule_slugs {
        if !cited_in_md.contains(slug.as_str()) {
            violations.push(OnePagerViolation::OrphanCoreDecisionCard(slug.clone()));
        }
    }

    (parsed, violations)
}

/// Single-pass `O(N)` extraction of all `〔slug〕` and `[[slug]]` citations in `raw_md`
/// (replaces `K × 40 KB` repeated substring scans with a single 30µs scan).
pub fn collect_all_cited_slugs(raw_md: &str) -> std::collections::HashSet<&str> {
    let mut set = std::collections::HashSet::with_capacity(64);
    let mut rem = raw_md;
    while let Some(s_idx) = rem.find('〔') {
        let after = &rem[s_idx + '〔'.len_utf8()..];
        let Some(e_idx) = after.find('〕') else {
            break;
        };
        let cand = after[..e_idx].trim().trim_end_matches(".md");
        if !cand.is_empty() {
            set.insert(cand);
        }
        rem = &after[e_idx + '〕'.len_utf8()..];
    }
    let mut rem2 = raw_md;
    while let Some(s_idx) = rem2.find("[[") {
        let after = &rem2[s_idx + 2..];
        let Some(e_idx) = after.find("]]") else {
            break;
        };
        let cand = after[..e_idx]
            .split('|')
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(".md");
        if !cand.is_empty() {
            set.insert(cand);
        }
        rem2 = &after[e_idx + 2..];
    }
    set
}

fn has_h3_heading(stripped: &str, prefixes: &[&str]) -> bool {
    stripped.lines().any(|l| {
        l.trim()
            .strip_prefix("### ")
            .is_some_and(|rest| prefixes.iter().any(|p| rest.trim().starts_with(p)))
    })
}

/// Detect 7..=40 char lowercase hex tokens that contain AT LEAST ONE `'a'..='f'` AND AT LEAST ONE `'0'..='9'`,
/// bounded by non-ASCII-alphanumeric/underscore/hyphen characters (so GA4 IDs like `547849611`,
/// Clarity IDs like `z280w3fjhs`, or slugs like `decision-feat-member-point-4b74d4` never false-trigger!).
pub fn find_git_commit_shas(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut i = 0;
    while i < bytes.len() {
        let prev_ok = i == 0 || !is_ident(bytes[i - 1]);
        if prev_ok && bytes[i].is_ascii_hexdigit() && !bytes[i].is_ascii_uppercase() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit() || (b'a'..=b'f').contains(&bytes[i]))
            {
                i += 1;
            }
            let next_ok = i == bytes.len() || !is_ident(bytes[i]);
            let len = i - start;
            if next_ok && (7..=40).contains(&len) {
                let tok = &text[start..i];
                let has_digit = tok.bytes().any(|b| b.is_ascii_digit());
                let has_hex_alpha = tok.bytes().any(|b| (b'a'..=b'f').contains(&b));
                if has_digit && has_hex_alpha {
                    found.push(tok.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    found
}
