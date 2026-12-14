use std::fs::File;
use std::io::Read;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Recipe {
    pub key: String,
    pub command: String,
}

impl Recipe {
    pub fn shareable(&self) -> bool {
        RECIPES
            .iter()
            .any(|(key, commands)| *key == self.key && commands.contains(&self.command.as_str()))
    }
}

// Only literals from this table can cross the project boundary.
const RECIPES: &[(&str, &[&str])] = &[
    (
        "rust.test",
        &[
            "cargo test",
            "cargo test --offline",
            "cargo test --locked",
            "cargo test --workspace",
            "cargo test --workspace --locked",
            "cargo test --workspace --offline --locked",
            "cargo test --all-features",
            "cargo test --workspace --all-features",
        ],
    ),
    (
        "rust.check",
        &[
            "cargo check",
            "cargo check --offline",
            "cargo check --locked",
            "cargo check --workspace",
            "cargo check --workspace --locked",
            "cargo check --workspace --offline --locked",
            "cargo check --all-targets",
            "cargo check --workspace --all-targets",
        ],
    ),
    (
        "rust.lint",
        &[
            "cargo clippy",
            "cargo clippy --workspace",
            "cargo clippy --all-targets",
            "cargo clippy --workspace --all-targets",
            "cargo clippy -- -D warnings",
            "cargo clippy --workspace --all-targets -- -D warnings",
            "cargo clippy --workspace --all-targets --locked -- -D warnings",
        ],
    ),
    (
        "rust.fmt",
        &[
            "cargo fmt --check",
            "cargo fmt --all --check",
            "cargo fmt -- --check",
            "cargo fmt --all -- --check",
        ],
    ),
    (
        "rust.build",
        &[
            "cargo build",
            "cargo build --release",
            "cargo build --locked",
            "cargo build --workspace",
            "cargo build --workspace --locked",
            "cargo build --release --locked",
            "cargo build --workspace --release",
        ],
    ),
    ("go.test", &["go test ./..."]),
    (
        "python.test",
        &[
            "pytest",
            "pytest -q",
            "python -m pytest",
            "python -m pytest -q",
            "python3 -m pytest",
            "python3 -m pytest -q",
        ],
    ),
    (
        "node.test",
        &[
            "npm test",
            "npm run test",
            "pnpm test",
            "pnpm run test",
            "yarn test",
            "yarn run test",
            "bun test",
            "bun run test",
        ],
    ),
    (
        "node.build",
        &[
            "npm run build",
            "pnpm build",
            "pnpm run build",
            "yarn build",
            "yarn run build",
            "bun run build",
        ],
    ),
    (
        "node.lint",
        &[
            "npm run lint",
            "pnpm lint",
            "pnpm run lint",
            "yarn lint",
            "yarn run lint",
            "bun lint",
            "bun run lint",
        ],
    ),
    (
        "node.typecheck",
        &[
            "npm run typecheck",
            "pnpm typecheck",
            "pnpm run typecheck",
            "yarn typecheck",
            "yarn run typecheck",
            "bun typecheck",
            "bun run typecheck",
        ],
    ),
];

pub(super) fn manifest(path: &Path) -> Option<String> {
    const MAX: u64 = 256 * 1024;
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX {
        return None;
    }
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(MAX + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= MAX as usize).then_some(text)
}

fn node_matches(root: &Path, manager: &str, script: &str) -> Option<bool> {
    let package: serde_json::Value =
        serde_json::from_str(&manifest(&root.join("package.json"))?).ok()?;
    if package["scripts"][script].as_str()?.trim().is_empty() {
        return None;
    }
    if let Some(declared) = package.get("packageManager") {
        if declared.as_str()?.split('@').next()? != manager {
            return None;
        }
    }
    let locks: &[(&str, &[&str])] = &[
        ("npm", &["package-lock.json", "npm-shrinkwrap.json"]),
        ("pnpm", &["pnpm-lock.yaml"]),
        ("yarn", &["yarn.lock"]),
        ("bun", &["bun.lock", "bun.lockb"]),
    ];
    Some(locks.iter().all(|(name, files)| {
        files.iter().any(|file| root.join(file).is_file()) == (*name == manager)
    }))
}

pub(super) fn literal(command: &str) -> Option<Recipe> {
    if command.len() > 128 || command.contains(['\r', '\n', '\x0b', '\x0c']) {
        return None;
    }
    let command = match command.trim() {
        "cargo check --locked --workspace" => "cargo check --workspace --locked",
        "cargo test --locked --workspace" => "cargo test --workspace --locked",
        "cargo test --workspace --locked --offline" => "cargo test --workspace --offline --locked",
        "cargo check --workspace --locked --offline" => {
            "cargo check --workspace --offline --locked"
        }
        cmd => cmd,
    };
    let words = command.split_ascii_whitespace();
    RECIPES.iter().find_map(|&(key, candidates)| {
        candidates
            .iter()
            .copied()
            .find(|s| s.split(' ').eq(words.clone()))
            .map(|command| Recipe {
                key: key.into(),
                command: command.into(),
            })
    })
}

