use muninn_polyglot::causal::CausalWorkspaceGraph;
use std::fs;
use tempfile::tempdir;

#[test]
fn disk_graph_roundtrips_free_functions_and_methods() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("price.js"),
        "export function price() {return 1;}\nexport class Item { price() {return 2;} }",
    )
    .unwrap();
    let graph = CausalWorkspaceGraph::build(root);
    assert!(!graph.files["price.js"].symbols.is_empty());
    let encoded = postcard::to_stdvec(&graph).unwrap();
    let decoded: CausalWorkspaceGraph =
        postcard::from_bytes(&encoded).expect("the persisted graph must be readable");
    assert_eq!(graph.symbol_count(), decoded.symbol_count());
    assert_eq!(
        graph.files["price.js"].blake3_hex,
        decoded.files["price.js"].blake3_hex
    );
}

#[test]
fn snapshot_reconciles_same_length_edits_renames_and_a_removed_dependency() {
    use std::fs::{File, FileTimes};
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join(".git");
    let consumer = root.join("a.test.mjs");
    for name in ["one", "two"] {
        fs::write(
            root.join(format!("{name}.mjs")),
            "export const f = () => 1;",
        )
        .unwrap();
    }
    fs::write(&consumer, "import { f } from './one.mjs'; f(1);").unwrap();
    let mtime = fs::metadata(&consumer).unwrap().modified().unwrap();
    let mut g = CausalWorkspaceGraph::load_or_refresh(root, Some(&cache));
    assert_eq!(g.refresh_incremental(root), 0);
    fs::write(&consumer, "import { f } from './two.mjs'; f(1);").unwrap();
    File::options()
        .write(true)
        .open(&consumer)
        .unwrap()
        .set_times(FileTimes::new().set_modified(mtime))
        .unwrap();
    let g = CausalWorkspaceGraph::load_or_refresh(root, Some(&cache));
    assert!(g.reverse_importers["two.mjs"].contains("a.test.mjs"));
    assert!(!g.reverse_importers.contains_key("one.mjs"));
    fs::rename(root.join("two.mjs"), root.join("new.mjs")).unwrap();
    let mut g = CausalWorkspaceGraph::load_snapshot(root, Some(&cache));
    assert!(g
        .transitive_affected_files(&["two.mjs".into()])
        .contains("a.test.mjs"));
    assert!(g.refresh_incremental(root) > 0);
    assert!(!g.files.contains_key("two.mjs") && g.files.contains_key("new.mjs"));
    assert!(!g.reverse_importers.contains_key("two.mjs"));
    fs::remove_file(root.join("new.mjs")).unwrap();
    assert!(g.refresh_incremental(root) > 0);
    assert!(!g.files.contains_key("new.mjs"));
}

#[test]
fn cached_caller_filter_is_equivalent_to_full_scan() {
    use muninn_polyglot::graph::EditCallerGraph;
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let target = "api.ts";
    let old = "export function fee(x: number) { return x; }";
    let new = "export function fee(x: number, y: number) { return x+y; }";
    fs::write(root.join(target), new).unwrap();
    fs::write(
        root.join("a.ts"),
        "import /* setup */ { fee as price } from './api'; price(3);",
    )
    .unwrap();
    fs::write(
        root.join("b.ts"),
        "import * as api from './api'; api.fee(2);",
    )
    .unwrap();
    fs::write(
        root.join("c.ts"),
        "export function fee() { return 'unrelated'; }",
    )
    .unwrap();
    let graph = CausalWorkspaceGraph::build(root);
    let full = EditCallerGraph::new(root, [target]).check(root, target, new, Some(old));
    let cached =
        EditCallerGraph::from_snapshot(root, &graph, [target]).check(root, target, new, Some(old));
    assert!(!full.is_empty());
    assert_eq!(
        serde_json::to_value(full).unwrap(),
        serde_json::to_value(cached).unwrap()
    );
}
