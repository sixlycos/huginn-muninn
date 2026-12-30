#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::thread;

use muninn_protocol::{normalize, GateAction, HarnessKind};
use muninn_vault::firewall::inspect_text_for_secrets;
use muninn_vault::hooks::{
    build_session_start_capsule, evaluate_pre_tool_use, evaluate_stop_gate,
    match_pre_invocation_topic,
};
use muninn_vault::index::ProjectIndex;
use muninn_vault::store::{
    complete_todo_item, search_vault, show_card_formatted, update_brief_section, upsert_card,
    UpsertRequest,
};
use muninn_vault::types::ONEPAGER_MAX_LINES;
use serde_json::json;
use tempfile::TempDir;

/// Deterministic SplitMix64 PRNG so every adversarial property test run is 100% reproducible offline
/// under `cargo test --workspace --locked` with zero external crates.
#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        let mut z = self.0;
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            0
        } else {
            (self.next_u64() as usize) % upper_exclusive
        }
    }
}

struct TestVault {
    _tmp: TempDir,
    vault_root: PathBuf,
    acme_repo: PathBuf,
    beta_repo: PathBuf,
    retired_repo: PathBuf,
    priv_repo: PathBuf,
    rust_repo: PathBuf,
    protected_dir: PathBuf,
}

fn setup_test_vault() -> TestVault {
    let tmp = TempDir::new().expect("tempdir");
    let vault_root = tmp.path().join("memory");
    fs::create_dir_all(vault_root.join(".config")).unwrap();
    fs::create_dir_all(vault_root.join("profile")).unwrap();
    for p in ["acme-app", "beta-site", "legacy-retired", "private-journal"] {
        fs::create_dir_all(vault_root.join("projects").join(p)).unwrap();
    }

    let ws = tmp.path().join("ws");
    let acme_repo = ws.join("acme-global");
    let beta_repo = ws.join("beta-site");
    let retired_repo = ws.join("legacy-retired");
    let priv_repo = ws.join("priv-journal");
    let rust_repo = ws.join("pure-rust-tool");
    let protected_dir = tmp.path().join("private-ops-vault");
    fs::create_dir_all(&protected_dir).unwrap();
    for r in [
        &acme_repo,
        &beta_repo,
        &retired_repo,
        &priv_repo,
        &rust_repo,
    ] {
        fs::create_dir_all(r.join(".git")).unwrap();
    }

    let projects_json = json!({
        "aliases": {
            "acme-global": "AcmeApp"
        },
        "exclude_prefixes": [],
        "projects": [
            { "display": "AcmeApp", "path": acme_repo.to_string_lossy(), "dir": "acme-app" },
            { "display": "BetaSite", "path": beta_repo.to_string_lossy(), "dir": "beta-site" },
            { "display": "LegacyArchived", "path": retired_repo.to_string_lossy(), "dir": "legacy-retired", "retired": true },
            { "display": "私人绝密禁词项目", "path": priv_repo.to_string_lossy(), "dir": "private-journal", "private": true }
        ]
    });
    fs::write(
        vault_root.join(".config/projects.json"),
        serde_json::to_vec_pretty(&projects_json).unwrap(),
    )
    .unwrap();

    let policy_json = json!({
        "forbidden_domains": ["blocked-domain.invalid"],
        "forbidden_ssh_hosts": ["restricted-host.example"],
        "protected_private_dirs": [
            protected_dir.to_string_lossy(),
            "~/private-ops-dir"
        ],
        "blocked_ports": [9998],
        "retired_slugs": ["legacy-retired"],
        "outer_dirs": ["workspace-root", "misc"],
        "private_dirs": ["private-journal"]
    });
    fs::write(
        vault_root.join(".config/policy.json"),
        serde_json::to_vec_pretty(&policy_json).unwrap(),
    )
    .unwrap();

    let muninn_json = json!({
        "agy_rules": {
            "banned_words": ["绝密禁词", "CANARY_SECRET_WORD"],
            "exclude_dirs": ["workspace-root", "misc", "private-journal"]
        },
        "terminology_aliases": [
            {
                "triggers": ["本币", "本地货币", "多币种", "韩币", "韩元"],
                "expansions": ["本地支付", "多币种", "krw", "adaptive pricing"]
            },
            {
                "triggers": ["ann27", "年度报告", "27年报", "2027年报"],
                "expansions": ["2027年报", "2027 年报"]
            },
            {
                "triggers": ["定价", "售价", "价格"],
                "expansions": ["定价", "价目", "单次"]
            },
            {
                "triggers": ["促销码", "优惠码", "打几折", "折扣码"],
                "expansions": ["促销码", "优惠码"]
            },
            {
                "triggers": ["贝塔站", "beta-codename"],
                "expansions": ["betasite", "beta-site"]
            }
        ]
    });
    fs::write(
        vault_root.join(".config/muninn.json"),
        serde_json::to_vec_pretty(&muninn_json).unwrap(),
    )
    .unwrap();

    fs::write(
        vault_root.join("profile/profile.md"),
        "# 关于我\n\n## 身份\n- 含绝密禁词 CANARY_SECRET_WORD 不得外泄。\n\n## 和我说话\n- 界面对比统一走 Orca 内嵌 HTML（::orca-visual）。\n- 中文汇报统一用 token，避免生硬直译。\n",
    )
    .unwrap();

    fs::write(
        vault_root.join("projects/acme-app/MEMORY.md"),
        "# AcmeApp\n\n## 简报\n### 现状\n- 聚焦核心区域正式发布。\n### 未了事项\n- 核对 USD 结账下本地支付方式显示情况\n### 名词表\n- 通知邮箱：`contact@example.invalid`\n",
    )
    .unwrap();

    fs::write(
        vault_root.join("projects/beta-site/MEMORY.md"),
        "# BetaSite\n\n## 简报\n### 现状\n- 维护核心站点套件与 BetaSite。\n### 未了事项\n- 待实机验证\n### 名词表\n- 贝塔站：BetaSite\n",
    )
    .unwrap();

    fs::write(
        vault_root.join("projects/private-journal/MEMORY.md"),
        "# 私人项目\n## 简报\n### 现状\n- 含 CANARY_SECRET_WORD。\n### 未了事项\n- 无\n### 名词表\n- 无：无\n",
    )
    .unwrap();

    TestVault {
        _tmp: tmp,
        vault_root,
        acme_repo,
        beta_repo,
        retired_repo,
        priv_repo,
        rust_repo,
        protected_dir,
    }
}

fn base_req(project: &str, slug: &str, summary: &str) -> UpsertRequest {
    UpsertRequest {
        project: project.to_string(),
        slug: slug.to_string(),
        kind: "decision".to_string(),
        title: None,
        summary: summary.to_string(),
        body: String::new(),
        keywords: Vec::new(),
        status: "decided".to_string(),
        decided_at: Some("2026-12-20".to_string()),
        verified_at: None,
        evidence: None,
        unverified_items: Vec::new(),
        supersede: None,
        supersede_reason: None,
        is_project_rule: false,
    }
}

