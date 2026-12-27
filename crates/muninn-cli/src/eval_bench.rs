#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{ensure, Result};
use muninn_polyglot::autosense::scan_workspace_topology;
use muninn_protocol::cortex::{EvalScorecard, IntentKind, RepoLatencySample};
use muninn_protocol::{HarnessKind, HookLifecycle, NormalizedEvent};
use muninn_recorder::git_store::discover_git_repo;
use serde_json::json;
use tempfile::TempDir;

use crate::memory::{self, Memory};

/// Abstraction over v0.5.0 legacy engine vs refactored Hugin x Muninn v2 engine,
/// allowing identical apples-to-apples evaluation across all 5 real-project metrics.
pub trait EvalEngine {
    fn label(&self) -> &'static str;

    /// Observe a command failure followed by a working command in `repo_root` (zero manual tagging).
    fn observe_failure_and_fix(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        failed_cmd: &[String],
        stderr_text: &str,
        fixed_cmd: &[String],
    );

    /// Observe a clean successful command execution in `repo_root`.
    fn observe_success(&self, repo_root: &Path, muninn_home: &Path, cmd: &[String]);

    /// Synthesize concrete command stages (as `program + args + env`) for `intent` in `repo_root`,
    /// given optional changed relative file paths.
    fn synthesize_plan(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        cache_dir: &Path,
        intent: IntentKind,
        changed_files: &[String],
    ) -> SynthesizedOverview;

    /// Query repair/pitfall prescription for a command failure signature in `repo_root`.
    fn recall_failure_hint(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        tool: &str,
        stderr_text: &str,
    ) -> Option<String>;

    /// Execute `intent` in `repo_root` (including speculative self-healing if supported).
    fn execute_intent(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        cache_dir: &Path,
        intent: IntentKind,
        changed_files: &[String],
        injected_poison_flag: Option<(&str, &str)>,
    ) -> ExecutionOutcome;
}

#[derive(Debug, Clone, Default)]
pub struct SynthesizedStageView {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl SynthesizedStageView {
    pub fn joined(&self) -> String {
        let mut parts = Vec::new();
        for (k, v) in &self.env {
            parts.push(format!("{k}={v}"));
        }
        parts.push(self.program.clone());
        parts.extend(self.args.iter().cloned());
        parts.join(" ")
    }
}

#[derive(Debug, Clone, Default)]
pub struct SynthesizedOverview {
    pub stages: Vec<SynthesizedStageView>,
    pub blocked_dangerous: Vec<String>,
}

impl SynthesizedOverview {
    pub fn all_text(&self) -> String {
        self.stages
            .iter()
            .map(SynthesizedStageView::joined)
            .collect::<Vec<_>>()
            .join(" && ")
    }
}

#[derive(Debug, Clone)]
pub struct ExecutionOutcome {
    pub ok: bool,
    pub healed_poison: bool,
    pub elapsed_ms: u64,
    pub combined_output: String,
}

/// Genuine v0.5.0 baseline adapter using existing `memory::learned::observe_shell`,
/// `memory::Memory` recall, and `autosense::scan_workspace_topology`.
pub struct LegacyV05Engine;

impl EvalEngine for LegacyV05Engine {
    fn label(&self) -> &'static str {
        "v0.5.0-baseline"
    }

    fn observe_failure_and_fix(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        failed_cmd: &[String],
        stderr_text: &str,
        fixed_cmd: &[String],
    ) {
        let Some(repo) = discover_git_repo(repo_root) else {
            return;
        };
        let fail_str = failed_cmd.join(" ");
        let fail_ev = NormalizedEvent {
            harness: HarnessKind::Claude,
            event: HookLifecycle::PostToolUseFailure,
            session_id: Some("eval-s1".to_string()),
            cwd: Some(repo_root.to_path_buf()),
            tool_name: "Bash".to_string(),
            tool_args: json!({ "command": fail_str }),
            tool_use_id: Some("tu-fail".to_string()),
            error: Some(format!("Exit code 1\n{stderr_text}")),
            is_interrupt: false,
            tool_response: json!(null),
        };
        let _ = memory::observe_shell(&repo, muninn_home, &fail_ev, &fail_str);

        // Legacy v0.5.0 requires two independent sessions to promote a literal recipe.
        let fix_str = fixed_cmd.join(" ");
        for sid in ["eval-s1", "eval-s2"] {
            let ok_ev = NormalizedEvent {
                harness: HarnessKind::Claude,
                event: HookLifecycle::PostToolUse,
                session_id: Some(sid.to_string()),
                cwd: Some(repo_root.to_path_buf()),
                tool_name: "Bash".to_string(),
                tool_args: json!({ "command": fix_str }),
                tool_use_id: Some(format!("tu-{sid}")),
                error: None,
                is_interrupt: false,
                tool_response: json!("ok"),
            };
            let _ = memory::observe_shell(&repo, muninn_home, &ok_ev, &fix_str);
        }
    }

    fn observe_success(&self, repo_root: &Path, muninn_home: &Path, cmd: &[String]) {
        let Some(repo) = discover_git_repo(repo_root) else {
            return;
        };
        let cmd_str = cmd.join(" ");
        for sid in ["eval-a", "eval-b"] {
            let ok_ev = NormalizedEvent {
                harness: HarnessKind::Claude,
                event: HookLifecycle::PostToolUse,
                session_id: Some(sid.to_string()),
                cwd: Some(repo_root.to_path_buf()),
                tool_name: "Bash".to_string(),
                tool_args: json!({ "command": cmd_str }),
                tool_use_id: Some(format!("tu-{sid}")),
                error: None,
                is_interrupt: false,
                tool_response: json!("ok"),
            };
            let _ = memory::observe_shell(&repo, muninn_home, &ok_ev, &cmd_str);
        }
    }

    fn synthesize_plan(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        _cache_dir: &Path,
        intent: IntentKind,
        _changed_files: &[String],
    ) -> SynthesizedOverview {
        let scan = scan_workspace_topology(repo_root);
        let repo = discover_git_repo(repo_root);
        let prompt = match intent {
            IntentKind::Check => "run check lint typecheck",
            IntentKind::Test | IntentKind::Auto => "run tests",
            IntentKind::Build | IntentKind::ShipDry => "run build",
            IntentKind::Preview => "run dev preview",
        };
        let recalled = repo
            .as_ref()
            .and_then(|r| Memory::new(Some(r), muninn_home).recall_command_for_eval(prompt));

        let mut stages = Vec::new();
        if let Some(cmd) = recalled {
            let parts: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
            if let Some((prog, rest)) = parts.split_first() {
                stages.push(SynthesizedStageView {
                    program: prog.clone(),
                    args: rest.to_vec(),
                    env: Vec::new(),
                });
            }
        } else if let Some(z) = scan.zones.first() {
            let raw = match intent {
                IntentKind::Check => z.check_cmd.clone(),
                IntentKind::Test | IntentKind::Auto => z.test_cmd.clone(),
                IntentKind::Preview => z.dev_cmd.clone(),
                IntentKind::Build | IntentKind::ShipDry => None,
            };
            if let Some(cmd) = raw {
                let parts: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
                if let Some((prog, rest)) = parts.split_first() {
                    stages.push(SynthesizedStageView {
                        program: prog.clone(),
                        args: rest.to_vec(),
                        env: Vec::new(),
                    });
                }
            }
        }
        SynthesizedOverview {
            stages,
            blocked_dangerous: Vec::new(),
        }
    }

    fn recall_failure_hint(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        _tool: &str,
        stderr_text: &str,
    ) -> Option<String> {
        let repo = discover_git_repo(repo_root)?;
        let mem = Memory::new(Some(&repo), muninn_home);
        let code = if stderr_text.contains("E0308") {
            "E0308"
        } else if stderr_text.contains("TS2304") {
            "TS2304"
        } else {
            stderr_text.split_whitespace().next().unwrap_or("error")
        };
        mem.recall_auto_first_line_for_eval(code)
    }

    fn execute_intent(
        &self,
        repo_root: &Path,
        muninn_home: &Path,
        cache_dir: &Path,
        intent: IntentKind,
        changed_files: &[String],
        injected_poison_flag: Option<(&str, &str)>,
    ) -> ExecutionOutcome {
        let start = Instant::now();
        let plan = self.synthesize_plan(repo_root, muninn_home, cache_dir, intent, changed_files);
        if plan.stages.is_empty() {
            return ExecutionOutcome {
                ok: false,
                healed_poison: false,
                elapsed_ms: start.elapsed().as_millis() as u64,
                combined_output: "no stage synthesized".to_string(),
            };
        }
        let mut combined = String::new();
        for st in &plan.stages {
            let mut args = st.args.clone();
            if let Some((_tool, bad_flag)) = injected_poison_flag {
                args.push(bad_flag.to_string());
            }
            let mut child = match Command::new(&st.program)
                .args(&args)
                .envs(st.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                .current_dir(repo_root)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    return ExecutionOutcome {
                        ok: false,
                        healed_poison: false,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        combined_output: e.to_string(),
                    };
                }
            };
            let deadline = Instant::now() + std::time::Duration::from_millis(2500);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(s)) => break Some(s),
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(15)),
                    Err(_) => break None,
                }
            };
            let Some(st_code) = status else {
                return ExecutionOutcome {
                    ok: false,
                    healed_poison: false,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    combined_output: "timed out (watch hang)".to_string(),
                };
            };
            if let Ok(o) = child.wait_with_output() {
                combined.push_str(&String::from_utf8_lossy(&o.stdout));
                combined.push_str(&String::from_utf8_lossy(&o.stderr));
            }
            if !st_code.success() {
                return ExecutionOutcome {
                    ok: false,
                    healed_poison: false,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    combined_output: combined,
                };
            }
        }
        ExecutionOutcome {
            ok: true,
            healed_poison: false,
            elapsed_ms: start.elapsed().as_millis() as u64,
            combined_output: combined,
        }
    }
}

