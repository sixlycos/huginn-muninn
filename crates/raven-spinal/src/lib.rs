#![forbid(unsafe_code)]

pub mod ast_engine;
pub mod db;
pub mod implicit_collector;
pub mod panel_bridge;
pub mod seed_rules;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::ast_engine::{evaluate_spinal_rules, parse_and_mask};
    use crate::db::{CorticalCard, SpinalDb};
    use crate::implicit_collector::{
        compile_recurring_episodes, observe_disk_file_for_human_override, record_ai_edit,
    };

    #[test]
    fn ast_comment_masking_ignores_comments_and_catches_real_violations() {
        let db = SpinalDb::open_in_memory().unwrap();
        let rules = db.list_active_rules().unwrap();

        // 1. Mentioning `os.killpg(...)` inside a Python comment MUST produce 0 false-positive hits!
        let safe_py = "# Note: never call os.killpg(pid, 9) on Windows!\ndef clean():\n    return True\n";
        let a1 = parse_and_mask(Path::new("worker.py"), safe_py);
        assert!(a1.syntax_ok);
        let hits1 = evaluate_spinal_rules("worker.py", safe_py, &a1, &rules, None);
        assert!(hits1.is_empty(), "comments must never trigger spinal rules");

        // 2. Real unguarded `os.killpg(pid, 9)` in executable Python code MUST trigger on exact line!
        let bad_py = "import os\ndef clean(pid):\n    os.killpg(pid, 9)\n";
        let a2 = parse_and_mask(Path::new("worker.py"), bad_py);
        let hits2 = evaluate_spinal_rules("worker.py", bad_py, &a2, &rules, None);
        assert_eq!(hits2.len(), 1);
        assert_eq!(hits2[0].rule_id, "win-no-posix-lock-or-killpg");
        assert_eq!(hits2[0].line, 3);
    }

    #[test]
    fn webhook_companion_guard_catches_unverified_db_mutation_and_clears_when_verified() {
        let db = SpinalDb::open_in_memory().unwrap();
        let rules = db.list_active_rules().unwrap();

        let unsafe_wh = r#"
export async function POST(req: Request) {
    const body = await req.json();
    await db.update(subscriptions).set({ active: true });
    return new Response("ok");
}
"#;
        let a_bad = parse_and_mask(Path::new("src/app/api/stripe/webhook/route.ts"), unsafe_wh);
        let h_bad = evaluate_spinal_rules(
            "src/app/api/stripe/webhook/route.ts",
            unsafe_wh,
            &a_bad,
            &rules,
            None,
        );
        assert!(h_bad.iter().any(|h| h.rule_id == "webhook-mutation-requires-sig-verify"));

        let safe_wh = r#"
export async function POST(req: Request) {
    const event = stripe.webhooks.constructEvent(rawBody, sig, secret);
    await db.update(subscriptions).set({ active: true });
    return new Response("ok");
}
"#;
        let a_good = parse_and_mask(Path::new("src/app/api/stripe/webhook/route.ts"), safe_wh);
        let h_good = evaluate_spinal_rules(
            "src/app/api/stripe/webhook/route.ts",
            safe_wh,
            &a_good,
            &rules,
            None,
        );
        assert!(!h_good.iter().any(|h| h.rule_id == "webhook-mutation-requires-sig-verify"));
    }

    #[test]
    fn reverse_entropy_human_override_compiles_into_spinal_rule_and_retires_prompt_card() {
        let mut db = SpinalDb::open_in_memory().unwrap();

        // Seed an observation-stage prose card into cortical_memories
        db.upsert_cortical_card(&CorticalCard {
            card_id: "demo/legacy-json-loader".to_string(),
            project: "demo".to_string(),
            group_kind: "教训".to_string(),
            bound_path_prefix: "src/".to_string(),
            bound_symbol: String::new(),
            keywords: "unsafeLoadJson".to_string(),
            title: "禁止使用 unsafeLoadJson".to_string(),
            body: "不要调用 legacyClient.unsafeLoadJson(raw)，请改用 safeParseSchema(raw)".to_string(),
            retired_from_prompt: false,
            retired_reason: String::new(),
            updated_at: 100,
        })
        .unwrap();

        assert_eq!(
            db.query_active_cortical("unsafeLoadJson", Some("demo"), 5)
                .unwrap()
                .len(),
            1
        );

        // Occurrence #1: AI writes `legacyClient.unsafeLoadJson(payload)`, human overrides to `safeParseSchema(payload)`
        let ai_v1 = "export function loadA(p: string) {\n  return legacyClient.unsafeLoadJson(p);\n}\n";
        let hu_v1 = "export function loadA(p: string) {\n  return safeParseSchema(p);\n}\n";
        record_ai_edit(&db, "/workspace/demo", "src/a.ts", "s1", "antigravity", ai_v1).unwrap();
        let fp1 = observe_disk_file_for_human_override(&db, "/workspace/demo", "src/a.ts", hu_v1, 0).unwrap();
        assert!(fp1.is_some());

        // Occurrence #2: AI repeats the mistake in another file, human fixes it again
        let ai_v2 = "export function loadB(x: string) {\n  return legacyClient.unsafeLoadJson(x);\n}\n";
        let hu_v2 = "export function loadB(x: string) {\n  return safeParseSchema(x);\n}\n";
        record_ai_edit(&db, "/workspace/demo", "src/b.ts", "s2", "claude", ai_v2).unwrap();
        let fp2 = observe_disk_file_for_human_override(&db, "/workspace/demo", "src/b.ts", hu_v2, 0).unwrap();
        assert_eq!(fp1, fp2);

        // Metabolic compilation: automatically synthesizes AST-masked SpinalRule AND retires the prose card!
        let newly_compiled = compile_recurring_episodes(&mut db, 2).unwrap();
        assert_eq!(newly_compiled.len(), 1);

        // 1. Prose card is now RETIRED from prompt context (0 prompt tokens!)
        assert_eq!(
            db.query_active_cortical("unsafeLoadJson", Some("demo"), 5)
                .unwrap()
                .len(),
            0
        );

        // 2. And the new SpinalRule catches a 3rd mistake in <0.5ms inline!
        let rules = db.list_active_rules().unwrap();
        let a3 = parse_and_mask(Path::new("src/c.ts"), ai_v2);
        let hits3 = evaluate_spinal_rules("src/c.ts", ai_v2, &a3, &rules, Some("demo"));
        assert!(hits3.iter().any(|h| h.rule_id == newly_compiled[0].rule_id));
    }
}