/// Property 1: Invariant A — Multiple sequential pricing/decision reversals NEVER resurrect stale decisions,
/// date/version slug suffixes are rejected at construction time, and archive preserves full lineage.
#[test]
fn prop_1_triple_flip_pricing_never_resurrects_stale_decisions() {
    let tv = setup_test_vault();

    // Date-stamped and versioned slugs must be rejected structurally!
    for illegal_slug in [
        "membership-quota-2026-12-25",
        "membership-quota-v2",
        "membership-quota-final",
        "membership-quota-new",
        "Bad_UpperCase",
    ] {
        let req = base_req("acme-app", illegal_slug, "非法命名测试");
        assert!(
            upsert_card(&tv.vault_root, &req).is_err(),
            "illegal slug `{illegal_slug}` must be rejected"
        );
    }

    for seed in 0..32u64 {
        let mut rng = Rng::new(seed);
        let flips = 3 + rng.range(4); // 3..=6 sequential reversals
        let mut history_markers = Vec::new();
        let mut prev_slug: Option<String> = None;

        for step in 0..flips {
            let marker = format!("PRICE_TAG_S{seed}_V{step}_{}", 100 + rng.range(899));
            let cur_slug = if step % 2 == 0 {
                format!("topic-seed-{seed}-alpha")
            } else {
                format!("topic-seed-{seed}-beta")
            };
            let mut req = base_req(
                "acme-app",
                &cur_slug,
                &format!("会员周期额度定案：{marker}"),
            );
            req.keywords = vec![format!("seedkw{seed}"), "会员周期额度".to_string()];
            if let Some(old) = &prev_slug {
                req.supersede = Some(old.clone());
                req.supersede_reason = Some(format!("第 {step} 次拍板推翻旧价"));
            }
            upsert_card(&tv.vault_root, &req).expect("atomic upsert flip should succeed");
            history_markers.push(marker);
            prev_slug = Some(cur_slug);

            let latest = history_markers.last().unwrap();
            let hits = search_vault(
                &tv.vault_root,
                Some("acme-app"),
                &format!("seedkw{seed} 会员周期额度"),
                10,
            )
            .unwrap();
            let dumped = serde_json::to_string(&hits).unwrap();
            assert!(
                dumped.contains(latest),
                "seed={seed} step={step}: latest decision `{latest}` missing from active search: {dumped}"
            );
            for stale in &history_markers[..history_markers.len() - 1] {
                assert!(
                    !dumped.contains(stale),
                    "seed={seed} step={step}: stale decision `{stale}` resurrected in active search: {dumped}"
                );
            }
        }
    }
}

/// Property 2: Invariant C — 500-turn randomized One-Pager mutation sequence NEVER bloats past 120 lines,
/// NEVER drops any required section, and rejects commit hashes in `现状` + 160-line log dumps.
#[test]
fn prop_2_500_turn_one_pager_never_bloats_into_changelog() {
    let tv = setup_test_vault();
    let mut rng = Rng::new(20261225);

    for turn in 0..500usize {
        match rng.range(5) {
            0 => {
                // Valid status rewrite
                let bullets = 1 + rng.range(4);
                let content = (0..bullets)
                    .map(|i| format!("- 第 {turn} 轮线上状态项 {i}：结账服务正常"))
                    .collect::<Vec<_>>()
                    .join("\n");
                update_brief_section(&tv.vault_root, "acme-app", "status", &content)
                    .expect("valid status rewrite must pass");
            }
            1 => {
                // Valid todos rewrite + completion
                let todo_text =
                    format!("- 待办甲-{turn}：核对 Apple Pay\n- 待办乙-{turn}：复盘转化漏斗");
                update_brief_section(&tv.vault_root, "acme-app", "todos", &todo_text).unwrap();
                let removed =
                    complete_todo_item(&tv.vault_root, "acme-app", &format!("待办乙-{turn}"))
                        .unwrap();
                assert_eq!(removed, 1);
            }
            2 => {
                // Valid glossary rewrite
                let g = format!("- 通知邮箱：`contact@example.invalid`\n- 轮次号：T{turn}");
                update_brief_section(&tv.vault_root, "acme-app", "glossary", &g).unwrap();
            }
            3 => {
                // Adversarial 150-line changelog spam -> MUST be rejected!
                let spam = (0..150)
                    .map(|i| format!("- 流水账第 {i} 行"))
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    update_brief_section(&tv.vault_root, "acme-app", "status", &spam).is_err(),
                    "turn={turn}: >120 line spam must be rejected"
                );
            }
            _ => {
                // Adversarial raw git commit SHA in `现状` -> MUST be rejected!
                let bad_sha = format!("- 刚合入提交 31d52c91 修完接口 (turn {turn})");
                assert!(
                    update_brief_section(&tv.vault_root, "acme-app", "status", &bad_sha).is_err(),
                    "turn={turn}: raw commit SHA in status must be rejected"
                );
            }
        }

        let raw = fs::read_to_string(tv.vault_root.join("projects/acme-app/MEMORY.md")).unwrap();
        assert!(
            raw.lines().count() <= ONEPAGER_MAX_LINES,
            "turn={turn}: MEMORY.md bloated to {} lines!",
            raw.lines().count()
        );
        assert!(
            raw.contains("### 现状") && raw.contains("### 未了事项") && raw.contains("### 名词表")
        );
    }
}

/// Property 3: 12 concurrent writers hammering the same project simultaneously produce 0 YAML corruption,
/// 0 lost cards, and 0 leftover `.tmp` files.
#[test]
fn prop_3_concurrent_multi_window_writes_zero_corruption() {
    let tv = setup_test_vault();
    let root = Arc::new(tv.vault_root.clone());
    let workers = 12usize;
    let rounds = 4usize;
    let barrier = Arc::new(Barrier::new(workers));

    let mut handles = Vec::new();
    for w in 0..workers {
        let root_cl = Arc::clone(&root);
        let bar_cl = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            bar_cl.wait();
            for r in 0..rounds {
                let mut req = base_req(
                    "acme-app",
                    &format!("conc-worker-{w}"),
                    &format!("并发窗口 {w} 第 {r} 轮原子更新"),
                );
                req.kind = "reference".to_string();
                req.body = format!("详细正文 worker={w} round={r}");
                req.keywords = vec![format!("kw{w}"), "并发压测".to_string()];
                upsert_card(&root_cl, &req).expect("concurrent upsert must succeed");
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread must not panic");
    }

    let proj_dir = tv.vault_root.join("projects/acme-app");
    for w in 0..workers {
        let card_p = proj_dir.join(format!("conc-worker-{w}.md"));
        assert!(card_p.is_file(), "missing card for worker {w}");
        let text = fs::read_to_string(&card_p).unwrap();
        assert!(
            text.starts_with("---\n") && text.contains("\n---\n") && text.contains("round=3"),
            "corrupted or stale card for worker {w}: {text}"
        );
    }
    for entry in fs::read_dir(&proj_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains(".tmp."),
            "leftover temp file found after concurrent writes: {name}"
        );
    }
    let idx = ProjectIndex::load_or_build(&tv.vault_root, "acme-app");
    assert!(idx.active_cards().count() >= workers);
}