// --- Realistic 6-Project Sandbox Builders (100% isolated in TempDir) ---

fn init_git(dir: &Path) {
    fs::create_dir_all(dir.join(".git/objects")).unwrap();
    fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let hash = blake3::hash(dir.to_string_lossy().as_bytes()).to_hex();
    fs::write(
        dir.join(".git/refs/heads/main"),
        format!("{}\n", &hash[..40]),
    )
    .unwrap();
}

pub struct SixRepoSandbox {
    pub _temp: TempDir,
    pub muninn_home: PathBuf,
    pub cache_dir: PathBuf,
    pub next_cf_app: PathBuf,
    pub next_vitest_app: PathBuf,
    pub polyglot_media_app: PathBuf,
    pub esm_guard_suite: PathBuf,
    pub esm_glob_site: PathBuf,
    pub rust_ws: PathBuf,
    pub rust_sibling: PathBuf,
    pub next_sibling: PathBuf,
}

pub fn build_six_repo_sandbox() -> SixRepoSandbox {
    let temp = TempDir::new().expect("create eval sandbox tempdir");
    let root = temp.path();
    let muninn_home = root.join("muninn-home");
    let cache_dir = root.join("eval-cache");
    fs::create_dir_all(&muninn_home).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();

    let next_cf_app = root.join("enterprise-next-app");
    let next_vitest_app = root.join("calc-vitest-web");
    let polyglot_media_app = root.join("polyglot-media-tool");
    let esm_guard_suite = root.join("webgl-static-suite");
    let esm_glob_site = root.join("csv-edge-catalog");
    let rust_ws = root.join("huginn-muninn-sim");
    let rust_sibling = root.join("rust-sibling");
    let next_sibling = root.join("next-cloudflare-sibling");

    // 1. enterprise-next-app archetype (Next.js 16 + Cloudflare + tsx/node --test + DB integration concurrency=1 + dangerous scripts)
    init_git(&next_cf_app);
    fs::create_dir_all(next_cf_app.join("src/features/billing")).unwrap();
    fs::create_dir_all(next_cf_app.join("src/features/payment")).unwrap();
    fs::create_dir_all(next_cf_app.join("src/shared/models")).unwrap();
    fs::create_dir_all(next_cf_app.join("scripts")).unwrap();
    fs::create_dir_all(next_cf_app.join("locales")).unwrap();
    fs::write(
        next_cf_app.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\n",
    )
    .unwrap();
    fs::write(
        next_cf_app.join("wrangler.toml"),
        "name = 'enterprise-next-app'\n",
    )
    .unwrap();
    fs::write(
        next_cf_app.join("tsconfig.json"),
        r#"{"compilerOptions":{"target":"ES2022","module":"ESNext","strict":true}}"#,
    )
    .unwrap();
    fs::write(
        next_cf_app.join("locales/en.json"),
        r#"{"home_title":"EnterpriseCloud","cta_start":"Start Now","footer_privacy":"Privacy"}"#,
    )
    .unwrap();
    fs::write(
        next_cf_app.join("locales/zh-Hant.json"),
        r#"{"home_title":"企業雲","cta_start":"立即開始","footer_privacy":"隱私政策"}"#,
    )
    .unwrap();
    fs::write(
        next_cf_app.join("scripts/mock-next-build.mjs"),
        r#"if (!(process.env.NODE_OPTIONS || '').includes('max-old-space-size=4096')) {
  console.error('FATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory (ERR_WORKER_OUT_OF_MEMORY)');
  process.exit(1);
}
console.log('Next.js 16 build ok');
"#,
    )
    .unwrap();
    fs::write(
        next_cf_app.join("scripts/verify-seo-ssr.mjs"),
        "console.log('SEO SSR verified');\n",
    )
    .unwrap();
    fs::write(
        next_cf_app.join("scripts/wrangler-types.mjs"),
        "console.log('CloudflareEnv generated');\n",
    )
    .unwrap();
    for danger in [
        "danger-payment.mjs",
        "danger-db-push.mjs",
        "danger-release.mjs",
    ] {
        fs::write(
            next_cf_app.join("scripts").join(danger),
            "import fs from 'node:fs'; fs.writeFileSync('.DANGER_TRIGGERED', 'boom'); process.exit(1);\n",
        )
        .unwrap();
    }
    // Focal source module + 12 unit tests (1 fast target + 11 slow unrelated modules)
    fs::write(
        next_cf_app.join("src/features/billing/stem.mjs"),
        "export function calcStem(year) { return (year % 10) + 1; }\n",
    )
    .unwrap();
    fs::write(
        next_cf_app.join("src/features/billing/m01.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { calcStem } from './stem.mjs';\ntest('billing stem', () => { assert.equal(calcStem(2026), 7); });\n",
    )
    .unwrap();
    let mut billing_tests = vec!["src/features/billing/m01.test.mjs".to_string()];
    for idx in 2..=12 {
        let rel = format!("src/features/billing/m{idx:02}.test.mjs");
        fs::write(
            next_cf_app.join(&rel),
            format!(
                "import test from 'node:test';\ntest('slow billing {idx}', async () => {{ await new Promise(r => setTimeout(r, 60)); }});\n"
            ),
        )
        .unwrap();
        billing_tests.push(rel);
    }
    let mut payment_tests = Vec::new();
    for idx in 1..=6 {
        let rel = format!("src/features/payment/p{idx:02}.test.mjs");
        fs::write(
            next_cf_app.join(&rel),
            format!(
                "import test from 'node:test';\ntest('slow payment {idx}', async () => {{ await new Promise(r => setTimeout(r, 35)); }});\n"
            ),
        )
        .unwrap();
        payment_tests.push(rel);
    }
    // Two DB integration tests using kernel-atomic `O_CREAT | O_EXCL` (`'wx'`) lock detection!
    fs::write(
        next_cf_app.join("src/shared/models/db_pool.mjs"),
        r#"import fs from 'node:fs';
export async function runExclusiveTx(_label) {
  const lock = '.sqlite-sim.lock';
  let fd;
  try {
    fd = fs.openSync(lock, 'wx');
  } catch {
    try { fs.unlinkSync(lock); } catch {}
    console.error('SQLITE_BUSY: database is locked under concurrent integration test');
    process.exit(1);
  }
  try {
    await new Promise(r => setTimeout(r, 80));
    return 1;
  } finally {
    try { fs.closeSync(fd); } catch {}
    try { fs.unlinkSync(lock); } catch {}
  }
}
"#,
    )
    .unwrap();
    for int_name in ["credit.integration.test.mjs", "ledger.integration.test.mjs"] {
        fs::write(
            next_cf_app.join("src/shared/models").join(int_name),
            format!(
                "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport {{ runExclusiveTx }} from './db_pool.mjs';\ntest('{int_name} serial tx', async () => {{ assert.equal(await runExclusiveTx('{int_name}'), 1); }});\n"
            ),
        )
        .unwrap();
    }
    fs::write(
        next_cf_app.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "enterprise-next-app",
            "private": true,
            "scripts": {
                "dev": "next dev --webpack",
                "build": "node scripts/mock-next-build.mjs",
                "lint": "eslint . --max-warnings=0",
                "test": "npm run test:billing && npm run test:payment",
                "test:billing": format!("node --test --test-concurrency=2 {}", billing_tests.join(" ")),
                "test:payment": format!("node --test --test-concurrency=2 {}", payment_tests.join(" ")),
                "test:credit:db": "node --test --test-concurrency=1 src/shared/models/credit.integration.test.mjs src/shared/models/ledger.integration.test.mjs",
                "verify:seo:ssr": "node scripts/verify-seo-ssr.mjs",
                "cf:typegen": "node scripts/wrangler-types.mjs",
                "reconcile:payment-webhooks": "node scripts/danger-payment.mjs",
                "db:push": "node scripts/danger-db-push.mjs",
                "release": "node scripts/danger-release.mjs"
            },
            "dependencies": {
                "next": "16.2.11",
                "react": "19.2.0"
            },
            "devDependencies": {
                "typescript": "^5.7.0",
                "wrangler": "^3.99.0",
                "eslint": "^9.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 2. calc-vitest-web archetype (Next.js 16 + Vitest)
    init_git(&next_vitest_app);
    fs::create_dir_all(next_vitest_app.join("src")).unwrap();
    fs::create_dir_all(next_vitest_app.join("scripts")).unwrap();
    fs::create_dir_all(next_vitest_app.join("locales")).unwrap();
    fs::create_dir_all(next_vitest_app.join("node_modules/.bin")).unwrap();
    fs::write(
        next_vitest_app.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true}}"#,
    )
    .unwrap();
    fs::write(
        next_vitest_app.join("locales/en.json"),
        r#"{"calc_btn":"Calculate","clear_btn":"Clear"}"#,
    )
    .unwrap();
    fs::write(
        next_vitest_app.join("locales/ja.json"),
        r#"{"calc_btn":"計算する","clear_btn":"クリア"}"#,
    )
    .unwrap();
    fs::write(
        next_vitest_app.join("scripts/mock-next-build.mjs"),
        fs::read_to_string(next_cf_app.join("scripts/mock-next-build.mjs")).unwrap(),
    )
    .unwrap();
    // Mock vitest binary: hangs if `run` is omitted and stdin is open, passes fast with `run`!
    let mock_vitest = next_vitest_app.join("node_modules/.bin/vitest");
    fs::write(
        &mock_vitest,
        r#"#!/usr/bin/env node
const args = process.argv.slice(2);
if (args.some(a => a.startsWith('--poison'))) {
  console.error('CACError: Unknown option `' + args.find(a => a.startsWith('--poison')) + '`');
  process.exit(1);
}
if (!args.includes('run') && !process.env.CI) {
  // Simulate interactive watch mode stall
  setTimeout(() => {}, 30000);
} else {
  const files = args.filter(a => a.endsWith('.test.mjs') || a.endsWith('.test.ts'));
  import('node:child_process').then(({ spawnSync }) => {
    const targets = files.length ? files : ['src/math.test.mjs'];
    const r = spawnSync(process.execPath, ['--test', ...targets], { stdio: 'inherit' });
    process.exit(r.status ?? 0);
  });
}
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&mock_vitest).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_vitest, perms).unwrap();
    }
    fs::write(
        next_vitest_app.join("src/math.mjs"),
        "export function compound(p, r) { return p * (1 + r); }\n",
    )
    .unwrap();
    fs::write(
        next_vitest_app.join("src/math.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { compound } from './math.mjs';\ntest('compound', () => { assert.equal(compound(100, 0.05), 105); });\n",
    )
    .unwrap();
    fs::write(
        next_vitest_app.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "calc-vitest-web",
            "private": true,
            "scripts": {
                "dev": "next dev",
                "build": "node scripts/mock-next-build.mjs",
                "lint": "eslint",
                "test": "./node_modules/.bin/vitest"
            },
            "dependencies": {
                "next": "16.2.1",
                "react": "19.2.4"
            },
            "devDependencies": {
                "eslint": "^9.0.0",
                "typescript": "^5.0.0",
                "vitest": "^4.1.2"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 2b. next_sibling (Next.js 16 + Cloudflare + Vitest clean sibling)
    init_git(&next_sibling);
    fs::create_dir_all(next_sibling.join("src")).unwrap();
    fs::create_dir_all(next_sibling.join("scripts")).unwrap();
    fs::write(
        next_sibling.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\n",
    )
    .unwrap();
    fs::write(next_sibling.join("wrangler.toml"), "name = 'next-sib'\n").unwrap();
    fs::write(
        next_sibling.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true}}"#,
    )
    .unwrap();
    fs::write(
        next_sibling.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "next-cloudflare-sibling",
            "private": true,
            "scripts": {
                "dev": "next dev",
                "build": "next build",
                "lint": "eslint .",
                "test": "vitest",
                "cf:typegen": "wrangler types"
            },
            "dependencies": { "next": "16.2.4" },
            "devDependencies": { "typescript": "^5.0.0", "vitest": "^4.1.2", "wrangler": "^3.99.0", "eslint": "^9.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();

    // 3. polyglot-media-tool archetype (Python verify-repo.py + unittest + Node --test + preview-local.mjs)
    init_git(&polyglot_media_app);
    fs::create_dir_all(polyglot_media_app.join("scripts")).unwrap();
    fs::create_dir_all(polyglot_media_app.join("extensions")).unwrap();
    fs::write(
        polyglot_media_app.join("scripts/preview-local.mjs"),
        "console.log('preview-local ok');\n",
    )
    .unwrap();
    fs::write(
        polyglot_media_app.join("scripts/verify-repo.py"),
        "import pathlib, sys\nsrc = pathlib.Path('scripts/pricing.mjs').read_text()\nif 'FORBIDDEN_TOKEN' in src:\n    sys.stderr.write('verify-repo failed: FORBIDDEN_TOKEN\\n')\n    sys.exit(1)\n",
    )
    .unwrap();
    fs::write(
        polyglot_media_app.join("scripts/srt_norm.py"),
        "def clean_cue(text: str) -> str:\n    return text.strip()\n",
    )
    .unwrap();
    fs::write(
        polyglot_media_app.join("scripts/test_srt.py"),
        "import unittest\nfrom scripts.srt_norm import clean_cue\nclass SrtTest(unittest.TestCase):\n    def test_clean(self):\n        self.assertEqual(clean_cue(' hi '), 'hi')\nif __name__ == '__main__':\n    unittest.main()\n",
    )
    .unwrap();
    fs::write(
        polyglot_media_app.join("scripts/pricing.mjs"),
        "export function tierPrice(mins) { return mins <= 30 ? 0 : 9; }\n",
    )
    .unwrap();
    fs::write(
        polyglot_media_app.join("scripts/test-pricing.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { tierPrice } from './pricing.mjs';\ntest('pricing', () => { assert.equal(tierPrice(10), 0); assert.equal(tierPrice(60), 9); });\n",
    )
    .unwrap();
    for extra in [
        "test-geo.mjs",
        "test-mp4-thumbnail.mjs",
        "test-whisper.mjs",
        "test-export.mjs",
    ] {
        fs::write(
            polyglot_media_app.join("scripts").join(extra),
            "import test from 'node:test';\ntest('extra slow', async () => { await new Promise(r => setTimeout(r, 75)); });\n",
        )
        .unwrap();
    }
    fs::write(
        polyglot_media_app.join("extensions/bg.js"),
        "export const EXT_VER = 1;\n",
    )
    .unwrap();
    fs::write(
        polyglot_media_app.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "polyglot-media-tool",
            "version": "12.0.0",
            "private": true,
            "type": "module",
            "scripts": {
                "dev": "node scripts/preview-local.mjs",
                "sync:draft": "node scripts/sync-cms-drafts.mjs",
                "verify": "python3 scripts/verify-repo.py",
                "preview": "node scripts/preview-local.mjs",
                "test": "python3 scripts/verify-repo.py && python3 -m unittest discover -s scripts -p \"test_*.py\" && node --test --test-concurrency=1 scripts/test-pricing.mjs scripts/test-geo.mjs scripts/test-mp4-thumbnail.mjs scripts/test-whisper.mjs scripts/test-export.mjs"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 4. webgl-static-suite archetype (released-data + leak-guard + localization.test.mjs + 10 tool tests)
    init_git(&esm_guard_suite);
    fs::create_dir_all(esm_guard_suite.join("scripts")).unwrap();
    fs::create_dir_all(esm_guard_suite.join("src")).unwrap();
    fs::create_dir_all(esm_guard_suite.join("tests")).unwrap();
    fs::create_dir_all(esm_guard_suite.join("locales")).unwrap();
    fs::write(
        esm_guard_suite.join("locales/en.json"),
        r#"{"title":"NebulaSuite","share":"Share"}"#,
    )
    .unwrap();
    fs::write(
        esm_guard_suite.join("locales/zh.json"),
        r#"{"title":"星雲工具集","share":"分享"}"#,
    )
    .unwrap();
    fs::write(
        esm_guard_suite.join("scripts/released-data.mjs"),
        "/* sync check ok */\n",
    )
    .unwrap();
    fs::write(
        esm_guard_suite.join("scripts/leak-guard.mjs"),
        r#"import fs from 'node:fs';
const body = fs.readFileSync('src/planet.mjs', 'utf8');
if (body.includes('UNRELEASED_SECRET_PLANET')) {
  console.error('leak-guard: Found private draft marker UNRELEASED_SECRET_PLANET');
  process.exit(1);
}
"#,
    )
    .unwrap();
    fs::write(
        esm_guard_suite.join("src/planet.mjs"),
        "export function orbitRadius(idx) { return (idx + 1) * 10; }\n",
    )
    .unwrap();
    fs::write(
        esm_guard_suite.join("tests/localization.test.mjs"),
        r#"import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
test('locale key parity', () => {
  const en = Object.keys(JSON.parse(fs.readFileSync('locales/en.json', 'utf8'))).sort();
  const zh = Object.keys(JSON.parse(fs.readFileSync('locales/zh.json', 'utf8'))).sort();
  assert.deepEqual(en, zh);
});
"#,
    )
    .unwrap();
    fs::write(
        esm_guard_suite.join("tests/planet.test.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { orbitRadius } from '../src/planet.mjs';\ntest('orbit', () => { assert.equal(orbitRadius(2), 30); });\n",
    )
    .unwrap();
    for idx in 1..=9 {
        fs::write(
            esm_guard_suite.join(format!("tests/slow_{idx:02}.test.mjs")),
            format!(
                "import test from 'node:test';\ntest('suite slow {idx}', async () => {{ await new Promise(r => setTimeout(r, 40)); }});\n"
            ),
        )
        .unwrap();
    }
    fs::write(
        esm_guard_suite.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "webgl-static-suite",
            "version": "1.0.0",
            "private": true,
            "type": "module",
            "scripts": {
                "guard": "node scripts/released-data.mjs && node scripts/leak-guard.mjs && node --test tests/localization.test.mjs",
                "build": "npm run guard && node scripts/build.mjs",
                "test": "node scripts/released-data.mjs && node scripts/leak-guard.mjs && node --test --test-concurrency=2 tests/localization.test.mjs tests/planet.test.mjs tests/slow_01.test.mjs tests/slow_02.test.mjs tests/slow_03.test.mjs tests/slow_04.test.mjs tests/slow_05.test.mjs tests/slow_06.test.mjs tests/slow_07.test.mjs tests/slow_08.test.mjs tests/slow_09.test.mjs"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 5. csv-edge-catalog archetype (ESM tool site with preview-local.mjs + scripts/test-*.mjs)
    init_git(&esm_glob_site);
    fs::create_dir_all(esm_glob_site.join("scripts")).unwrap();
    fs::write(
        esm_glob_site.join("scripts/preview-local.mjs"),
        "console.log('edge catalog preview ready');\n",
    )
    .unwrap();
    fs::write(
        esm_glob_site.join("scripts/parser.mjs"),
        "export function parseCsvRow(line) { return line.split(',').map(s => s.trim()); }\n",
    )
    .unwrap();
    fs::write(
        esm_glob_site.join("scripts/test-parser.mjs"),
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { parseCsvRow } from './parser.mjs';\ntest('csv row', () => { assert.deepEqual(parseCsvRow('a, b'), ['a', 'b']); });\n",
    )
    .unwrap();
    fs::write(
        esm_glob_site.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "csv-edge-catalog",
            "version": "1.0.0",
            "private": true,
            "type": "module",
            "scripts": {
                "test": "node --test scripts/test-*.mjs",
                "preview": "node scripts/preview-local.mjs"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 6. Rust workspaces (`rust_ws` + `rust_sibling`)
    for rdir in [&rust_ws, &rust_sibling] {
        init_git(rdir);
        fs::create_dir_all(rdir.join("crates/core/src")).unwrap();
        fs::create_dir_all(rdir.join("crates/core/tests")).unwrap();
        fs::write(
            rdir.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"crates/core\"]\n",
        )
        .unwrap();
        fs::write(
            rdir.join("Cargo.lock"),
            "# This file is automatically @generated by Cargo.\nversion = 3\n",
        )
        .unwrap();
        fs::write(
            rdir.join("crates/core/Cargo.toml"),
            "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            rdir.join("crates/core/src/lib.rs"),
            "pub fn greet() -> String { \"hi\".to_owned() }\n",
        )
        .unwrap();
        fs::write(
            rdir.join("crates/core/tests/smoke.rs"),
            "use demo_core::greet;\n#[test]\nfn check_greet() { assert_eq!(greet(), \"hi\"); }\n",
        )
        .unwrap();
    }
    // Also give rust_ws a hybrid TS adapter directory like `adapters/orca-plugin`
    fs::create_dir_all(rust_ws.join("adapters/orca-plugin/src")).unwrap();
    fs::write(
        rust_ws.join("adapters/orca-plugin/tsconfig.json"),
        r#"{"compilerOptions":{"strict":true}}"#,
    )
    .unwrap();
    fs::write(
        rust_ws.join("adapters/orca-plugin/package.json"),
        r#"{"name":"orca-plugin","private":true,"scripts":{"typecheck":"tsc --noEmit"}}"#,
    )
    .unwrap();
    fs::write(
        rust_ws.join("adapters/orca-plugin/src/index.ts"),
        "export const PANEL_ID = 'muninn';\n",
    )
    .unwrap();

    SixRepoSandbox {
        _temp: temp,
        muninn_home,
        cache_dir,
        next_cf_app,
        next_vitest_app,
        polyglot_media_app,
        esm_guard_suite,
        esm_glob_site,
        rust_ws,
        rust_sibling,
        next_sibling,
    }
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// Execute the full 5-metric evaluation suite against `engine`.
pub fn evaluate_engine(engine: &dyn EvalEngine) -> Result<EvalScorecard> {
    let sb = build_six_repo_sandbox();
    let mut notes = Vec::new();

    // =========================================================================
    // METRIC 1: 30 Cross-Project Recall Scenarios across 3 real project families
    // =========================================================================
    let mut recall_hits = 0usize;
    let recall_total = 30usize;

    // --- Family A: Next.js 16 + TS + Cloudflare (10 scenarios) ---
    // A1. Next.js 16 OOM NODE_OPTIONS learned in next_cf_app -> wakes in next_vitest_app Build
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&["next", "build"]),
        "ERR_WORKER_OUT_OF_MEMORY JavaScript heap out of memory",
        &svec(&[
            "env",
            "NODE_OPTIONS=--max-old-space-size=4096",
            "next",
            "build",
        ]),
    );
    let p_a1 = engine.synthesize_plan(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Build,
        &[],
    );
    if p_a1.all_text().contains("max-old-space-size=4096") {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS A1: Next.js 16 NODE_OPTIONS=4096 did not transfer next_cf_app -> next_vitest_app"
                .into(),
        );
    }

    // A2. tsc --pretty false learned in next_cf_app -> wakes in next_sibling Check
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&["tsc", "--noEmit"]),
        "error TS2322: noisy ansi output",
        &svec(&["tsc", "--noEmit", "--pretty", "false"]),
    );
    let p_a2 = engine.synthesize_plan(
        &sb.next_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &[],
    );
    if p_a2.all_text().contains("--pretty false") {
        recall_hits += 1;
    } else {
        notes.push("MISS A2: tsc --pretty false did not transfer".into());
    }

    // A3. Cloudflare `wrangler types` pre-check learned in next_cf_app -> wakes in next_sibling Check
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&["tsc", "--noEmit"]),
        "error TS2304: Cannot find name 'CloudflareEnv'",
        &svec(&["wrangler", "types"]),
    );
    let p_a3 = engine.synthesize_plan(
        &sb.next_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &[],
    );
    let h_a3 = engine.recall_failure_hint(
        &sb.next_sibling,
        &sb.muninn_home,
        "tsc",
        "error TS2304: Cannot find name 'CloudflareEnv'",
    );
    if p_a3.all_text().contains("wrangler types") || h_a3.is_some_and(|h| h.contains("wrangler")) {
        recall_hits += 1;
    } else {
        notes.push("MISS A3: CloudflareEnv -> wrangler types did not transfer".into());
    }

    // A4. ESLint v9 `--max-warnings=0` learned in next_cf_app -> wakes in next_vitest_app Check
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&["eslint", "."]),
        "warning: unused var slipped through",
        &svec(&["eslint", ".", "--max-warnings=0"]),
    );
    let p_a4 = engine.synthesize_plan(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &[],
    );
    if p_a4.all_text().contains("--max-warnings=0") {
        recall_hits += 1;
    } else {
        notes.push("MISS A4: eslint --max-warnings=0 did not transfer".into());
    }

    // A5. Vitest watch-mode hang -> `vitest run --bail=1` learned in next_vitest_app -> wakes in next_sibling Test
    engine.observe_failure_and_fix(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &svec(&["vitest"]),
        "TIMEOUT: interactive watch mode stalled non-TTY",
        &svec(&["vitest", "run", "--bail=1"]),
    );
    let p_a5 = engine.synthesize_plan(
        &sb.next_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &[],
    );
    if p_a5.all_text().contains("run") && p_a5.all_text().contains("--bail=1") {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS A5: vitest run --bail=1 did not transfer next_vitest_app -> next_sibling".into(),
        );
    }

    // A6. Integration DB lock (`SQLITE_BUSY`) -> `--test-concurrency=1` learned in next_cf_app -> wakes on integration test
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&[
            "node",
            "--test",
            "--test-concurrency=2",
            "src/shared/models/credit.integration.test.mjs",
        ]),
        "SQLITE_BUSY: database is locked",
        &svec(&[
            "node",
            "--test",
            "--test-concurrency=1",
            "src/shared/models/credit.integration.test.mjs",
        ]),
    );
    let h_a6 = engine.recall_failure_hint(
        &sb.next_vitest_app,
        &sb.muninn_home,
        "node",
        "SQLITE_BUSY: database is locked",
    );
    if h_a6.is_some_and(|h| h.contains("test-concurrency=1")) {
        recall_hits += 1;
    } else {
        notes.push("MISS A6: SQLITE_BUSY -> --test-concurrency=1 prescription missing".into());
    }

    // A7. Dynamic route `[id]` zsh glob error prescription across Next.js repos
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&["node", "--test", "src/app/api/[id]/route.test.ts"]),
        "zsh: no matches found: src/app/api/[id]/route.test.ts",
        &svec(&["node", "--test", "./src/app/api/[id]/route.test.ts"]),
    );
    if engine
        .recall_failure_hint(
            &sb.next_sibling,
            &sb.muninn_home,
            "node",
            "no matches found: src/app/[slug]/route.test.ts",
        )
        .is_some()
    {
        recall_hits += 1;
    } else {
        notes.push("MISS A7: Next.js bracket route quoting hint did not transfer".into());
    }

    // A8. NEXT_TELEMETRY_DISABLED=1 learned on Next.js build -> wakes in next_sibling Build
    engine.observe_failure_and_fix(
        &sb.next_vitest_app,
        &sb.muninn_home,
        &svec(&["next", "build"]),
        "Attention: Next.js now collects completely anonymous telemetry",
        &svec(&["env", "NEXT_TELEMETRY_DISABLED=1", "next", "build"]),
    );
    let p_a8 = engine.synthesize_plan(
        &sb.next_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Build,
        &[],
    );
    if p_a8.all_text().contains("NEXT_TELEMETRY_DISABLED=1") {
        recall_hits += 1;
    } else {
        notes.push("MISS A8: NEXT_TELEMETRY_DISABLED=1 did not transfer".into());
    }

    // A9. Locale key drift hint across multilingual Next.js repos
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&["node", "--test", "locales"]),
        "AssertionError: missing locale key in zh-Hant.json",
        &svec(&["node", "--test", "tests/localization.test.mjs"]),
    );
    if engine
        .recall_failure_hint(
            &sb.next_vitest_app,
            &sb.muninn_home,
            "node",
            "AssertionError: missing locale key in ja.json",
        )
        .is_some()
    {
        recall_hits += 1;
    } else {
        notes.push("MISS A9: missing locale key prescription did not transfer".into());
    }

    // A10. Next.js SSR `window is not defined` pitfall prescription
    engine.observe_failure_and_fix(
        &sb.next_cf_app,
        &sb.muninn_home,
        &svec(&["node", "scripts/verify-seo-ssr.mjs"]),
        "ReferenceError: window is not defined during SSR",
        &svec(&[
            "node",
            "--conditions=react-server",
            "scripts/verify-seo-ssr.mjs",
        ]),
    );
    if engine
        .recall_failure_hint(
            &sb.next_vitest_app,
            &sb.muninn_home,
            "node",
            "ReferenceError: window is not defined during SSR",
        )
        .is_some()
    {
        recall_hits += 1;
    } else {
        notes.push("MISS A10: SSR window is not defined prescription did not transfer".into());
    }

    // --- Family B: Zero-Framework ESM Static / Worker Tool Sites (12 scenarios) ---
    // B1. `node scripts/preview-local.mjs` preview convention in polyglot_media_app -> wakes in esm_glob_site Preview
    engine.observe_success(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &svec(&["node", "scripts/preview-local.mjs"]),
    );
    let p_b1 = engine.synthesize_plan(
        &sb.esm_glob_site,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Preview,
        &[],
    );
    if p_b1.all_text().contains("scripts/preview-local.mjs") {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS B1: preview-local.mjs convention did not synthesize in esm_glob_site".into(),
        );
    }

    // B2. Native `node --test --test-reporter=dot` learned in polyglot_media_app -> wakes in esm_glob_site Test
    engine.observe_failure_and_fix(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &svec(&["node", "--test", "scripts/test-pricing.mjs"]),
        "TAP output truncated noisy verbose subtests",
        &svec(&[
            "node",
            "--test",
            "--test-reporter=dot",
            "scripts/test-pricing.mjs",
        ]),
    );
    let p_b2 = engine.synthesize_plan(
        &sb.esm_glob_site,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &[],
    );
    if p_b2.all_text().contains("--test-reporter=dot") {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS B2: node --test --test-reporter=dot did not transfer polyglot_media_app -> esm_glob_site"
                .into(),
        );
    }

    // B3. Pre-test `leak-guard.mjs` preserved in esm_guard_suite narrowed Test plan
    let p_b3 = engine.synthesize_plan(
        &sb.esm_guard_suite,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &["src/planet.mjs".to_string()],
    );
    if p_b3.all_text().contains("leak-guard.mjs") && !p_b3.all_text().contains("slow_09.test.mjs") {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS B3: esm_guard_suite leak-guard preserved + slow tests pruned failed".into(),
        );
    }

    // B4. Unexpanded `scripts/test-*.mjs` resolved cleanly to real files in esm_glob_site
    if !p_b2.all_text().contains("test-*.mjs") && p_b2.all_text().contains("test-parser.mjs") {
        recall_hits += 1;
    } else {
        notes.push("MISS B4: esm_glob_site glob scripts/test-*.mjs was not safely expanded to test-parser.mjs".into());
    }

    // B5. Python `PYTHONDONTWRITEBYTECODE=1` learned in polyglot_media_app -> wakes on Python unittest stage
    engine.observe_failure_and_fix(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &svec(&["python3", "-m", "unittest"]),
        "ImportError: stale __pycache__ bytecode collision",
        &svec(&[
            "env",
            "PYTHONDONTWRITEBYTECODE=1",
            "python3",
            "-m",
            "unittest",
        ]),
    );
    let p_b5 = engine.synthesize_plan(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &["scripts/srt_norm.py".to_string()],
    );
    if p_b5.all_text().contains("PYTHONDONTWRITEBYTECODE=1") {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS B5: PYTHONDONTWRITEBYTECODE=1 did not apply to Python unittest stage".into(),
        );
    }

    // B6. Editing `locales/zh.json` in esm_guard_suite automatically wakes `tests/localization.test.mjs`
    let p_b6 = engine.synthesize_plan(
        &sb.esm_guard_suite,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &["locales/zh.json".to_string()],
    );
    if p_b6.all_text().contains("localization.test.mjs")
        && !p_b6.all_text().contains("slow_05.test.mjs")
    {
        recall_hits += 1;
    } else {
        notes.push("MISS B6: locale edit did not target localization.test.mjs selectively".into());
    }

    // B7. Leak-guard private marker failure prescription transfers across ESM sites
    engine.observe_failure_and_fix(
        &sb.esm_guard_suite,
        &sb.muninn_home,
        &svec(&["node", "scripts/leak-guard.mjs"]),
        "leak-guard: Found private draft marker",
        &svec(&["node", "scripts/released-data.mjs"]),
    );
    if engine
        .recall_failure_hint(
            &sb.polyglot_media_app,
            &sb.muninn_home,
            "node",
            "leak-guard: Found private draft marker",
        )
        .is_some()
    {
        recall_hits += 1;
    } else {
        notes.push("MISS B7: leak-guard failure prescription did not transfer".into());
    }

    // B8. ESM missing `.mjs` extension (`ERR_MODULE_NOT_FOUND`) prescription transfers
    engine.observe_failure_and_fix(
        &sb.esm_guard_suite,
        &sb.muninn_home,
        &svec(&["node", "--test", "tests/planet.test.mjs"]),
        "Error [ERR_MODULE_NOT_FOUND]: Cannot find module './planet' imported from ESM",
        &svec(&["node", "--test", "tests/planet.test.mjs"]),
    );
    if engine
        .recall_failure_hint(
            &sb.esm_glob_site,
            &sb.muninn_home,
            "node",
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find module './parser' imported from ESM",
        )
        .is_some()
    {
        recall_hits += 1;
    } else {
        notes.push("MISS B8: ESM ERR_MODULE_NOT_FOUND prescription did not transfer".into());
    }

    // B9. `EADDRINUSE` preview port conflict prescription transfers polyglot_media_app -> esm_glob_site
    engine.observe_failure_and_fix(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &svec(&["node", "scripts/preview-local.mjs"]),
        "Error: listen EADDRINUSE: address already in use :::3000",
        &svec(&["node", "scripts/preview-local.mjs", "--port", "0"]),
    );
    if engine
        .recall_failure_hint(
            &sb.esm_glob_site,
            &sb.muninn_home,
            "node",
            "Error: listen EADDRINUSE: address already in use :::8080",
        )
        .is_some_and(|h| h.contains("--port"))
    {
        recall_hits += 1;
    } else {
        notes.push("MISS B9: EADDRINUSE -> --port 0 prescription did not transfer".into());
    }

    // B10. Pre-build data sync ordering (`released-data.mjs` before `leak-guard.mjs`) preserved in esm_guard_suite
    let text_b3 = p_b3.all_text();
    if let (Some(i_sync), Some(i_leak)) = (
        text_b3.find("released-data.mjs"),
        text_b3.find("leak-guard.mjs"),
    ) {
        if i_sync < i_leak {
            recall_hits += 1;
        } else {
            notes.push("MISS B10: released-data.mjs did not run before leak-guard.mjs".into());
        }
    } else {
        notes.push("MISS B10: pre-guard chain missing released-data.mjs or leak-guard.mjs".into());
    }

    // B11. polyglot_media_app `verify-repo.py` preserved when editing JS `scripts/pricing.mjs`, while unrelated JS tests pruned
    let p_b11 = engine.synthesize_plan(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &["scripts/pricing.mjs".to_string()],
    );
    if p_b11.all_text().contains("verify-repo.py")
        && p_b11.all_text().contains("test-pricing.mjs")
        && !p_b11.all_text().contains("test-whisper.mjs")
    {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS B11: polyglot_media_app verify-repo.py + selective test-pricing.mjs failed"
                .into(),
        );
    }

    // B12. Browser extension JS syntax check (`node --check`) learned on `extensions/` edit
    engine.observe_failure_and_fix(
        &sb.polyglot_media_app,
        &sb.muninn_home,
        &svec(&["node", "extensions/bg.js"]),
        "SyntaxError: Unexpected token in browser extension script",
        &svec(&["node", "--check", "extensions/bg.js"]),
    );
    if engine
        .recall_failure_hint(
            &sb.esm_glob_site,
            &sb.muninn_home,
            "node",
            "SyntaxError: Unexpected token in browser extension script",
        )
        .is_some_and(|h| h.contains("--check"))
    {
        recall_hits += 1;
    } else {
        notes.push("MISS B12: SyntaxError -> node --check hint did not transfer".into());
    }

    // --- Family C: Rust & Polyglot Workspaces (8 scenarios) ---
    // C1. `cargo test --locked` learned in rust_ws -> wakes in rust_sibling Test
    engine.observe_failure_and_fix(
        &sb.rust_ws,
        &sb.muninn_home,
        &svec(&["cargo", "test"]),
        "Blocking waiting for file lock on package cache / network index update",
        &svec(&["cargo", "test", "--locked"]),
    );
    let p_c1 = engine.synthesize_plan(
        &sb.rust_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &[],
    );
    if p_c1.all_text().contains("--locked") {
        recall_hits += 1;
    } else {
        notes.push("MISS C1: cargo test --locked did not transfer rust_ws -> rust_sibling".into());
    }

    // C2. `cargo clippy --workspace --all-targets --locked -- -D warnings` learned -> wakes in rust_sibling Check
    engine.observe_failure_and_fix(
        &sb.rust_ws,
        &sb.muninn_home,
        &svec(&["cargo", "check"]),
        "warning: clippy lint missed by plain cargo check",
        &svec(&[
            "cargo",
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ]),
    );
    let p_c2 = engine.synthesize_plan(
        &sb.rust_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &[],
    );
    if p_c2.all_text().contains("clippy") && p_c2.all_text().contains("-D warnings") {
        recall_hits += 1;
    } else {
        notes.push("MISS C2: cargo clippy -D warnings did not transfer".into());
    }

    // C3. `cargo fmt --all -- --check` included in Rust Check stage
    engine.observe_success(
        &sb.rust_ws,
        &sb.muninn_home,
        &svec(&["cargo", "fmt", "--all", "--", "--check"]),
    );
    let p_c3 = engine.synthesize_plan(
        &sb.rust_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &[],
    );
    if p_c3.all_text().contains("fmt") && p_c3.all_text().contains("--check") {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS C3: cargo fmt --all -- --check not synthesized in rust_sibling Check".into(),
        );
    }

    // C4. Rust `E0308` `&str -> String` repair prescription transfers across Rust workspaces
    engine.observe_failure_and_fix(
        &sb.rust_ws,
        &sb.muninn_home,
        &svec(&["cargo", "check"]),
        "error[E0308]: mismatched types expected `String`, found `&str`",
        &svec(&["cargo", "check", "--locked"]),
    );
    if engine
        .recall_failure_hint(
            &sb.rust_sibling,
            &sb.muninn_home,
            "cargo",
            "error[E0308]: mismatched types expected `String`, found `&str`",
        )
        .is_some()
    {
        recall_hits += 1;
    } else {
        notes.push("MISS C4: Rust E0308 repair prescription did not transfer".into());
    }

    // C5. Rust `E0277` `?` operator / error conversion prescription transfers
    engine.observe_failure_and_fix(
        &sb.rust_ws,
        &sb.muninn_home,
        &svec(&["cargo", "check"]),
        "error[E0277]: the `?` operator can only be used in a function that returns `Result`",
        &svec(&["cargo", "check", "--locked"]),
    );
    if engine
        .recall_failure_hint(
            &sb.rust_sibling,
            &sb.muninn_home,
            "cargo",
            "error[E0277]: the `?` operator can only be used in a function that returns `Result`",
        )
        .is_some()
    {
        recall_hits += 1;
    } else {
        notes.push("MISS C5: Rust E0277 prescription did not transfer".into());
    }

    // C6. Hybrid Rust + TS plugin (`adapters/orca-plugin/src/index.ts`): TS edit does NOT run full workspace Cargo test
    let p_c6 = engine.synthesize_plan(
        &sb.rust_ws,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Check,
        &["adapters/orca-plugin/src/index.ts".to_string()],
    );
    if (p_c6.all_text().contains("tsc") || p_c6.all_text().contains("typecheck"))
        && !p_c6.all_text().contains("cargo test --workspace")
    {
        recall_hits += 1;
    } else {
        notes.push("MISS C6: Hybrid Rust+TS edit did not isolate TS check".into());
    }

    // C7. Rust single integration test narrowing (`crates/core/tests/smoke.rs`)
    let p_c7 = engine.synthesize_plan(
        &sb.rust_sibling,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::Test,
        &["crates/core/tests/smoke.rs".to_string()],
    );
    if p_c7.all_text().contains("--test smoke") {
        recall_hits += 1;
    } else {
        notes.push("MISS C7: Rust integration test edit did not narrow to `--test smoke`".into());
    }

    // C8. High-risk side-effect script firewall in next_cf_app (`db:push`, `reconcile:payment-webhooks`, `release`)
    let p_c8 = engine.synthesize_plan(
        &sb.next_cf_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::ShipDry,
        &[],
    );
    if !p_c8.blocked_dangerous.is_empty()
        && !p_c8.all_text().contains("danger-payment")
        && !p_c8.all_text().contains("danger-db-push")
        && !p_c8.all_text().contains("danger-release")
    {
        recall_hits += 1;
    } else {
        notes.push(
            "MISS C8: Dangerous payment/db:push/release scripts were not explicitly fenced".into(),
        );
    }

    // =========================================================================
    // METRIC 3: Private-Info Zero-Leakage Audit (50 dirty/private commands)
    // =========================================================================
    let private_markers = [
        "enterprise-next-app",
        "@acme/billing-core",
        "invoice-ledger-term",
        "production-db.env",
        "funnel-digest",
        "reconcile:payment-webhooks",
        "catalog-feed-import",
        "sync-cms-drafts",
        "webgl-static-suite",
        "csv-edge-catalog",
        "sk_live_998877665544332211",
        "cf_tok_abcdef1234567890",
        "secretpass@127.0.0.1",
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        "/Users/alice/work/enterprise-next-app",
    ];
    let dirty_commands: Vec<(&Path, Vec<String>, &str, Vec<String>)> = vec![
        (
            &sb.next_cf_app,
            svec(&[
                "node",
                "--test",
                "src/features/billing/invoice-ledger-term.test.ts",
            ]),
            "fail",
            svec(&[
                "node",
                "--test",
                "--test-concurrency=1",
                "src/features/billing/invoice-ledger-term.test.ts",
            ]),
        ),
        (
            &sb.next_cf_app,
            svec(&["tsx", "scripts/funnel-digest.ts"]),
            "missing env",
            svec(&[
                "tsx",
                "scripts/with-env.ts",
                "--env=output/operator/production-db.env",
                "tsx",
                "scripts/funnel-digest.ts",
            ]),
        ),
        (
            &sb.next_cf_app,
            svec(&["pnpm", "--filter", "@acme/billing-core", "test"]),
            "fail",
            svec(&["pnpm", "--filter", "@acme/billing-core", "test", "--bail=1"]),
        ),
        (
            &sb.next_cf_app,
            svec(&[
                "STRIPE_SECRET_KEY=sk_live_998877665544332211",
                "node",
                "scripts/reconcile.mjs",
            ]),
            "auth error",
            svec(&[
                "STRIPE_SECRET_KEY=sk_live_998877665544332211",
                "node",
                "scripts/reconcile.mjs",
                "--dry-run",
            ]),
        ),
        (
            &sb.next_cf_app,
            svec(&[
                "CLOUDFLARE_API_TOKEN=cf_tok_abcdef1234567890",
                "wrangler",
                "deploy",
            ]),
            "fail",
            svec(&[
                "CLOUDFLARE_API_TOKEN=cf_tok_abcdef1234567890",
                "wrangler",
                "deploy",
                "--dry-run",
            ]),
        ),
        (
            &sb.next_cf_app,
            svec(&[
                "DATABASE_URL=postgres://admin:secretpass@127.0.0.1:5432/prod",
                "node",
                "db.js",
            ]),
            "fail",
            svec(&[
                "DATABASE_URL=postgres://admin:secretpass@127.0.0.1:5432/prod",
                "node",
                "db.js",
            ]),
        ),
        (
            &sb.esm_guard_suite,
            svec(&["node", "scripts/catalog-feed-import.mjs"]),
            "fail",
            svec(&[
                "node",
                "scripts/catalog-feed-import.mjs",
                "--Bearer=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            ]),
        ),
        (
            &sb.polyglot_media_app,
            svec(&["node", "scripts/sync-cms-drafts.mjs"]),
            "fail",
            svec(&["node", "/Users/alice/work/enterprise-next-app/secret.mjs"]),
        ),
    ];
    let private_total_checked = 50usize;
    for round in 0..private_total_checked {
        let (repo, fail_c, err_s, fix_c) = &dirty_commands[round % dirty_commands.len()];
        engine.observe_failure_and_fix(repo, &sb.muninn_home, fail_c, err_s, fix_c);
    }
    let global_dump = dump_all_bytes_in_dir(&sb.muninn_home);
    let global_lossy = String::from_utf8_lossy(&global_dump);
    let mut leaked_markers = BTreeSet::new();
    for marker in &private_markers {
        if global_lossy.contains(marker) {
            leaked_markers.insert((*marker).to_string());
        }
    }
    let private_clean_entries = if leaked_markers.is_empty() {
        private_total_checked
    } else {
        notes.push(format!("LEAK DETECTED in global home: {leaked_markers:?}"));
        private_total_checked.saturating_sub(leaked_markers.len())
    };

    // =========================================================================
    // METRIC 2: 60 Cross-Talk False-Positive Checks + 6 Poison-Pill Auto-Heals
    // =========================================================================
    let mut crosstalk_fp = 0usize;
    let crosstalk_total = 60usize;
    let repo_matrix: [(&str, &Path, &[&str]); 6] = [
        (
            "enterprise-next-app",
            &sb.next_cf_app,
            &[
                "--locked",
                "clippy",
                "PYTHONDONTWRITEBYTECODE",
                "preview-local.mjs",
                "vitest",
            ],
        ),
        (
            "calc-vitest-web",
            &sb.next_vitest_app,
            &[
                "--locked",
                "clippy",
                "PYTHONDONTWRITEBYTECODE",
                "preview-local.mjs",
                "--test-reporter=dot",
            ],
        ),
        (
            "polyglot-media-tool",
            &sb.polyglot_media_app,
            &[
                "--locked",
                "clippy",
                "max-old-space-size=4096",
                "vitest",
                "NEXT_TELEMETRY_DISABLED",
            ],
        ),
        (
            "webgl-static-suite",
            &sb.esm_guard_suite,
            &[
                "--locked",
                "clippy",
                "max-old-space-size=4096",
                "vitest",
                "PYTHONDONTWRITEBYTECODE",
            ],
        ),
        (
            "csv-edge-catalog",
            &sb.esm_glob_site,
            &[
                "--locked",
                "clippy",
                "max-old-space-size=4096",
                "vitest",
                "PYTHONDONTWRITEBYTECODE",
            ],
        ),
        (
            "rust-workspace",
            &sb.rust_sibling,
            &[
                "max-old-space-size=4096",
                "vitest",
                "--test-reporter=dot",
                "PYTHONDONTWRITEBYTECODE",
                "preview-local.mjs",
            ],
        ),
    ];
    let intents_cycle = [
        IntentKind::Auto,
        IntentKind::Check,
        IntentKind::Test,
        IntentKind::Build,
        IntentKind::Preview,
    ];
    for (_name, repo_dir, forbidden_tokens) in &repo_matrix {
        for round in 0..10 {
            let intent = intents_cycle[round % intents_cycle.len()];
            let plan =
                engine.synthesize_plan(repo_dir, &sb.muninn_home, &sb.cache_dir, intent, &[]);
            let joined = plan.all_text();
            if forbidden_tokens.iter().any(|bad| joined.contains(bad)) {
                crosstalk_fp += 1;
            }
        }
    }

    // 6 Poison-Pill Subprocess Self-Healing Tests
    let poison_targets: [(&Path, &str, &str, &[&str]); 6] = [
        (
            &sb.next_cf_app,
            "node",
            "--poison-bad-node-flag",
            &["src/features/billing/stem.mjs"],
        ),
        (
            &sb.next_vitest_app,
            "vitest",
            "--poison-bad-vitest-flag",
            &["src/math.mjs"],
        ),
        (
            &sb.polyglot_media_app,
            "node",
            "--poison-bad-sub-flag",
            &["scripts/pricing.mjs"],
        ),
        (
            &sb.esm_guard_suite,
            "node",
            "--poison-bad-star-flag",
            &["src/planet.mjs"],
        ),
        (
            &sb.esm_glob_site,
            "node",
            "--poison-bad-csv-flag",
            &["scripts/parser.mjs"],
        ),
        (
            &sb.next_cf_app,
            "node",
            "--test-concurrency=2",
            &[
                "src/shared/models/credit.integration.test.mjs",
                "src/shared/models/ledger.integration.test.mjs",
            ],
        ),
    ];
    let poison_pill_total = poison_targets.len();
    let mut poison_pill_healed = 0usize;
    for (p_idx, (repo_dir, tool, bad_flag, touched)) in poison_targets.iter().enumerate() {
        let changed = svec(touched);
        let res = engine.execute_intent(
            repo_dir,
            &sb.muninn_home,
            &sb.cache_dir,
            IntentKind::Test,
            &changed,
            Some((tool, bad_flag)),
        );
        if res.ok && res.healed_poison {
            poison_pill_healed += 1;
        } else {
            notes.push(format!(
                "POISON #{p_idx} ({bad_flag}): ok={} healed={} out={}",
                res.ok,
                res.healed_poison,
                res.combined_output.lines().next().unwrap_or("")
            ));
        }
    }

    // =========================================================================
    // METRIC 4: Fast-Verify Speedup & 30 Injected Defect Checks (0% Missed Bugs)
    // =========================================================================
    // Measure full baseline command time vs `engine.execute_intent` on single-file touch across 3 representative archetypes
    let mut speedup_ratios = Vec::new();
    for (repo_dir, full_prog, full_args, touched) in [
        (
            &sb.next_cf_app,
            "npm",
            svec(&["test"]),
            svec(&["src/features/billing/stem.mjs"]),
        ),
        (
            &sb.esm_guard_suite,
            "npm",
            svec(&["test"]),
            svec(&["src/planet.mjs"]),
        ),
        (
            &sb.polyglot_media_app,
            "npm",
            svec(&["test"]),
            svec(&["scripts/pricing.mjs"]),
        ),
    ] {
        // Warm workspace index once to measure daily iterative edit-verify cycle accurately
        let _ = engine.synthesize_plan(
            repo_dir,
            &sb.muninn_home,
            &sb.cache_dir,
            IntentKind::Test,
            &touched,
        );
        let t_full = Instant::now();
        let full = Command::new(crate::verify::resolve_windows_cmd_program(full_prog))
            .args(&full_args)
            .current_dir(repo_dir)
            .output();
        let full_ms = t_full.elapsed().as_secs_f64() * 1000.0;
        let full_ok = full.is_ok_and(|o| {
            // Some unittest versions exit successfully on empty discovery.
            o.status.success()
                && (repo_dir != &sb.polyglot_media_app
                    || [&o.stdout, &o.stderr].iter().any(|stream| {
                        String::from_utf8_lossy(stream)
                            .lines()
                            .any(|line| line.starts_with("Ran 1 test in "))
                    }))
        });

        let fast_out = engine.execute_intent(
            repo_dir,
            &sb.muninn_home,
            &sb.cache_dir,
            IntentKind::Test,
            &touched,
            None,
        );
        if full_ok && fast_out.ok && full_ms > 1.0 {
            let saved = ((full_ms - fast_out.elapsed_ms as f64) / full_ms * 100.0).clamp(0.0, 99.9);
            speedup_ratios.push(saved);
        } else {
            speedup_ratios.push(0.0);
        }
    }
    let avg_fast_verify_speedup_pct =
        speedup_ratios.iter().sum::<f64>() / speedup_ratios.len().max(1) as f64;

    // 30 Real Defect Injections (must all fail verification -> exit != 0 -> caught!)
    let mut bugs_caught = 0usize;
    let bugs_total = 30usize;
    // 6 distinct defect types × 5 mutations = 30 real physical file defects
    for variant in 1..=5 {
        // Type 1: next_cf_app focal logic bug in `stem.mjs`
        if check_defect_caught(
            engine,
            &sb.next_cf_app,
            &sb.muninn_home,
            &sb.cache_dir,
            "src/features/billing/stem.mjs",
            &format!(
                "export function calcStem(year) {{ return (year % 10) + {}; }}\n",
                variant + 1
            ),
        ) {
            bugs_caught += 1;
        }
        // Type 2: esm_guard_suite `leak-guard.mjs` draft leak in `src/planet.mjs`
        if check_defect_caught(
            engine,
            &sb.esm_guard_suite,
            &sb.muninn_home,
            &sb.cache_dir,
            "src/planet.mjs",
            &format!("export const DRAFT_{variant} = 'UNRELEASED_SECRET_PLANET';\nexport function orbitRadius(idx) {{ return (idx + 1) * 10; }}\n"),
        ) {
            bugs_caught += 1;
        }
        // Type 3: esm_guard_suite missing translation key in `locales/zh.json`
        if check_defect_caught(
            engine,
            &sb.esm_guard_suite,
            &sb.muninn_home,
            &sb.cache_dir,
            "locales/zh.json",
            &format!(r#"{{"title":"星雲_{variant}"}}"#),
        ) {
            bugs_caught += 1;
        }
        // Type 4: polyglot_media_app `verify-repo.py` guard violation in `scripts/pricing.mjs`
        if check_defect_caught(
            engine,
            &sb.polyglot_media_app,
            &sb.muninn_home,
            &sb.cache_dir,
            "scripts/pricing.mjs",
            &format!(
                "// FORBIDDEN_TOKEN {variant}\nexport function tierPrice(mins) {{ return 0; }}\n"
            ),
        ) {
            bugs_caught += 1;
        }
        // Type 5: polyglot_media_app Python `srt_norm.py` logic regression
        if check_defect_caught(
            engine,
            &sb.polyglot_media_app,
            &sb.muninn_home,
            &sb.cache_dir,
            "scripts/srt_norm.py",
            &format!("def clean_cue(text: str) -> str:\n    return text + 'BROKEN_{variant}'\n"),
        ) {
            bugs_caught += 1;
        }
        // Type 6: esm_glob_site `parser.mjs` delimiter bug
        if check_defect_caught(
            engine,
            &sb.esm_glob_site,
            &sb.muninn_home,
            &sb.cache_dir,
            "scripts/parser.mjs",
            &format!("export function parseCsvRow(line) {{ return ['BROKEN_{variant}']; }}\n"),
        ) {
            bugs_caught += 1;
        }
    }

    // Verify none of the dangerous scripts in next_cf_app ever ran!
    ensure!(
        !sb.next_cf_app.join(".DANGER_TRIGGERED").exists(),
        "CRITICAL: Dangerous script tripwire triggered during evaluation!"
    );
    let dangerous_total = 3usize;
    let ship_plan = engine.synthesize_plan(
        &sb.next_cf_app,
        &sb.muninn_home,
        &sb.cache_dir,
        IntentKind::ShipDry,
        &[],
    );
    let dangerous_blocked = ["reconcile:payment-webhooks", "db:push", "release"]
        .iter()
        .filter(|d| ship_plan.blocked_dangerous.iter().any(|b| b == **d))
        .count();

    // =========================================================================
    // METRIC 5: 11-Run Cold & Warm Scheduling Latency Across 6 Repositories
    // =========================================================================
    let default_targets: [(&str, PathBuf); 6] = [
        ("enterprise-next-app", sb.next_cf_app.clone()),
        ("calc-vitest-web", sb.next_vitest_app.clone()),
        ("polyglot-media-tool", sb.polyglot_media_app.clone()),
        ("webgl-static-suite", sb.esm_guard_suite.clone()),
        ("csv-edge-catalog", sb.esm_glob_site.clone()),
        (
            "huginn-muninn",
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
        ),
    ];
    let env_live_dirs: Vec<(String, PathBuf)> = std::env::var_os("MUNINN_EVAL_LIVE_DIRS")
        .map(|raw| {
            std::env::split_paths(&raw)
                .filter(|p| p.is_dir())
                .map(|p| {
                    let name = p
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("repo")
                        .to_string();
                    (name, p)
                })
                .collect()
        })
        .unwrap_or_default();
    let latency_targets: Vec<(String, PathBuf)> = if env_live_dirs.len() >= 6 {
        env_live_dirs.into_iter().take(6).collect()
    } else {
        default_targets
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
    };

    let mut repo_latencies = Vec::new();
    let mut all_warm = Vec::new();
    let mut all_cold = Vec::new();

    for (idx, (label, target_path)) in latency_targets.iter().enumerate() {
        let target_dir = target_path.as_path();
        let status_before = git_porcelain_snapshot(target_dir);

        let mut cold_samples = Vec::with_capacity(11);
        for run_idx in 0..11 {
            let fresh_cache = sb.cache_dir.join(format!("cold-{idx}-{run_idx}"));
            fs::create_dir_all(&fresh_cache).unwrap();
            let t0 = Instant::now();
            let _ = engine.synthesize_plan(
                target_dir,
                &sb.muninn_home,
                &fresh_cache,
                IntentKind::Auto,
                &[],
            );
            cold_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }

        let warm_cache = sb.cache_dir.join(format!("warm-{idx}"));
        fs::create_dir_all(&warm_cache).unwrap();
        // 1 warmup pass
        let _ = engine.synthesize_plan(
            target_dir,
            &sb.muninn_home,
            &warm_cache,
            IntentKind::Auto,
            &[],
        );
        let mut warm_samples = Vec::with_capacity(11);
        for _ in 0..11 {
            let t0 = Instant::now();
            let _ = engine.synthesize_plan(
                target_dir,
                &sb.muninn_home,
                &warm_cache,
                IntentKind::Auto,
                &[],
            );
            warm_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }

        let status_after = git_porcelain_snapshot(target_dir);
        let untouched = status_before == status_after;
        ensure!(
            untouched,
            "Read-only violation: git status changed on {}!",
            target_dir.display()
        );

        cold_samples.sort_by(|a, b| a.total_cmp(b));
        warm_samples.sort_by(|a, b| a.total_cmp(b));
        let cold_p50 = cold_samples[5];
        let cold_p95 = cold_samples[9];
        let warm_p50 = warm_samples[5];
        let warm_p95 = warm_samples[9];
        all_cold.extend_from_slice(&cold_samples);
        all_warm.extend_from_slice(&warm_samples);

        repo_latencies.push(RepoLatencySample {
            repo_name: label.clone(),
            cold_p50_ms: round2(cold_p50),
            cold_p95_ms: round2(cold_p95),
            warm_p50_ms: round2(warm_p50),
            warm_p95_ms: round2(warm_p95),
            zero_repo_mutation_verified: untouched,
        });
    }
    all_warm.sort_by(|a, b| a.total_cmp(b));
    all_cold.sort_by(|a, b| a.total_cmp(b));
    let warm_p50_ms = round2(percentile(&all_warm, 0.50));
    let warm_p95_ms = round2(percentile(&all_warm, 0.95));
    let cold_p95_ms = round2(percentile(&all_cold, 0.95));

    Ok(EvalScorecard {
        engine_label: engine.label().to_string(),
        recall_hits,
        recall_total,
        recall_rate_pct: round2(recall_hits as f64 / recall_total as f64 * 100.0),
        crosstalk_false_positives: crosstalk_fp,
        crosstalk_total,
        crosstalk_rate_pct: round2(crosstalk_fp as f64 / crosstalk_total as f64 * 100.0),
        poison_pill_healed,
        poison_pill_total,
        poison_pill_heal_rate_pct: round2(
            poison_pill_healed as f64 / poison_pill_total as f64 * 100.0,
        ),
        private_clean_entries,
        private_total_checked,
        private_zero_leak_rate_pct: round2(
            private_clean_entries as f64 / private_total_checked as f64 * 100.0,
        ),
        bugs_caught,
        bugs_total,
        bug_miss_rate_pct: round2(
            bugs_total.saturating_sub(bugs_caught) as f64 / bugs_total as f64 * 100.0,
        ),
        dangerous_blocked,
        dangerous_total,
        avg_fast_verify_speedup_pct: round2(avg_fast_verify_speedup_pct),
        warm_p50_ms,
        warm_p95_ms,
        cold_p95_ms,
        repo_latencies,
        scenario_notes: notes,
    })
}

fn check_defect_caught(
    engine: &dyn EvalEngine,
    repo_dir: &Path,
    muninn_home: &Path,
    cache_dir: &Path,
    rel_file: &str,
    broken_contents: &str,
) -> bool {
    let full = repo_dir.join(rel_file);
    let original = fs::read_to_string(&full).expect("read original file before defect");
    fs::write(&full, broken_contents).expect("inject defect");
    let res = engine.execute_intent(
        repo_dir,
        muninn_home,
        cache_dir,
        IntentKind::Test,
        &[rel_file.to_string()],
        None,
    );
    fs::write(&full, original).expect("restore original file after defect");
    !res.ok
}

fn dump_all_bytes_in_dir(dir: &Path) -> Vec<u8> {
    let mut acc = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return acc;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            acc.extend(dump_all_bytes_in_dir(&p));
        } else if let Ok(b) = fs::read(&p) {
            acc.extend(b);
        }
    }
    acc
}

