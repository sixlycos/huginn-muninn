use muninn_polyglot::causal::{format_causal_slice_human, CausalWorkspaceGraph};
use std::fs;

#[test]
fn slices_prefer_the_boundary_test_and_find_copy_without_an_import() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("sources.py"),"def matched(current, previous):\n    return min(current['views'],previous['views']) >= 20\n").unwrap();
    fs::write(root.join("test_sources.py"),"import sources\ndef test_noise():\n    print(sources.a)\n    print(sources.b)\n\ndef test_matching():\n    cases = [19,20,21]\n    assert sources.matched({'views':20},{'views':20})\n").unwrap();
    fs::write(root.join("report.py"),"def render(data):\n    m=data['matched']\n    return f\"仅纳入两期至少 20 次浏览，合计 {m['views']}\"\n").unwrap();
    fs::write(root.join("banner.py"), "line='Limited offer: 20 cats'\n").unwrap();
    fs::write(
        root.join("other.py"),
        "def matched(value):\n    return value > 20\n",
    )
    .unwrap();
    let graph = CausalWorkspaceGraph::build(root);
    let show = |n| {
        format_causal_slice_human(&graph.build_slice(
            root,
            Some("sources.py::matched"),
            &[],
            n,
            &[],
            &[],
        ))
    };
    let out = show(1400);
    assert!(
        out.contains("cases = [19,20,21]") && out.contains("仅纳入两期至少 20"),
        "{out}"
    );
    assert!(
        out.contains("report.py:3") && out.contains("possible"),
        "{out}"
    );
    assert!(!out.contains("banner.py") && !out.contains("other.py"));
    let short = show(280);
    assert!(
        short.contains("report.py:3") && short.contains("possible"),
        "{short}"
    );
    assert!(!short.contains("仅纳入两期至少 20"), "{short}");
}
