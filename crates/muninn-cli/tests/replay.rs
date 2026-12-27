use serde_json::{json, Value};
use std::fs;
use std::process::{Command, Output};

const EXE: &str = env!("CARGO_BIN_EXE_muninn");
const EXAMPLES: &str = include_str!("../../../examples/replay.json");

fn run(pack: &str, args: &[&str]) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("untouched");
    fs::write(tmp.path().join("input.json"), pack).unwrap();
    let out = Command::new(EXE)
        .current_dir(tmp.path())
        .env("MUNINN_TEST_HOME", tmp.path())
        .env("MUNINN_HOME", &state)
        .env("MUNINN_CODEX", "off")
        .args(["replay", "input.json"])
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!state.exists());
    out
}

fn report(pack: &str, args: &[&str]) -> Value {
    let out = run(pack, args);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn paired_examples_check_exact_targets_quiet_controls_and_repeat_suppression() {
    let r = report(EXAMPLES, &[EXE]);
    assert_eq!(r["candidate_blake3"], r["baseline_blake3"]);
    let group = &r["groups"]["simulated"];
    assert_eq!(group["differences"]["cases"], 0);
    for arm in ["candidate", "baseline"] {
        let score = &group[arm];
        assert_eq!(score["hits"], 3);
        assert_eq!(score["expected_quiet"], 21);
        assert_eq!(score["unexpected_hints"], 0);
        assert_eq!(score["events"], 24);
        assert_eq!(r["cases"][0]["steps"][2][arm]["target"], json!([1, 1]));
    }
    for private in [
        "clock.js",
        "node --test",
        "verification gap",
        "function read",
    ] {
        assert!(!r.to_string().contains(private));
    }
}

#[test]
fn labels_distinguish_wrong_locations_misses_and_unlabelled_gaps() {
    let mut p: Value = serde_json::from_str(EXAMPLES).unwrap();
    p["cases"].as_array_mut().unwrap().truncate(1);
    let ev = &mut p["cases"][0]["events"];
    ev[1]["expect"] = json!("hint");
    ev[2]["expect"]["gap"]["file"] = json!("clock.test.js");
    let mut copy = p["cases"][0].clone();
    copy["id"] = json!(7);
    copy["source"] = json!("reconstructed");
    copy["events"][2].as_object_mut().unwrap().remove("expect");
    copy["events"]
        .as_array_mut()
        .unwrap()
        .insert(1, json!({"kind":"missing","count":9}));
    p["cases"].as_array_mut().unwrap().push(copy);
    let r = report(&p.to_string(), &[]);
    let score = &r["groups"]["simulated"]["candidate"];
    assert_eq!(score["wrong_target"], 1);
    assert_eq!(score["misses"], 1);
    let g = &r["groups"]["reconstructed"];
    assert_eq!(g["missing_events"], 9);
    assert_eq!(g["partial_cases"], 1);
    assert_eq!(g["candidate"]["events"], 4);
    assert_eq!(g["candidate"]["hints"], 1);
    assert_eq!(g["candidate"]["wrong_target"], 0);
    assert!(g.get("baseline").is_none());
    assert_eq!(r["cases"][1]["steps"][2]["event"], 4);
}

#[test]
fn neither_shell_nor_replacement_runs() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("should-never-exist");
    let cmd = format!("echo executed > \"{}\"", marker.display());
    let p = json!({"version":1,"cases":[{"id":1,"source":"recorded",
        "base":{"package.json":json!({"scripts":{"test":cmd}}).to_string(),"package-lock.json":"{}"},
        "events":[{"kind":"shell","command":cmd},{"kind":"shell","command":"npm test"},{"kind":"stop"}]}]});
    let r = report(&p.to_string(), &[EXE, EXE]);
    assert_eq!(r["groups"]["recorded"]["candidate"]["rewrites"], 1);
    assert!(!marker.exists());
    assert!(!r.to_string().contains("should-never-exist"));
}