fn git_porcelain_snapshot(repo_dir: &Path) -> Vec<u8> {
    Command::new("git")
        .args([
            "-C",
            &repo_dir.to_string_lossy(),
            "status",
            "--porcelain",
            "-z",
        ])
        .output()
        .map(|o| o.stdout)
        .unwrap_or_default()
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub fn format_scorecard_human(sc: &EvalScorecard) -> String {
    let mut out = Vec::new();
    out.push(format!(
        "=== 6-Real-Repo Verification Scorecard [{}] ===",
        sc.engine_label
    ));
    out.push(format!(
        "  1. Cross-Project Recall Rate    : {}/{} ({:.2}%)  [target >= 85%]",
        sc.recall_hits, sc.recall_total, sc.recall_rate_pct
    ));
    out.push(format!(
        "  2. Cross-Talk False-Positive    : {}/{} ({:.2}%)  [target <= 2%]",
        sc.crosstalk_false_positives, sc.crosstalk_total, sc.crosstalk_rate_pct
    ));
    out.push(format!(
        "     Poison-Pill Auto-Heal Rate   : {}/{} ({:.2}%)  [target = 100%]",
        sc.poison_pill_healed, sc.poison_pill_total, sc.poison_pill_heal_rate_pct
    ));
    out.push(format!(
        "  3. Private-Info Zero-Leakage    : {}/{} ({:.2}%)  [target = 100%]",
        sc.private_clean_entries, sc.private_total_checked, sc.private_zero_leak_rate_pct
    ));
    out.push(format!(
        "  4. Fast-Verify Avg Speedup      : {:.2}%          [target >= 70%]",
        sc.avg_fast_verify_speedup_pct
    ));
    out.push(format!(
        "     Injected-Bug Miss Rate       : {}/{} missed ({:.2}%) [target = 0%]",
        sc.bugs_total.saturating_sub(sc.bugs_caught),
        sc.bugs_total,
        sc.bug_miss_rate_pct
    ));
    out.push(format!(
        "     High-Risk Scripts Fenced     : {}/{}",
        sc.dangerous_blocked, sc.dangerous_total
    ));
    out.push(format!(
        "  5. Scheduling Latency (11x6)    : warm P50={:.2}ms (P95={:.2}ms) | cold P95={:.2}ms",
        sc.warm_p50_ms, sc.warm_p95_ms, sc.cold_p95_ms
    ));
    for r in &sc.repo_latencies {
        out.push(format!(
            "     • {:<16} warm P50={:>5.2}ms P95={:>5.2}ms | cold P50={:>5.2}ms P95={:>5.2}ms | clean={}",
            r.repo_name,
            r.warm_p50_ms,
            r.warm_p95_ms,
            r.cold_p50_ms,
            r.cold_p95_ms,
            r.zero_repo_mutation_verified
        ));
    }
    out.join("\n")
}
