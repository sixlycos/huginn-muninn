#![forbid(unsafe_code)]
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn git(root: &Path, args: &[&str]) {
    assert!(Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=tests@example.invalid"
        ])
        .args(args)
        .status()
        .unwrap()
        .success());
}
fn write(root: &Path, rel: &str, body: &str) {
    let file = root.join(rel);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, body).unwrap();
}
fn snapshot(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "baseline"]);
}
fn verify(root: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_muninn"))
        .current_dir(root)
        .env("MUNINN_LEARN", "off")
        .env("MUNINN_HOME", root.join(".git/test-home"))
        .args(["verify", "--json"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn detects_new_placeholder_and_key_differences_only_until_peers_catch_up() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    let a = "src/messages/en/common.json";
    let b = "src/messages/zh-Hant/common.json";
    let c = "src/messages/ja/common.json";
    write(
        r,
        a,
        r#"{"cart":{"pay":"Pay {amount}","label":"Pay now","extra":"old"}}"#,
    );
    write(r, b, r#"{"cart":{"pay":"支付 {amount}","label":"付費"}}"#);
    write(r, c, r#"{"cart":{"pay":"{price}","label":"お支払い"}}"#);
    snapshot(r);
    write(
        r,
        a,
        r#"{"cart":{"pay":"Pay {total}","label":"Changed text","extra":"old"}}"#,
    );
    git(r, &["add", a]);
    let x = verify(r, &["--fast"]);
    assert_eq!(x["status"], "preflight_only");
    assert_eq!(
        x["locale_reviews"],
        json!([{"file":a,"field":"/cart/pay","kind":"placeholders","peers":[b]}])
    );
    assert_eq!(x["executed_runs"], 0);
    assert!(!x.to_string().contains("Changed text"));
    assert_eq!(verify(r, &["--fast", b])["locale_reviews"], Value::Null);
    write(r, b, r#"{"cart":{"pay":"支付 {total}","label":"付費"}}"#);
    assert_eq!(verify(r, &[] as &[&str])["locale_reviews"], Value::Null);
    write(
        r,
        a,
        r#"{"cart":{"pay":"{total}","tip":"tip","extra":"old"}}"#,
    );
    let y = verify(r, &[a]);
    assert_eq!(y["status"], "not_applicable");
    assert_eq!(y["locale_reviews"].as_array().unwrap().len(), 2);
    assert_eq!(y["locale_reviews"][0]["kind"], "removed_key");
    assert_eq!(y["locale_reviews"][1]["kind"], "added_key");
    assert_eq!(y["contract_findings"], json!([]));
}

#[test]
fn localized_timestamps_ignore_ordinary_text_offsets_and_existing_exceptions() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    let page = |lang: &str, when: &str| {
        format!(r#"<html lang="{lang}"><div data-opens="{when}">30 days</div></html>"#)
    };
    let en = "public/event.html";
    let fr = "public/fr/event.html";
    let ja = "public/ja/event.html";
    write(r, en, &page("en", "2027-02-01T10:00:00Z"));
    write(r, fr, &page("fr", "2027-02-01T11:00:00+01:00"));
    write(r, ja, &page("ja", "2027-02-03T10:00:00Z"));
    write(
        r,
        "public/de/other.html",
        &page("de", "2027-02-01T10:00:00Z"),
    );
    snapshot(r);
    write(r, en, &page("en", "2027-02-02T10:00:00Z"));
    let x = verify(r, &[en]);
    assert_eq!(
        x["locale_reviews"],
        json!([{"file":en,"field":"data-opens","kind":"timestamp","peers":[fr]}])
    );
    assert_eq!(x["status"], "not_applicable");
    write(r, fr, &page("fr", "2027-02-02T11:00:00+01:00"));
    assert_eq!(verify(r, &["--fast"])["locale_reviews"], Value::Null);
    write(r, fr, &page("fr", "2027-02-01T11:00:00+01:00"));
    write(
        r,
        en,
        &page("en", "2027-02-01T10:00:00Z").replace("30 days", "31 days"),
    );
    assert_eq!(verify(r, &["--fast"])["locale_reviews"], Value::Null);
}

#[test]
fn ignore_type_changes_and_merge_identical_peer_reminders() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    for lang in ["en", "fr", "de"] {
        write(
            r,
            &format!("locales/{lang}/shared.json"),
            r#"{"label":"Title","n":1,"s":"label","tip":"Pay {price}"}"#,
        );
    }
    snapshot(r);
    for lang in ["en", "fr"] {
        write(
            r,
            &format!("locales/{lang}/shared.json"),
            r#"{"label":"Title","n":"one","s":42,"tip":"Pay {amount}"}"#,
        );
    }
    let j = verify(r, &["--fast"]);
    let reviews = j["locale_reviews"].as_array().unwrap();
    assert_eq!(reviews.len(), 1, "{reviews:?}");
    assert_eq!(reviews[0]["field"], "/tip");
    assert_eq!(reviews[0]["peers"], json!(["locales/de/shared.json"]));
    write(
        r,
        "locales/fr/shared.json",
        r#"{"label":"Title","n":1,"s":"label","tip":"Pay {count}"}"#,
    );
    let split = verify(r, &["--fast"]);
    assert_eq!(split["locale_reviews"].as_array().unwrap().len(), 2);
}

#[test]
fn review_ignores_nonproject_translations_and_ambiguous_html() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    let src = "locales/en/common.json";
    for lang in ["en", "fr"] {
        write(
            r,
            &format!("locales/{lang}/common.json"),
            r#"{"message":"{count}"}"#,
        );
        write(
            r,
            &format!("locales/{lang}/credentials.json"),
            r#"{"message":"{count}"}"#,
        );
        write(
            r,
            &format!("site/{lang}/a.html"),
            r#"<html lang="en"><script>let x=' data-x="2026-01-01T00:00:00Z"'</script><p data-time="2026-01-01T00:00:00Z"></p><div data-time="2026-01-01T00:00:00Z"></div></html>"#,
        );
    }
    snapshot(r);
    write(r, ".gitignore", "locales/fr/common.json\n");
    write(r, src, r#"{"message":"{amount}"}"#);
    write(
        r,
        "locales/en/credentials.json",
        r#"{"message":"{amount}"}"#,
    );
    write(r, "locales/de/common.json", r#"{"message":"{count}"}"#);
    let page = "site/en/a.html";
    write(
        r,
        page,
        &fs::read_to_string(r.join(page))
            .unwrap()
            .replace("2026-01", "2027-01"),
    );
    assert_eq!(verify(r, &["--fast"])["locale_reviews"], Value::Null);
}