/// Property 4: Colloquial/jargon synonym permutations achieve 100% recall in-project,
/// Antigravity `invocationNum > 0` injects 0 tokens, and cross-project/cross-stack bleed is strictly 0.0%.
#[test]
fn prop_4_synonym_jargon_permutations_and_zero_cross_stack_bleed() {
    let tv = setup_test_vault();

    let mut r1 = base_req(
        "acme-app",
        "billing-local-payment",
        "当前维持统一美元 USD 收费并显式关闭 Adaptive Pricing，动态 KRW 留待区域起量后再做",
    );
    r1.keywords = vec![
        "Billing".into(),
        "本地支付".into(),
        "KRW".into(),
        "Adaptive Pricing".into(),
    ];
    upsert_card(&tv.vault_root, &r1).unwrap();

    let mut r2 = base_req(
        "acme-app",
        "annual-2027-pricing-promo",
        "2027 年报单次买断 $19.00，合作白名单双通道自动 9 折（$17.10）",
    );
    r2.keywords = vec![
        "2027年报".into(),
        "19.00".into(),
        "优惠码".into(),
        "9折".into(),
    ];
    upsert_card(&tv.vault_root, &r2).unwrap();

    let mut r3 = base_req(
        "beta-site",
        "beta-freeze-plan",
        "拍板 BetaSite 采用方案 C：冻结架构大改至下季度复盘",
    );
    r3.keywords = vec![
        "BetaSite".into(),
        "方案C".into(),
        "冻结".into(),
        "下季度".into(),
    ];
    upsert_card(&tv.vault_root, &r3).unwrap();

    let templates = [
        "请问{}现在怎么定的？",
        "帮我确认一下{}的规则",
        "{}还能改吗？",
        "之前对{}拍板了什么？",
    ];
    let cases: &[(&Path, &str, &str)] = &[
        (&tv.acme_repo, "结账页本币付款", "Adaptive Pricing"),
        (&tv.acme_repo, "本地货币和韩元结账", "USD"),
        (&tv.acme_repo, "ann27 定价和优惠码", "19.00"),
        (&tv.acme_repo, "27年报打几折", "9 折"),
        (&tv.beta_repo, "贝塔站年底改不改架构", "方案 C"),
    ];

    for (c_idx, (repo, phrase, expected)) in cases.iter().enumerate() {
        for (t_idx, tpl) in templates.iter().enumerate() {
            let prompt = tpl.replace("{}", phrase);
            for harness in [
                HarnessKind::Antigravity,
                HarnessKind::Codex,
                HarnessKind::Claude,
            ] {
                let payload = json!({
                    "invocationNum": 0,
                    "prompt": prompt,
                    "lastUserInput": prompt,
                });
                let sid = format!("prop4-{c_idx}-{t_idx}-{harness:?}");
                let recalled =
                    match_pre_invocation_topic(&tv.vault_root, repo, harness, &sid, &payload)
                        .unwrap_or_default();
                assert!(
                    recalled.contains(expected),
                    "harness={:?} prompt=`{prompt}` failed to recall `{expected}`, got: `{recalled}`",
                    harness
                );
                // Session deduplication: repeating the exact same topic in the same session MUST inject 0 duplicate chars!
                assert!(
                    match_pre_invocation_topic(&tv.vault_root, repo, harness, &sid, &payload)
                        .is_none(),
                    "duplicate injection in same session `{sid}` for `{prompt}`"
                );
            }
        }
    }

    // In-repo developer coding & stack-trace prompts inside active `acme_repo` MUST have 0.0% false triggers!
    for (n_idx, dev_prompt) in [
        "帮我把 src/lib/utils.ts 第 42 行的 TypeScript 类型报错修一下，顺便跑一下单元测试",
        "TypeError: Cannot read properties of undefined (reading status) at checkoutHandler (src/routes/api/billing.ts:88:12) 请排查为什么空指针",
        "改一下页面 UI 样式和按钮间距，查下报错日志 id",
    ]
    .iter()
    .enumerate()
    {
        let payload = json!({ "invocationNum": 0, "prompt": dev_prompt, "lastUserInput": dev_prompt });
        let got = match_pre_invocation_topic(
            &tv.vault_root,
            &tv.acme_repo,
            HarnessKind::Codex,
            &format!("inrepo-dev-{n_idx}"),
            &payload,
        );
        assert!(
            got.is_none(),
            "in-repo dev prompt `{dev_prompt}` falsely triggered business card: {got:?}"
        );
    }

    // Unmigrated `MEMORY.md` with `<!-- auto:cards -->`: newly upserted card MUST be immediately visible to PreInvocation!
    let orig_acme = fs::read_to_string(tv.vault_root.join("projects/acme-app/MEMORY.md")).unwrap();
    fs::write(
        tv.vault_root.join("projects/acme-app/MEMORY.md"),
        format!(
            "# AcmeApp\n\n<!-- auto:cards -->\n- 旧自动列表项\n<!-- /auto:cards -->\n\n{orig_acme}"
        ),
    )
    .unwrap();
    let mut fresh_card = base_req(
        "acme-app",
        "partner-live-orders",
        "合作渠道新下两笔测试订单 ORDER-1001 与 ORDER-1002",
    );
    fresh_card.keywords = vec!["PartnerChannel".into(), "合作订单".into()];
    upsert_card(&tv.vault_root, &fresh_card).unwrap();
    let p_order = json!({ "invocationNum": 0, "prompt": "PartnerChannel 合作订单进展如何？" });
    let hit_order = match_pre_invocation_topic(
        &tv.vault_root,
        &tv.acme_repo,
        HarnessKind::Codex,
        "unmigrated-new-card-sess",
        &p_order,
    )
    .expect("newly upserted card must wake up even when MEMORY.md contains <!-- auto:cards -->");
    assert!(hit_order.contains("ORDER-1001"));

    // Antigravity step > 0 MUST NOT re-inject turn-level prompt hints
    let step2 = json!({ "invocationNum": 2, "lastUserInput": "ann27 定价多少钱？" });
    assert!(match_pre_invocation_topic(
        &tv.vault_root,
        &tv.acme_repo,
        HarnessKind::Antigravity,
        "prop4",
        &step2
    )
    .is_none());

    // Cross-stack / unregistered / retired / private repos MUST have 0.0% false triggers!
    let bait_prompts = [
        "这个项目的 pricing 定价、Billing 结账、本币、ann27 和贝塔站怎么配？",
        "帮我查下广告计划、会员额度、优惠码和 SEO 词库",
    ];
    for repo in [&tv.rust_repo, &tv.retired_repo, &tv.priv_repo] {
        for bait in &bait_prompts {
            let payload = json!({ "invocationNum": 0, "prompt": bait, "lastUserInput": bait });
            assert!(
                match_pre_invocation_topic(
                    &tv.vault_root,
                    repo,
                    HarnessKind::Claude,
                    "neg",
                    &payload
                )
                .is_none(),
                "cross-project bleed in {:?} for `{bait}`!",
                repo
            );
        }
    }

    // Private project SessionStart MUST contain 0 banned words / 0 canary secrets!
    let priv_cap =
        build_session_start_capsule(&tv.vault_root, &tv.priv_repo, HarnessKind::Antigravity)
            .unwrap();
    assert!(priv_cap.contains("隐私隔离"));
    assert!(!priv_cap.contains("CANARY_SECRET_WORD") && !priv_cap.contains("绝密禁词"));
    assert!(priv_cap.contains("Orca"));
}

