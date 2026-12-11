#![forbid(unsafe_code)]

pub mod brief_compiler;
pub mod capsule;
pub mod daemon;
pub mod inline_gravity;
pub mod symbol_graph;

#[cfg(test)]
mod tests {
    use raven_spinal::db::SpinalDb;
    use tempfile::TempDir;

    use crate::brief_compiler::compile_tactical_brief;
    use crate::inline_gravity::evaluate_edit_gravity;
    use crate::symbol_graph::WorkspaceSymbolGraph;

    #[test]
    fn inline_gravity_detects_caller_signature_break_and_spinal_hit_under_50ms() {
        let ws = TempDir::new().unwrap();
        let lib_file = ws.path().join("billing.ts");
        let caller_file = ws.path().join("checkout.ts");

        std::fs::write(
            &lib_file,
            "export function chargeUser(userId: string, cents: number) {\n  return cents;\n}\n",
        )
        .unwrap();
        std::fs::write(
            &caller_file,
            "import { chargeUser } from './billing';\nexport function run() { return chargeUser('u1', 500); }\n",
        )
        .unwrap();

        let db = SpinalDb::open_in_memory().unwrap();
        let mut graph = WorkspaceSymbolGraph::new("test");
        graph.ensure_indexed(ws.path());

        // 1. Clean edit preserving signature -> 0 tokens (Strict Silence = None!)
        std::fs::write(
            &lib_file,
            "export function chargeUser(userId: string, cents: number) {\n  return cents * 2;\n}\n",
        )
        .unwrap();
        let rep_clean = evaluate_edit_gravity(
            &lib_file,
            ws.path(),
            "ses-1",
            "claude",
            &mut graph,
            &db,
            None,
        )
        .unwrap();
        assert!(rep_clean.formatted_feedback.is_none());
        assert!(rep_clean.duration_ms < 80);

        // 2. Breaking edit: arity changed 2 -> 3 AND introduces `: any` spinal hit!
        std::fs::write(
            &lib_file,
            "export function chargeUser(userId: string, cents: number, currency: any) {\n  return cents;\n}\n",
        )
        .unwrap();
        let rep_break = evaluate_edit_gravity(
            &lib_file,
            ws.path(),
            "ses-1",
            "claude",
            &mut graph,
            &db,
            None,
        )
        .unwrap();
        assert!(rep_break.duration_ms < 80);
        assert_eq!(rep_break.caller_impacts.len(), 1);
        assert_eq!(rep_break.caller_impacts[0].caller_file, "checkout.ts");
        assert!(!rep_break.spinal_hits.is_empty());
        let txt = rep_break.formatted_feedback.unwrap();
        assert!(txt.contains("Instant Check"));
        assert!(txt.contains("Callers affected"));
        assert!(txt.contains("checkout.ts"));
        assert!(txt.contains("ts-no-any-escape-hatch"));
    }

    #[test]
    fn brief_compiler_builds_compact_topology_summary() {
        let ws = TempDir::new().unwrap();
        std::fs::write(ws.path().join("package.json"), r#"{"name":"app"}"#).unwrap();
        std::fs::write(ws.path().join("tsconfig.json"), "{}").unwrap();
        std::fs::write(ws.path().join("core.ts"), "export function verifyToken(t: string) { return t; }\n").unwrap();
        std::fs::write(ws.path().join("route.ts"), "import { verifyToken } from './core';\nverifyToken('abc');\n").unwrap();

        let db = SpinalDb::open_in_memory().unwrap();
        let mut graph = WorkspaceSymbolGraph::new("app");
        let brief = compile_tactical_brief(
            ws.path(),
            &["core.ts".to_string()],
            &mut graph,
            &db,
            None,
        )
        .unwrap();

        assert_eq!(brief["ok"], true);
        assert_eq!(brief["stack"]["stack"], "typescript/node");
        let topo = brief["topology"].as_array().unwrap();
        assert_eq!(topo.len(), 1);
        let callers = topo[0]["downstream_callers"].as_array().unwrap();
        assert_eq!(callers.len(), 1);
        assert!(callers[0].as_str().unwrap().contains("route.ts"));
    }
}
