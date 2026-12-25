#![forbid(unsafe_code)]

pub mod autosense;
pub mod causal;
pub mod fingerprint;
pub mod flow;
pub mod graph;
pub mod index_cache;
pub mod languages;
pub mod observation;
pub mod resolver;
pub mod transition;

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use crate::autosense::scan_workspace_topology;
    use crate::graph::PolyglotGraph;

    #[test]
    fn polyglot_monorepo_autosenses_subprojects_and_achieves_zero_false_positive_imports() {
        let ws = TempDir::new().unwrap();
        let root = ws.path();

        // 1. Web sub-project (`apps/web`) with tsconfig `@/*` path alias + Vue SFC + unrelated same-name `validate()`
        let web = root.join("apps/web");
        std::fs::create_dir_all(web.join("src/lib")).unwrap();
        std::fs::create_dir_all(web.join("src/components")).unwrap();
        std::fs::write(
            web.join("package.json"),
            r#"{"name":"web","scripts":{"typecheck":"tsc --noEmit","dev":"next dev"}}"#,
        )
        .unwrap();
        std::fs::write(
            web.join("tsconfig.json"),
            r#"{
              // JSONC comment in tsconfig!
              "compilerOptions": {
                "baseUrl": ".",
                "paths": { "@/*": ["./src/*"] }
              }
            }"#,
        )
        .unwrap();
        std::fs::write(
            web.join("src/lib/auth.ts"),
            "export function validate(token: string, strict = false) { return Boolean(token); }\n",
        )
        .unwrap();
        std::fs::write(
            web.join("src/lib/coupon.ts"),
            "export function validate(code: string) { return code.length > 3; }\n",
        )
        .unwrap();
        // Vue SFC importing `validate` from `@/lib/auth` (on line 5!)
        std::fs::write(
            web.join("src/components/PayForm.vue"),
            "<template><div>Pay</div></template>\n<script setup lang=\"ts\">\nimport { validate } from '@/lib/auth';\nexport function submit() {\n  return validate('tok_123');\n}\n</script>\n",
        )
        .unwrap();
        // Another TS file importing `validate` from `@/lib/coupon` (MUST NOT false-positive when auth.ts changes!)
        std::fs::write(
            web.join("src/components/Cart.ts"),
            "import { validate } from '@/lib/coupon';\nexport function apply() { return validate('SAVE10'); }\n",
        )
        .unwrap();

        // 2. Python sub-project (`services/worker`) + extended Swift file (`ios/App.swift`)
        let py = root.join("services/worker");
        std::fs::create_dir_all(py.join("pkg")).unwrap();
        std::fs::write(py.join("pyproject.toml"), "[project]\nname = 'worker'\n").unwrap();
        std::fs::write(
            py.join("pkg/calc.py"),
            "def compute_tax(amount, rate):\n    return amount * rate\n",
        )
        .unwrap();
        std::fs::write(
            py.join("pkg/job.py"),
            "from .calc import compute_tax\nres = compute_tax(100, 0.1)\n",
        )
        .unwrap();

        std::fs::create_dir_all(root.join("ios")).unwrap();
        std::fs::write(root.join("ios/App.swift"), "struct App {}\n").unwrap();

        // Verify Auto-Sensing discovers both sub-projects + built-in + extended languages
        let scan = scan_workspace_topology(root);
        assert!(scan
            .zones
            .iter()
            .any(|z| z.rel_root == "apps/web" && z.ecosystem == "node/ts"));
        assert!(scan
            .zones
            .iter()
            .any(|z| z.rel_root == "services/worker" && z.ecosystem == "python"));
        assert!(scan.extended_languages_found.contains(&"swift".to_string()));

        // Verify 0% false-positive import graph:
        let mut graph = PolyglotGraph::new(root);
        graph.ensure_indexed(root);

        // Now break `apps/web/src/lib/auth.ts::validate` to require 3 mandatory arguments!
        let new_auth = "export function validate(token: string, tenantId: string, nonce: string) { return true; }\n";
        std::fs::write(web.join("src/lib/auth.ts"), new_auth).unwrap();
        let breaks =
            graph.update_file_and_check_callers(root, "apps/web/src/lib/auth.ts", new_auth, None);

        // MUST catch `PayForm.vue` at exact line 5, and MUST NOT false-positive on `Cart.ts`!
        assert_eq!(breaks.len(), 1);
        assert_eq!(breaks[0].caller_file, "apps/web/src/components/PayForm.vue");
        assert_eq!(breaks[0].caller_line, 5);

        // Verify Python relative import break detection too!
        let new_py = "def compute_tax(amount, rate, region):\n    return amount * rate\n";
        std::fs::write(py.join("pkg/calc.py"), new_py).unwrap();
        let py_breaks =
            graph.update_file_and_check_callers(root, "services/worker/pkg/calc.py", new_py, None);
        assert_eq!(py_breaks.len(), 1);
        assert_eq!(py_breaks[0].caller_file, "services/worker/pkg/job.py");
        assert_eq!(py_breaks[0].caller_line, 2);
    }
}