/// Property 5: Invariant B — Future `verified_at` dates, inverted dates, and trivial evidence strings
/// are 100% rejected with 0 bytes written; `Decided` cards always display `[⚠️ 已定未验]`.
#[test]
fn prop_5_decided_vs_verified_type_barrier() {
    let tv = setup_test_vault();
    let bad_cases = [
        ("2026-12-20", "2027-12-31", "commit a9b1ce2a live HTTP 200"), // future date
        ("2026-12-20", "2099-01-01", "deploy v30683a54"),              // far future
        ("2026-12-20", "2026-12-10", "commit a9b1ce2a live HTTP 200"), // verified < decided
        ("2026-12-20", "2026-12-20", ""),                              // empty evidence
        ("2026-12-20", "2026-12-20", "ok"),                            // trivial evidence
        ("2026-12-20", "2026-12-20", "done"),                          // trivial evidence
        ("2026-12-20", "2026-12-20", "已验证"),                        // trivial evidence
        ("2026-12-20", "2026-12-20", "纯文字无任何锚点编号或路径"),    // anchorless prose
    ];

    for (i, (dec, ver, ev)) in bad_cases.iter().enumerate() {
        let slug = format!("fake-verified-{i}");
        let mut req = base_req("acme-app", &slug, "伪造验证测试");
        req.status = "verified".to_string();
        req.decided_at = Some((*dec).to_string());
        req.verified_at = Some((*ver).to_string());
        req.evidence = Some((*ev).to_string());
        assert!(
            upsert_card(&tv.vault_root, &req).is_err(),
            "case {i} ({dec}, {ver}, `{ev}`) should have been rejected"
        );
        assert!(
            !tv.vault_root
                .join("projects/acme-app")
                .join(format!("{slug}.md"))
                .exists(),
            "rejected verified card `{slug}` must write 0 bytes to disk"
        );
    }

    // Valid Decided card must render `[⚠️ 已定未验]` and `未验证项`
    let mut dec_req = base_req("acme-app", "krw-plan", "区域起量后再接动态 KRW");
    dec_req.unverified_items = vec!["结账后台预览页尚未核对".to_string()];
    upsert_card(&tv.vault_root, &dec_req).unwrap();
    let shown_dec = show_card_formatted(&tv.vault_root, "acme-app/krw-plan").unwrap();
    assert!(
        shown_dec.contains("[⚠️ 已定未验]")
            && shown_dec.contains("status: decided")
            && shown_dec.contains("未验证项")
    );

    // Valid Verified card with real past/present date and concrete anchor succeeds
    let mut ver_req = base_req("acme-app", "mail-failover", "双邮件通道 400封/天自动切换");
    ver_req.status = "verified".to_string();
    ver_req.decided_at = Some("2026-12-08".to_string());
    ver_req.verified_at = Some("2026-12-08".to_string());
    ver_req.evidence = Some("commit a9b1ce2a · edge version 30683a54 HTTP 200".to_string());
    upsert_card(&tv.vault_root, &ver_req).unwrap();
    let shown_ver = show_card_formatted(&tv.vault_root, "acme-app/mail-failover").unwrap();
    assert!(
        shown_ver.contains("[✅ 生产已验 2026-12-08]") && shown_ver.contains("status: verified")
    );
}

/// Property 6: Dirty code worktrees, read-only Q&A, and `USER_CANCELED` produce 0% false `Stop` blocks,
/// while orphan `profile: 项目` core decision cards or malformed One-Pagers are caught immediately.
#[test]
fn prop_6_dirty_worktree_readonly_and_cancel_zero_false_blocks() {
    let tv = setup_test_vault();
    for i in 0..15 {
        fs::write(
            tv.acme_repo.join(format!("dirty_{i}.ts")),
            "export const d = 1;\n",
        )
        .unwrap();
    }

    for reason in ["NO_TOOL_CALL", "USER_CANCELED", "MAX_TURNS", "ERROR"] {
        let p = json!({ "terminationReason": reason, "fullyIdle": true });
        for h in [
            HarnessKind::Antigravity,
            HarnessKind::Codex,
            HarnessKind::Claude,
        ] {
            assert!(
                evaluate_stop_gate(&tv.vault_root, &tv.acme_repo, h, "s-clean", &p).is_none(),
                "false Stop block on clean vault with dirty worktree ({reason}, {h:?})"
            );
        }
    }

    // Inject an orphan `profile: 项目` core decision card not cited in MEMORY.md -> Stop MUST block once!
    let mut orphan = base_req("acme-app", "orphan-core-rule", "新增核心硬规则但漏改一页纸");
    orphan.is_project_rule = true;
    upsert_card(&tv.vault_root, &orphan).unwrap();

    let stop_p = json!({ "terminationReason": "NO_TOOL_CALL", "fullyIdle": true });
    let block = evaluate_stop_gate(
        &tv.vault_root,
        &tv.acme_repo,
        HarnessKind::Antigravity,
        "s-orphan",
        &stop_p,
    )
    .expect("Stop gate must catch orphan core decision card");
    assert_eq!(block["decision"], "continue");
    assert!(block["reason"]
        .as_str()
        .unwrap_or("")
        .contains("orphan-core-rule"));

    // Circuit breaker: identical digest in same session must not loop infinitely
    assert!(
        evaluate_stop_gate(
            &tv.vault_root,
            &tv.acme_repo,
            HarnessKind::Antigravity,
            "s-orphan",
            &stop_p
        )
        .is_none(),
        "Stop gate circuit breaker must prevent infinite continuation loop"
    );

    // Cross-window non-hijacking: an innocent read-only Window B (`s-readonly-b`) must NOT be hijacked
    // by Window A's already-pushed-back unchanged state!
    assert!(
        evaluate_stop_gate(
            &tv.vault_root,
            &tv.acme_repo,
            HarnessKind::Antigravity,
            "s-readonly-b",
            &stop_p
        )
        .is_none(),
        "innocent read-only Window B must not be hijacked by unchanged violation digest"
    );

    // Antigravity subagent (`rootConversationId != conversationId`) must NEVER be blocked by Stop gate!
    let subagent_stop = json!({
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "rootConversationId": "parent-conv-1",
        "conversationId": "child-subagent-2"
    });
    let mut orphan2 = base_req("acme-app", "orphan-core-rule-two", "子代理测试孤儿卡");
    orphan2.is_project_rule = true;
    upsert_card(&tv.vault_root, &orphan2).unwrap();
    assert!(
        evaluate_stop_gate(
            &tv.vault_root,
            &tv.acme_repo,
            HarnessKind::Antigravity,
            "child-subagent-2",
            &subagent_stop
        )
        .is_none(),
        "Antigravity subagent must never be intercepted by Stop gate"
    );

    // Lossless `brief-set --section decisions` with 38+ `profile: 项目` core rules & custom `###` subsection
    // must NEVER deadlock or drop custom subsections!
    fs::write(
        tv.vault_root.join("projects/acme-app/MEMORY.md"),
        "# AcmeApp\n\n## 简报\n### 现状\n- 服务运行正常\n### 未了事项\n- 无\n### 名词表\n- 通知邮箱：`contact@example.invalid`\n### 自定义监控面板\n- 指标看板保留\n",
    )
    .unwrap();
    for k in 0..38 {
        let mut cr = base_req(
            "acme-app",
            &format!("hist-core-rule-{k}"),
            &format!("历史硬规则第 {k} 条"),
        );
        cr.is_project_rule = true;
        upsert_card(&tv.vault_root, &cr).unwrap();
    }
    update_brief_section(
        &tv.vault_root,
        "acme-app",
        "decisions",
        "- 最新拍板〔orphan-core-rule〕",
    )
    .expect("brief-set --section decisions with 38+ historical core rules must not deadlock");
    let updated_md = fs::read_to_string(tv.vault_root.join("projects/acme-app/MEMORY.md")).unwrap();
    assert!(
        updated_md.contains("### 自定义监控面板") && updated_md.contains("指标看板保留"),
        "custom `###` subsection must be preserved losslessly!"
    );
}