pub(super) fn recognize(command: &str, root: &Path) -> Option<Recipe> {
    let Some(recipe) = literal(command) else {
        return super::target::recognize(command, root);
    };
    let tool = recipe
        .command
        .split_once(' ')
        .map_or(recipe.command.as_str(), |p| p.0);
    let applicable = match tool {
        "cargo" => {
            if recipe.command.contains("--locked") && !root.join("Cargo.lock").is_file() {
                return None;
            }
            let cargo = manifest(&root.join("Cargo.toml"))?
                .parse::<toml::Table>()
                .ok()?;
            cargo.get("workspace").is_some_and(toml::Value::is_table)
                || (!recipe.command.contains("--workspace")
                    && cargo.get("package").is_some_and(toml::Value::is_table))
        }
        "go" => root.join("go.mod").is_file(),
        "pytest" | "python" | "python3" => [
            "pyproject.toml",
            "requirements.txt",
            "pytest.ini",
            "setup.py",
            "setup.cfg",
            "tox.ini",
        ]
        .iter()
        .any(|file| root.join(file).is_file()),
        _ => node_matches(root, tool, recipe.key.strip_prefix("node.")?)?,
    };
    applicable.then_some(recipe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_literal_commands_match_the_current_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (_, commands) in RECIPES {
            for command in *commands {
                assert!(recognize(command, root).is_none(), "{command}");
            }
        }
        fs::write(root.join("Cargo.toml"), "[package]\nname='local'").unwrap();
        assert!(recognize("cargo test --workspace", root).is_none());
        assert_eq!(recognize("cargo check", root).unwrap().key, "rust.check");
        fs::write(root.join("Cargo.toml"), "[workspace]").unwrap();
        assert!(recognize("cargo test --locked", root).is_none());
        fs::write(root.join("Cargo.lock"), "").unwrap();
        assert_eq!(
            recognize("cargo test --locked --workspace", root),
            recognize("cargo test --workspace --locked", root)
        );
        fs::write(root.join("go.mod"), "module local").unwrap();
        fs::write(root.join("pyproject.toml"), "[project]").unwrap();
        for &(key, commands) in RECIPES {
            if !key.starts_with("node.") {
                for &command in commands {
                    assert_eq!(
                        recognize(command, root),
                        Some(Recipe {
                            key: key.into(),
                            command: command.into()
                        })
                    );
                }
            }
        }
        assert_eq!(
            recognize(" cargo\t test  --locked ", root).unwrap().command,
            "cargo test --locked"
        );
        for command in [
            "cargo fmt",
            "cargo test\n",
            "cargo\rtest",
            "cargo test && echo more",
            "cargo test; echo more",
            "cargo test | cat",
            "cargo test --token hidden",
            "go test ./private",
            "pytest -k hidden",
            "python -m pytest ./tests",
            "./cargo test",
        ] {
            assert!(recognize(command, root).is_none(), "{command}");
        }
        fs::write(root.join("Cargo.toml"), "[workspace").unwrap();
        assert!(recognize("cargo test", root).is_none());
        fs::write(
            root.join("Cargo.toml"),
            format!("[workspace]\n{}", " ".repeat(262144)),
        )
        .unwrap();
        assert!(recognize("cargo test", root).is_none());
    }

    #[test]
    fn node_requires_one_consistent_manager_and_a_real_script() {
        for (name, lock) in [
            ("npm", "package-lock.json"),
            ("pnpm", "pnpm-lock.yaml"),
            ("yarn", "yarn.lock"),
            ("bun", "bun.lockb"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let package = root.join("package.json");
            let command = format!("{name} run lint");
            fs::write(&package, r#"{"scripts":{"lint":"private implementation"}}"#).unwrap();
            assert!(recognize(&command, root).is_none());
            fs::write(root.join(lock), "").unwrap();
            assert_eq!(recognize(&command, root).unwrap().key, "node.lint");
            assert!(recognize(&format!("{name} run build"), root).is_none());
            assert!(recognize(&format!("{name} run private"), root).is_none());
            fs::write(
                &package,
                r#"{"packageManager":"other@1","scripts":{"lint":"x"}}"#,
            )
            .unwrap();
            assert!(recognize(&command, root).is_none());
            fs::write(&package, r#"{"scripts":{"lint":"x"}}"#).unwrap();
            fs::write(
                root.join(if name == "npm" {
                    "yarn.lock"
                } else {
                    "package-lock.json"
                }),
                "",
            )
            .unwrap();
            assert!(recognize(&command, root).is_none());
        }
    }
}