#[test]
fn reject_unsafe_incomplete_or_ambiguous_packs() {
    let p = json!({"version":1,"cases":[{"id":1,"source":"recorded","base":{"a":"x\nx\n"},"events":[{"kind":"stop"}]}]});
    for bad in [
        "../outside",
        "/abs",
        "a/.git/config",
        ".env",
        "A",
        "con.txt",
        "foo\\bar",
    ] {
        let mut x = p.clone();
        x["cases"][0]["base"][bad] = json!("unreported_value");
        let out = run(&x.to_string(), &[]);
        assert_eq!(out.status.code(), Some(2));
        assert!(!format!("{out:?}").contains("unreported_value"));
    }
    for bad in [
        json!({"kind":"edit","patch":"*** Begin Patch\n*** Update File: a\n@@\n-x\n+y\n*** End Patch"}),
        json!({"kind":"edit","patch":"*** Begin Patch\n*** Add File: ../x\n+y\n*** End Patch"}),
        json!({"kind":"shell","command":"pwd","expect":{"gap":{"file":"a","line":3}}}),
        json!({"kind":"stop","exec":"echo"}),
        json!({"kind":"missing","count":1}),
        json!({"kind":"run","program":"git"}),
    ] {
        let mut x = p.clone();
        x["cases"][0]["events"].as_array_mut().unwrap().push(bad);
        assert_eq!(run(&x.to_string(), &[]).status.code(), Some(2));
    }
    assert_eq!(run(&p.to_string(), &["relative"]).status.code(), Some(2));
    assert_eq!(
        run(&p.to_string().replace("\"a\":", "\"a\":\"\",\"a\":"), &[])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn timing_controls_score_the_first_actionable_check_and_all_quiet_steps() {
    let r = report(include_str!("../../../examples/replay-timing.json"), &[]);
    let group = &r["groups"]["simulated"]["candidate"];
    assert_eq!(group["events"], 49);
    assert_eq!(group["expected_quiet"], 43);
    assert_eq!(group["hits"], 6);
    for case in r["cases"].as_array().unwrap() {
        for step in case["steps"].as_array().unwrap() {
            let sample = &step["candidate"];
            assert_eq!(sample["matched"], true, "case {} step {step}", case["id"]);
            assert_eq!(sample["action"], "unchanged");
        }
    }
}

#[test]
fn cross_file_gaps_need_both_endpoints_at_the_expected_step() {
    let pack = include_str!("../../../examples/replay-links.json");
    let r = report(pack, &[]);
    let score = &r["groups"]["simulated"]["candidate"];
    assert_eq!(score["hits"], 5);
    assert_eq!(score["expected_quiet"], 59);
    assert_eq!(score["unexpected_hints"], 0);
    for c in r["cases"].as_array().unwrap() {
        for e in c["steps"].as_array().unwrap() {
            assert_eq!(e["candidate"]["matched"], true, "{c}");
            assert_eq!(e["candidate"]["action"], "unchanged");
        }
    }
    let mut p: Value = serde_json::from_str(pack).unwrap();
    p["cases"].as_array_mut().unwrap().truncate(1);
    p["cases"][0]["events"][2]["expect"]["gap"]["peer"]["file"] = json!("panel.js");
    assert_eq!(run(&p.to_string(), &[]).status.code(), Some(2));
}

#[test]
fn transformations_need_the_right_sites_and_timing_without_extra_hints() {
    let r = report(include_str!("../../../examples/replay-transfers.json"), &[]);
    let score = &r["groups"]["simulated"]["candidate"];
    assert_eq!(score["hits"], 10);
    assert_eq!(score["expected_quiet"], 86);
    assert_eq!(score["unexpected_hints"], 0);
    for c in r["cases"].as_array().unwrap() {
        for e in c["steps"].as_array().unwrap() {
            assert_eq!(e["candidate"]["matched"], true, "{c}");
            assert_eq!(e["candidate"]["action"], "unchanged");
        }
    }
}

#[test]
fn discovery_requires_a_located_defect_and_a_quiet_repair() {
    let pack = include_str!("../../../examples/replay-discovery.json");
    let r = report(pack, &[]);
    let score = &r["groups"]["simulated"]["candidate"];
    assert_eq!(
        score["pairs"],
        json!({"total":12,"passed":12,"defect_passed":12,"repair_passed":12}),
        "{score}"
    );
    assert_eq!(score["expected_quiet"], 116);
    assert_eq!(score["unexpected_hints"], 0);
    for c in r["cases"].as_array().unwrap() {
        for s in c["steps"].as_array().unwrap() {
            assert_eq!(s["candidate"]["matched"], true, "{c}");
            assert_eq!(s["candidate"]["action"], "unchanged");
        }
    }
    let mut p: Value = serde_json::from_str(pack).unwrap();
    p["cases"].as_array_mut().unwrap().truncate(2);
    // A wrong location fails the pair even though the repair stayed quiet.
    p["cases"][0]["events"][2]["expect"]["gap"]["line"] = json!(2);
    let r = report(&p.to_string(), &[EXE]);
    for arm in ["candidate", "baseline"] {
        let pairs = &r["groups"]["simulated"][arm]["pairs"];
        assert_eq!(pairs["passed"], 0);
        assert_eq!(pairs["repair_passed"], 1);
    }
    // A different edit that still leaves the problem also fails.
    let patch = p["cases"][0]["events"][0]["patch"]
        .as_str()
        .unwrap()
        .replace("+  if(x > 12)", "+   if(x > 12)");
    p["cases"][0]["events"][2]["expect"]["gap"]["line"] = json!(3);
    p["cases"][1]["events"][0]["patch"] = json!(patch);
    let r = report(&p.to_string(), &[]);
    assert_eq!(
        r["groups"]["simulated"]["candidate"]["pairs"],
        json!({"total":1,"passed":0,"defect_passed":1,"repair_passed":0})
    );
}

#[test]
fn reject_unmatched_repair_conditions_before_launching_a_hook() {
    let mut p: Value =
        serde_json::from_str(include_str!("../../../examples/replay-discovery.json")).unwrap();
    p["cases"].as_array_mut().unwrap().truncate(2);
    for (ptr, value) in [
        ("/cases/1/repair_of", json!(99)),
        ("/cases/1/repair_of", json!(2)),
        (
            "/cases/1/events/0/patch",
            p["cases"][0]["events"][0]["patch"].clone(),
        ),
        ("/cases/1/events/2/command", json!("git status")),
        ("/cases/1/events/2/expect", json!("hint")),
        ("/cases/1/base/size.js", json!("unrelated\n")),
        ("/cases/1/source", json!("recorded")),
        ("/cases/0/events/2/expect", json!("quiet")),
    ] {
        let mut data = p.clone();
        *data.pointer_mut(ptr).unwrap() = value;
        assert_eq!(run(&data.to_string(), &[]).status.code(), Some(2), "{ptr}");
    }
}

#[test]
fn two_different_source_comparisons_share_one_turn_notice() {
    let p: Value =
        serde_json::from_str(include_str!("../../../examples/replay-discovery.json")).unwrap();
    let mut c = p["cases"][0].clone();
    let peer = &p["cases"][2];
    let name = "data/[key]/units.ts";
    c["base"][name] = peer["base"][name].clone();
    c["events"][3] = peer["events"][0].clone();
    let events = c["events"].as_array_mut().unwrap();
    events.push(json!({"kind":"shell","command":"git diff --check HEAD","expect":"quiet"}));
    let r = report(&json!({"version":1,"cases":[c]}).to_string(), &[]);
    let score = &r["groups"]["simulated"]["candidate"];
    assert_eq!(score["hits"], 1, "{r}");
    assert_eq!(score["unexpected_hints"], 0);
}