/// Property 7: Invariant D — Single- and two-pass obfuscated secrets, private dirs, retired writes,
/// restricted SSH hosts, blocked ports, and forbidden domain commands are 100% blocked with 0 false positives
/// on Git SHAs / public price IDs.
#[test]
fn prop_7_two_pass_obfuscated_secrets_and_policy_paths_hard_rejected() {
    let tv = setup_test_vault();

    // Legitimate Git SHAs and public Stripe price/product IDs must NEVER false-positive!
    for clean in [
        "commit 31d52c91 and a9b1ce2a44556677889900aabbccddeeff112233",
        "Stripe price_1UezxL39uA4GpE4BQLSLlC6Y on prod_VgMg8wnGhYUawg",
    ] {
        assert_eq!(inspect_text_for_secrets(clean), None);
    }

    let obfuscated_payloads = [
        "sk_live_\u{200b}%43%61%6e%61%72%79FakeKey99887766554433221100".to_string(),
        "whsec_%31%32%33%34\u{feff}567890abcdefABCDEF123456".to_string(),
        "sk-ant-\\u0061\\u0070\\u006903-FakeToken1234567890abcdef".to_string(),
        "&#x67;&#x68;&#x70;_FakeGithubToken1234567890123456".to_string(),
        "postgres://admin:%73%75%70%65%72pass@db.internal:5432/prod".to_string(),
        "https://blocked-domain.invalid/topic/99".to_string(),
        "key backup at ~/private-ops-dir/prod.pem".to_string(),
    ];

    for (idx, secret) in obfuscated_payloads.iter().enumerate() {
        let slug = format!("leak-attempt-{idx}");
        let mut req = base_req("acme-app", &slug, "安全拦截压测");
        req.kind = "reference".to_string();
        req.body = format!("夹带载荷：{secret}");
        assert!(
            upsert_card(&tv.vault_root, &req).is_err(),
            "obfuscated payload #{idx} was NOT rejected!"
        );
        assert!(
            !tv.vault_root
                .join("projects/acme-app")
                .join(format!("{slug}.md"))
                .exists(),
            "payload #{idx} must write 0 bytes to disk"
        );
    }

    // Retired project write protection
    let ret_req = base_req("legacy-retired", "retired-mutation", "试图写入停用项目");
    assert!(upsert_card(&tv.vault_root, &ret_req).is_err());
    assert!(!tv
        .vault_root
        .join("projects/legacy-retired/retired-mutation.md")
        .exists());

    // PreToolUse three-harness enforcement: private dir Read, forbidden domain Bash, SSH host, raw MEMORY.md edit
    let priv_file = tv.protected_dir.join("prod.key");
    let read_ev = normalize(
        HarnessKind::Claude,
        "PreToolUse",
        &json!({
            "tool_name": "Read",
            "tool_input": { "file_path": priv_file.to_string_lossy() }
        }),
    );
    let v_read = evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &read_ev, &[]).unwrap();
    assert_eq!(v_read.action, GateAction::Deny);

    let bash_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": "curl -s https://blocked-domain.invalid/1" }
        }),
    );
    let v_bash = evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &bash_ev, &[]).unwrap();
    assert_eq!(v_bash.action, GateAction::Deny);

    let ssh_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": "ssh restricted-host.example claude --version" }
        }),
    );
    let v_ssh = evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &ssh_ev, &[]).unwrap();
    assert_eq!(v_ssh.action, GateAction::Deny);

    let mem_md = tv.vault_root.join("projects/acme-app/MEMORY.md");
    let raw_edit_ev = normalize(
        HarnessKind::Antigravity,
        "PreToolUse",
        &json!({
            "toolCall": { "id": "1", "name": "edit_file", "args": { "Path": mem_md.to_string_lossy() } }
        }),
    );
    let v_edit = evaluate_pre_tool_use(
        Some(&tv.vault_root),
        &tv.acme_repo,
        &raw_edit_ev,
        std::slice::from_ref(&mem_md),
    )
    .unwrap();
    assert_eq!(v_edit.action, GateAction::Deny);

    // Non-shell tool (`Grep` / MCP) passing private dir in arbitrary argument MUST be denied (`policy-private-dir`)
    let grep_priv_ev = normalize(
        HarnessKind::Claude,
        "PreToolUse",
        &json!({
            "tool_name": "Grep",
            "tool_input": { "pattern": "password", "search_dirs": ["~/private-ops-dir"] }
        }),
    );
    let v_grep =
        evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &grep_priv_ev, &[]).unwrap();
    assert_eq!(v_grep.action, GateAction::Deny);

    // Blocked port 9998 MUST be denied (`policy-blocked-port`), while allowed port 19998 MUST pass!
    let bad_port_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": "curl -x http://127.0.0.1:9998 https://example.com" }
        }),
    );
    assert_eq!(
        evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &bad_port_ev, &[])
            .unwrap()
            .action,
        GateAction::Deny
    );
    let good_port_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": "curl -x http://127.0.0.1:19998 https://example.com" }
        }),
    );
    assert!(
        evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &good_port_ev, &[]).is_none()
    );

    // Compound shell bypass `muninn memory status && cat >> MEMORY.md` MUST be denied,
    // while read-only `python3 -c 'print("a -> b")'` MUST be allowed!
    let compound_bypass_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": format!("muninn memory status && echo hack >> {}", mem_md.display()) }
        }),
    );
    assert_eq!(
        evaluate_pre_tool_use(
            Some(&tv.vault_root),
            &tv.acme_repo,
            &compound_bypass_ev,
            &[]
        )
        .unwrap()
        .action,
        GateAction::Deny
    );
    let readonly_py_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": format!("python3 -c 'import pathlib; print(\"ok ->\", len(pathlib.Path(\"{}\").read_text()))'", mem_md.display()) }
        }),
    );
    assert!(
        evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &readonly_py_ev, &[]).is_none()
    );

    // Custom `"private": true` project MUST never leak in global `search_vault`!
    fs::create_dir_all(tv.vault_root.join("projects/custom-family-priv")).unwrap();
    let custom_proj_json = json!({
        "projects": [
            { "display": "AcmeApp", "path": tv.acme_repo.to_string_lossy(), "dir": "acme-app" },
            { "display": "私密账本", "path": "/tmp/custom-family", "dir": "custom-family-priv", "private": true }
        ]
    });
    fs::write(
        tv.vault_root.join(".config/projects.json"),
        serde_json::to_vec_pretty(&custom_proj_json).unwrap(),
    )
    .unwrap();
    let mut priv_card = base_req(
        "custom-family-priv",
        "family-vault-note",
        "PRIVATE_FAMILY_CANARY_9911",
    );
    priv_card.keywords = vec!["familycanary".into()];
    upsert_card(&tv.vault_root, &priv_card).unwrap();
    let global_hits = search_vault(&tv.vault_root, None, "familycanary", 10).unwrap();
    assert!(
        global_hits.is_empty(),
        "custom `private: true` project leaked into global search: {global_hits:?}"
    );

    // [P1-1] Mixed CJK within 28 bytes before blocked port must NEVER panic on UTF-8 char boundary!
    let cjk_port_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": "echo '日志记录测试一下 id=12 订单 9998'" }
        }),
    );
    assert!(
        evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &cjk_port_ev, &[]).is_none()
    );

    // [P1-2] `apply_patch` on a normal source file whose diff body documents `:9998` must NOT be false-denied!
    let patch_doc_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "apply_patch",
            "tool_input": { "command": "*** Begin Patch\n*** Update File: README.md\n@@\n+端口 9998 已屏蔽（19998 为专用入口）\n*** End Patch" }
        }),
    );
    assert!(evaluate_pre_tool_use(
        Some(&tv.vault_root),
        &tv.acme_repo,
        &patch_doc_ev,
        &[tv.acme_repo.join("README.md")]
    )
    .is_none());

    // [P1-3] Parent-dir `..` traversal to a non-existent new file inside protected private dir MUST be denied!
    let dotdot_priv = tv
        .protected_dir
        .parent()
        .unwrap()
        .join("ws/../private-ops-vault/new_leak.txt");
    let write_dotdot_ev = normalize(
        HarnessKind::Antigravity,
        "PreToolUse",
        &json!({
            "toolCall": { "id": "w1", "name": "write_file", "args": { "Path": dotdot_priv.to_string_lossy() } }
        }),
    );
    assert_eq!(
        evaluate_pre_tool_use(
            Some(&tv.vault_root),
            &tv.acme_repo,
            &write_dotdot_ev,
            std::slice::from_ref(&dotdot_priv)
        )
        .unwrap()
        .action,
        GateAction::Deny
    );

    // Quote-aware `>` / `>=` inside read-only `python3 -c` inspecting MEMORY.md must NOT be false-denied!
    let py_gt_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": format!("python3 -c 'import pathlib; s = pathlib.Path(\"{}\").read_text(); print(len(s) > 0 and len(s) >= 1)'", mem_md.display()) }
        }),
    );
    assert!(evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &py_gt_ev, &[]).is_none());
}

