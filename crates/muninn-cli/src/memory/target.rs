use std::path::Path;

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

fn member(root: &Path, rel: &str) -> Option<std::path::PathBuf> {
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
        let members = doc.get("workspace")?.get("members")?.as_array()?;
        members.iter().take(128).find_map(|m| {
            let dir = member(root, m.as_str()?)?;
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
