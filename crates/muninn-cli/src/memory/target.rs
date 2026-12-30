use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::recipe::{manifest, Recipe};

fn identifier(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn parse(input: &str) -> Option<Recipe> {
    if input.len() > 128 || input.contains(char::is_control) {
        return None;
    }
    let mut words = input.split_ascii_whitespace();
    if words.next()? != "cargo" || words.next()? != "test" {
        return None;
    }
    let (mut package, mut target, mut locked) = (None, None, false);
    while let Some(flag) = words.next() {
        match flag {
            "-p" if package.is_none() => package = Some(words.next().filter(|s| identifier(s))?),
            "--test" if target.is_none() => target = Some(words.next().filter(|s| identifier(s))?),
            "--locked" if !locked => locked = true,
            _ => return None,
        }
    }
    let target = target?;
    let pkg = package.map(|p| format!(" -p {p}")).unwrap_or_default();
    let lock = if locked { " --locked" } else { "" };
    Some(Recipe {
        key: match package {
            Some(name) => format!("rust.test.{name}.{target}"),
            None => format!("rust.test.{target}"),
        },
        command: format!("cargo test{pkg} --test {target}{lock}"),
    })
}

fn cargo(dir: &Path) -> Option<toml::Table> {
    manifest(&dir.join("Cargo.toml"))?.parse().ok()
}

fn member(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut dir = root.to_owned();
    for part in rel.split('/') {
        if !identifier(part) {
            return None;
        }
        dir.push(part);
        if !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
    }
    Some(dir)
}

fn expand_member_pattern(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let parts: Vec<&str> = pattern.split('/').collect();
    if parts.is_empty() {
        return Vec::new();
    }
    let star_count = parts.iter().filter(|&&p| p == "*").count();
    if star_count > 1 {
        return Vec::new();
    }
    if parts.iter().any(|&p| p != "*" && !identifier(p)) {
        return Vec::new();
    }
    let Some(star_idx) = parts.iter().position(|&p| p == "*") else {
        return member(root, pattern).into_iter().collect();
    };

    let mut base = root.to_owned();
    for &part in &parts[..star_idx] {
        base.push(part);
        if !base.symlink_metadata().ok().is_some_and(|m| m.is_dir()) {
            return Vec::new();
        }
    }
    let Ok(rd) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !identifier(&name) {
            continue;
        }
        let mut cur = base.join(&name);
        if !cur.symlink_metadata().ok().is_some_and(|m| m.is_dir()) {
            continue;
        }
        let mut ok = true;
        for &tail in &parts[star_idx + 1..] {
            cur.push(tail);
            if !cur.symlink_metadata().ok().is_some_and(|m| m.is_dir()) {
                ok = false;
                break;
            }
        }
        if ok {
            dirs.push(cur);
        }
    }
    dirs.sort();
    dirs
}

fn has_test(dir: &Path, doc: &toml::Table, name: &str) -> Option<()> {
    if doc
        .get("package")?
        .get("autotests")
        .is_some_and(|v| v.as_bool() != Some(true))
        || doc.get("test").is_some()
    {
        return None;
    }
    member(dir, "tests")?
        .join(format!("{name}.rs"))
        .symlink_metadata()
        .ok()?
        .is_file()
        .then_some(())
}

fn package_name(doc: &toml::Table) -> Option<&str> {
    doc.get("package")?.get("name")?.as_str()
}

pub(super) fn recognize(input: &str, root: &Path) -> Option<Recipe> {
    let recipe = parse(input)?;
    if recipe.command.ends_with(" --locked") && !root.join("Cargo.lock").is_file() {
        return None;
    }
    let target = recipe.key.strip_prefix("rust.test.")?;
    let (package, test) = target.split_once('.').unwrap_or(("", target));
    let doc = cargo(root)?;
    if package.is_empty() || package_name(&doc) == Some(package) {
        package_name(&doc)?;
        has_test(root, &doc, test)?;
    } else {
        let workspace = doc.get("workspace")?;
        let excluded: BTreeSet<PathBuf> = workspace
            .get("exclude")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .take(128)
            .filter_map(|e| member(root, e.as_str()?))
            .collect();
        let members = workspace.get("members")?.as_array()?;
        members
            .iter()
            .take(128)
            .filter_map(|m| m.as_str())
            .flat_map(|pat| expand_member_pattern(root, pat))
            .filter(|dir| !excluded.contains(dir))
            .take(512)
            .find_map(|dir| {
                let doc = cargo(&dir)?;
                (package_name(&doc)? == package).then_some(())?;
                has_test(&dir, &doc, test)
            })?;
    }
    Some(recipe)
}

pub(super) fn for_file(root: &Path, path: &str) -> Option<Recipe> {
    let (prefix, test) = path.strip_suffix(".rs")?.rsplit_once("tests/")?;
    let pkg = if prefix.is_empty() {
        String::new()
    } else {
        let rel = prefix.strip_suffix('/')?;
        let doc = cargo(&member(root, rel)?)?;
        let name = package_name(&doc)?;
        if !identifier(name) {
            return None;
        }
        format!(" -p {name}")
    };
    recognize(&format!("cargo test{pkg} --test {test}"), root)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{for_file, recognize};

    #[test]
    fn recognizes_standard_wildcard_cargo_workspace_members_and_rejects_symlinks() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\", \"packages/*\"]\nexclude = [\"crates/ignored-pkg\"]\n",
        )
        .unwrap();
        fs::write(root.join("Cargo.lock"), "# lock\n").unwrap();

        fs::create_dir_all(root.join("crates/alpha-core/tests")).unwrap();
        fs::write(
            root.join("crates/alpha-core/Cargo.toml"),
            "[package]\nname = \"alpha-core\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/alpha-core/tests/smoke_flow.rs"),
            "#[test]\nfn ok() {}\n",
        )
        .unwrap();

        fs::create_dir_all(root.join("crates/ignored-pkg/tests")).unwrap();
        fs::write(
            root.join("crates/ignored-pkg/Cargo.toml"),
            "[package]\nname = \"ignored-pkg\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/ignored-pkg/tests/smoke_flow.rs"),
            "#[test]\nfn ok() {}\n",
        )
        .unwrap();

        let rec = recognize("cargo test -p alpha-core --test smoke_flow --locked", root)
            .expect("wildcard workspace member must be recognized");
        assert_eq!(rec.key, "rust.test.alpha-core.smoke_flow");
        assert_eq!(
            rec.command,
            "cargo test -p alpha-core --test smoke_flow --locked"
        );

        let by_file = for_file(root, "crates/alpha-core/tests/smoke_flow.rs")
            .expect("for_file must resolve test inside wildcard member");
        assert_eq!(
            by_file.command,
            "cargo test -p alpha-core --test smoke_flow"
        );

        assert!(
            recognize("cargo test -p ignored-pkg --test smoke_flow", root).is_none(),
            "excluded workspace member must not match"
        );

        #[cfg(unix)]
        {
            let outside = tempfile::TempDir::new().unwrap();
            fs::create_dir_all(outside.path().join("tests")).unwrap();
            fs::write(
                outside.path().join("Cargo.toml"),
                "[package]\nname = \"evil-link\"\nversion = \"0.1.0\"\n",
            )
            .unwrap();
            fs::write(outside.path().join("tests/escape.rs"), "").unwrap();
            std::os::unix::fs::symlink(outside.path(), root.join("crates/evil-link")).unwrap();
            assert!(
                recognize("cargo test -p evil-link --test escape", root).is_none(),
                "symlinked wildcard child directory must be rejected"
            );
        }
    }
}