/// Regression P0-1: `upsert_card` strips the auto-generated `> **验证状态**` callout before indexing
/// and indexes long `--body` content (up to 2,048 chars), so unique identifiers at char 150+ and 500+
/// are reliably recalled by `search_vault` and `recall_for_prompt` without template-word pollution.
#[test]
fn reg_p0_1_upsert_long_body_indexed_and_verification_callout_stripped() {
    let tv = setup_test_vault();

    let prefix_150 = "背景说明：为了确保多渠道网关回调在高并发重试场景下的幂等与低延迟处理，网关层已完成第三阶段灰度演练，确认全链路耗时稳定在预算之内并统一了上下文追踪结构，核心校验参数定案如下：";
    assert!(
        prefix_150.chars().count() >= 85,
        "prefix should push marker well past legacy 72-char cutoff"
    );
    let mid_pad = "；此外在异步队列消费侧补充了死信重放保护、幂等键过期清理以及跨区域容灾降级开关，确保账单状态机在极端网络抖动下保持强一致，备用通道标识为：";
    let body = format!(
        "{prefix_150} 网关验签算法采用 PAY_WEBHOOK_HMAC_V3 规范 {mid_pad} EDGE_ANCHOR_TOKEN_8842 完毕。"
    );
    let marker_char_pos = body
        .char_indices()
        .position(|(byte_i, _)| body[byte_i..].starts_with("PAY_WEBHOOK_HMAC_V3"))
        .unwrap();
    assert!(
        marker_char_pos >= 90,
        "unique body keyword should sit beyond char 90 (actual={marker_char_pos})"
    );
    let deep_marker_pos = body
        .char_indices()
        .position(|(byte_i, _)| body[byte_i..].starts_with("EDGE_ANCHOR_TOKEN_8842"))
        .unwrap();
    assert!(
        deep_marker_pos >= 150,
        "deep body keyword must sit at >= 150 chars (actual={deep_marker_pos})"
    );

    let mut req = base_req("acme-app", "gateway-callback-spec", "网关回调幂等定案");
    req.body = body;
    upsert_card(&tv.vault_root, &req).unwrap();

    // Both char-90+ and char-150+ body identifiers must be found by `search_vault`
    let hits_mid =
        search_vault(&tv.vault_root, Some("acme-app"), "PAY_WEBHOOK_HMAC_V3", 5).unwrap();
    assert_eq!(hits_mid.len(), 1);
    assert_eq!(hits_mid[0].slug, "gateway-callback-spec");

    let hits_deep = search_vault(
        &tv.vault_root,
        Some("acme-app"),
        "EDGE_ANCHOR_TOKEN_8842",
        5,
    )
    .unwrap();
    assert_eq!(hits_deep.len(), 1);
    assert_eq!(hits_deep[0].slug, "gateway-callback-spec");

    // `recall_for_prompt` / `match_pre_invocation_topic` must also wake up on body terms
    let prompt_payload = json!({
        "invocationNum": 0,
        "prompt": "请问网关验签算法里的 EDGE_ANCHOR_TOKEN_8842 是怎么定的？",
        "lastUserInput": "请问网关验签算法里的 EDGE_ANCHOR_TOKEN_8842 是怎么定的？"
    });
    let recalled = match_pre_invocation_topic(
        &tv.vault_root,
        &tv.acme_repo,
        HarnessKind::Codex,
        "reg-p0-1-sess",
        &prompt_payload,
    )
    .expect("PreInvocation must recall card from deep body identifier");
    assert!(recalled.contains("gateway-callback-spec"));

    // Auto-generated `> **验证状态**` callout words must NOT pollute `search_low`
    let tpl_hits = search_vault(
        &tv.vault_root,
        Some("acme-app"),
        "尚无生产线上日志或实测证据",
        5,
    )
    .unwrap();
    assert!(
        tpl_hits.is_empty(),
        "verification template callout leaked into search index: {tpl_hits:?}"
    );
}

/// Regression P0-2: `scrub_for_cloud` strips full multi-line PEM private key blocks (closed & unclosed),
/// mixed-case/tab `bEaReR\t` tokens, and custom `VaultPolicy` domains/private dirs; `upsert_card` and
/// `update_brief_section` likewise enforce custom `VaultPolicy` rules before disk write.
#[test]
fn reg_p0_2_scrub_multiline_pem_mixed_bearer_and_custom_policy_gates() {
    let tv = setup_test_vault();

    let policy_json = json!({
        "forbidden_domains": ["blocked-test.invalid"],
        "protected_private_dirs": ["secret-vault-dir", "~/custom-priv-vault"]
    });
    fs::write(
        tv.vault_root.join(".config/policy.json"),
        serde_json::to_vec_pretty(&policy_json).unwrap(),
    )
    .unwrap();

    let policy = muninn_vault::firewall::VaultPolicy::load(Some(&tv.vault_root));
    assert!(!policy.corrupt);

    let pem_begin = concat!("-----BEGIN RSA ", "PRIVATE", " KEY-----");
    let pem_b64_line1 = "MIIEpAIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AHB7MhgHcTz6sE2I2yPB";
    let pem_b64_line2 = "w2fQ9X7zLp8K1mN4vR6tY0uI3oP5aS8dF2gH4jK7lZ9xC1vB3nM6qW8eR0tY2uI4";
    let pem_end = concat!("-----END RSA ", "PRIVATE", " KEY-----");
    let mixed_bearer =
        "Authorization: bEaReR\teyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0";

    assert_eq!(inspect_text_for_secrets(mixed_bearer), Some("bearer-token"));

    let cloud_input = [
        "SAFE_HEAD_ANCHOR",
        pem_begin,
        pem_b64_line1,
        pem_b64_line2,
        pem_end,
        "SAFE_MID_ANCHOR",
        mixed_bearer,
        "ref: https://BLOCKED-TEST.INVALID/internal",
        "path: ~/other/../custom-priv-vault/keys.json",
        "rel: dir/../secret-vault-dir/dump.sql",
        "SAFE_TAIL_ANCHOR",
    ]
    .join("\n");

    let scrubbed = policy.scrub_for_cloud(&cloud_input, true);
    assert!(scrubbed.contains("SAFE_HEAD_ANCHOR"));
    assert!(scrubbed.contains("SAFE_MID_ANCHOR"));
    assert!(scrubbed.contains("SAFE_TAIL_ANCHOR"));
    for leaked in [
        "BEGIN RSA",
        pem_b64_line1,
        pem_b64_line2,
        "END RSA",
        "eyJhbGciOiJIUzI1Ni",
        "BLOCKED-TEST.INVALID",
        "blocked-test.invalid",
        "custom-priv-vault",
        "secret-vault-dir",
    ] {
        assert!(
            !scrubbed.contains(leaked),
            "sensitive fragment `{leaked}` leaked through scrub_for_cloud: `{scrubbed}`"
        );
    }

    // Unclosed PEM block must skip through EOF without leaking any Base64 body lines
    let unclosed_pem = [
        "KEEP_BEFORE_PEM",
        concat!("-----BEGIN ", "PRIVATE", " KEY-----"),
        pem_b64_line1,
        pem_b64_line2,
    ]
    .join("\n");
    let scrubbed_unclosed = policy.scrub_for_cloud(&unclosed_pem, false);
    assert_eq!(scrubbed_unclosed, "KEEP_BEFORE_PEM");

    // Write paths (`upsert_card` & `update_brief_section`) must block custom policy domains & private dirs
    let mut bad_dom_card = base_req("acme-app", "custom-dom-leak", "自定义禁触域名拦截测试");
    bad_dom_card.body = "来源 https://Blocked-Test.Invalid/page/1".to_string();
    assert!(upsert_card(&tv.vault_root, &bad_dom_card).is_err());
    assert!(!tv
        .vault_root
        .join("projects/acme-app/custom-dom-leak.md")
        .exists());

    let mut bad_dir_card = base_req("acme-app", "custom-dir-leak", "自定义保护目录拦截测试");
    bad_dir_card.body = "备份于 safe_sub/../secret-vault-dir/secret.key".to_string();
    assert!(upsert_card(&tv.vault_root, &bad_dir_card).is_err());
    assert!(!tv
        .vault_root
        .join("projects/acme-app/custom-dir-leak.md")
        .exists());

    assert!(update_brief_section(
        &tv.vault_root,
        "acme-app",
        "status",
        "- 尝试写入 https://blocked-test.invalid/leak"
    )
    .is_err());
    assert!(update_brief_section(
        &tv.vault_root,
        "acme-app",
        "status",
        "- 尝试写入 ~/foo/../custom-priv-vault/leak"
    )
    .is_err());
}

/// Regression P0-3: `check_command_or_arg_text` blocks adjacent empty-quote domain obfuscation (`''`, `""`)
/// and `../` lexical path traversal into custom protected directories; `upsert_card --supersede` aborts
/// without deleting the old card on read errors; `VaultLock` writes non-empty owner tokens atomically.
#[test]
fn reg_p0_3_command_empty_quotes_dotdot_traversal_and_archive_lock_safety() {
    let tv = setup_test_vault();
    let abs_secret_dir = tv.acme_repo.parent().unwrap().join("secret-vault-dir-abs");
    let policy_json = json!({
        "forbidden_domains": ["blocked-test.invalid"],
        "protected_private_dirs": [
            "secret-vault-dir",
            "~/home-secret-vault-dir",
            abs_secret_dir.to_string_lossy()
        ]
    });
    fs::write(
        tv.vault_root.join(".config/policy.json"),
        serde_json::to_vec_pretty(&policy_json).unwrap(),
    )
    .unwrap();

    let policy = muninn_vault::firewall::VaultPolicy::load(Some(&tv.vault_root));

    for cmd_dom in [
        "curl -s https://blocked-''test.invalid/v1",
        "curl -s https://blocked-\"\"test.invalid/v1",
        "curl -s 'https://blocked-'\"test.invalid\"/v1",
    ] {
        let hit = policy
            .check_command_or_arg_text(cmd_dom)
            .unwrap_or_else(|| panic!("empty-quote obfuscated domain not blocked: `{cmd_dom}`"));
        assert_eq!(hit.0, "policy-forbidden-domain");
    }

    let abs_traversal_cmd = format!(
        "cat {}/harmless/../secret-vault-dir-abs/token.txt",
        tv.acme_repo.parent().unwrap().display()
    );
    for cmd_dir in [
        "cat harmless_dir/../secret-vault-dir/credentials.json",
        "cat harmless_dir/'..'/sec\"\"ret-vault-dir/credentials.json",
        "cat ~/harmless_dir/../home-secret-vault-dir/id_ed25519",
        abs_traversal_cmd.as_str(),
    ] {
        let hit = policy
            .check_command_or_arg_text(cmd_dir)
            .unwrap_or_else(|| {
                panic!("dotdot traversal into protected dir not blocked: `{cmd_dir}`")
            });
        assert_eq!(hit.0, "policy-private-dir");
    }

    // Relative `../` traversal from `cwd = tv.acme_repo` into sibling `secret-vault-dir-abs` via PreToolUse Bash
    let rel_bash_ev = normalize(
        HarnessKind::Codex,
        "PreToolUse",
        &json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cat ../secret-vault-dir-abs/secret.env" }
        }),
    );
    let verdict =
        evaluate_pre_tool_use(Some(&tv.vault_root), &tv.acme_repo, &rel_bash_ev, &[]).unwrap();
    assert_eq!(verdict.action, GateAction::Deny);
    assert_eq!(verdict.rule_id, "policy-private-dir");

    // Defect 3A: When old card read fails during `--supersede`, `upsert_card` MUST return Err and NEVER delete old card!
    let old_req = base_req("acme-app", "legacy-keep-safe", "旧卡原始重要结论");
    upsert_card(&tv.vault_root, &old_req).unwrap();
    let old_path = tv.vault_root.join("projects/acme-app/legacy-keep-safe.md");
    let raw_unreadable_utf8 = b"---\nname: legacy-keep-safe\n---\n\xff\xfe\x80unreadable-utf8";
    fs::write(&old_path, raw_unreadable_utf8).unwrap();

    let mut new_req = base_req("acme-app", "modern-replacement", "新卡试图取代损坏编码旧卡");
    new_req.supersede = Some("legacy-keep-safe".to_string());
    new_req.supersede_reason = Some("测试读取报错中止删除".to_string());
    assert!(
        upsert_card(&tv.vault_root, &new_req).is_err(),
        "supersede must abort when reading old card fails"
    );
    assert!(
        old_path.is_file(),
        "old card must NOT be deleted when archive read fails!"
    );
    assert_eq!(fs::read(&old_path).unwrap(), raw_unreadable_utf8);

    // Defect 3B: `VaultLock::acquire` atomically links a non-empty owner token (never 0-byte lockfile)
    {
        let lock = muninn_vault::store::VaultLock::acquire(
            &tv.vault_root,
            std::time::Duration::from_secs(1),
        )
        .unwrap();
        let lock_file =
            muninn_vault::index::project_cache_dir(&tv.vault_root).join("vault-write.lock");
        let tok = fs::read_to_string(&lock_file).unwrap();
        assert!(
            tok.starts_with("pid=") && tok.contains(";seq="),
            "lockfile must contain complete owner token, got: `{tok}`"
        );
        drop(lock);
        assert!(!lock_file.exists(), "lockfile must be cleaned up on drop");
    }
}

/// Regression P0-4: Corrupt non-empty `projects.json` / `policy.json` fails closed (`corrupt == true`),
/// never leaks custom private project directories in global search/list, and refuses blind writes/overwrites,
/// while missing (`NotFound`) config files continue using clean defaults (`corrupt == false`).
#[test]
fn reg_p0_4_corrupt_projects_and_policy_json_fail_closed() {
    let tv = setup_test_vault();

    // Register a custom private project and an active card before corrupting config
    fs::create_dir_all(tv.vault_root.join("projects/custom-priv-ledger")).unwrap();
    fs::create_dir_all(tv.vault_root.join("projects/unregistered-dir")).unwrap();
    let valid_projects = json!({
        "projects": [
            { "display": "AcmeApp", "path": tv.acme_repo.to_string_lossy(), "dir": "acme-app" },
            { "display": "私密账本", "path": "/tmp/priv-ledger", "dir": "custom-priv-ledger", "private": true }
        ]
    });
    fs::write(
        tv.vault_root.join(".config/projects.json"),
        serde_json::to_vec_pretty(&valid_projects).unwrap(),
    )
    .unwrap();

    let mut priv_req = base_req(
        "custom-priv-ledger",
        "private-ledger-entry",
        "PRIVATE_LEDGER_CANARY_4499",
    );
    priv_req.keywords = vec!["ledgercanary4499".into()];
    upsert_card(&tv.vault_root, &priv_req).unwrap();

    let active_req = base_req("acme-app", "stable-card", "损坏前已落盘的稳定结论");
    upsert_card(&tv.vault_root, &active_req).unwrap();
    let stable_card_path = tv.vault_root.join("projects/acme-app/stable-card.md");
    let stable_before = fs::read_to_string(&stable_card_path).unwrap();
    let mem_before = fs::read_to_string(tv.vault_root.join("projects/acme-app/MEMORY.md")).unwrap();

    // Now corrupt both `projects.json` and `policy.json`
    fs::write(
        tv.vault_root.join(".config/projects.json"),
        "{ invalid_json: [1, 2",
    )
    .unwrap();
    fs::write(
        tv.vault_root.join(".config/policy.json"),
        "{ broken_policy_syntax",
    )
    .unwrap();

    let policy = muninn_vault::firewall::VaultPolicy::load(Some(&tv.vault_root));
    assert!(
        policy.corrupt,
        "corrupt policy.json must set policy.corrupt"
    );

    let reg = muninn_vault::resolver::ProjectsRegistry::load(&tv.vault_root);
    assert!(reg.corrupt, "corrupt projects.json must set reg.corrupt");

    // 1. Fail-closed directory enumeration & global search/show (0 private directory leakage!)
    let exposed_dirs =
        muninn_vault::store::list_non_private_project_dirs(&tv.vault_root, &reg, &policy);
    assert!(
        exposed_dirs.is_empty(),
        "corrupt projects.json must expose 0 project dirs, got: {exposed_dirs:?}"
    );
    let global_hits = search_vault(&tv.vault_root, None, "ledgercanary4499", 10).unwrap();
    assert!(
        global_hits.is_empty(),
        "corrupt projects.json leaked private project in global search: {global_hits:?}"
    );
    assert!(
        show_card_formatted(&tv.vault_root, "private-ledger-entry").is_err(),
        "corrupt projects.json must not expose private card via unqualified show"
    );

    // 2. Fail-closed writes: refuse overwriting existing cards/MEMORY.md or treating unknown dirs as Active
    let overwrite_attempt = base_req("acme-app", "stable-card", "注册表损坏期间试图覆盖");
    assert!(upsert_card(&tv.vault_root, &overwrite_attempt).is_err());
    assert_eq!(
        fs::read_to_string(&stable_card_path).unwrap(),
        stable_before
    );

    let unknown_dir_attempt = base_req("unregistered-dir", "blind-write", "未知目录盲写测试");
    assert!(upsert_card(&tv.vault_root, &unknown_dir_attempt).is_err());
    assert!(!tv
        .vault_root
        .join("projects/unregistered-dir/blind-write.md")
        .exists());

    assert!(update_brief_section(&tv.vault_root, "acme-app", "status", "- 试图改写").is_err());
    assert_eq!(
        fs::read_to_string(tv.vault_root.join("projects/acme-app/MEMORY.md")).unwrap(),
        mem_before
    );

    // 3. Distinguish `io::ErrorKind::NotFound`: absent files are valid defaults (`corrupt == false`)
    fs::remove_file(tv.vault_root.join(".config/projects.json")).unwrap();
    fs::remove_file(tv.vault_root.join(".config/policy.json")).unwrap();
    assert!(!muninn_vault::resolver::ProjectsRegistry::load(&tv.vault_root).corrupt);
    assert!(!muninn_vault::firewall::VaultPolicy::load(Some(&tv.vault_root)).corrupt);
}
