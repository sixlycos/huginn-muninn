//! Static, single-file transition checks. Never load project code or surface
//! identifier names, field values, or source excerpts to the caller.
use crate::languages::BuiltinLang;
use std::time::{Duration, Instant};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use tree_sitter::{Node, ParseOptions, Parser};

mod behavior;
mod registry;
mod roundtrip;
pub use behavior::{Behavior, Example};
pub use roundtrip::Mismatch;
#[derive(Default)]
pub struct Analysis {
    pub lost: Option<LostReference>,
    pub behavior: Option<Behavior>,
    pub mismatch: Option<Mismatch>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LostReference {
    Binding {
        first_line: usize,
        count: usize,
    },
    Registry {
        first_line: Option<usize>,
        count: usize,
    },
}

pub fn script(file: &str) -> bool {
    matches!(
        BuiltinLang::from_path(Path::new(file)),
        Some(BuiltinLang::JavaScript | BuiltinLang::TypeScript | BuiltinLang::Tsx)
    )
}

pub fn compare(file: &str, old: &str, new: &str) -> Option<LostReference> {
    analyze(file, old, new)?.lost
}

pub fn analyze(file: &str, old: &str, new: &str) -> Option<Analysis> {
    if old.is_empty() || new.is_empty() || old == new || old.len().max(new.len()) > 300 * 1024 {
        return None;
    }
    if file.ends_with(".json") {
        let lists = old.contains('[') && new.contains('[');
        if !lists && old.matches('{').take(3).count() < 3 {
            return None;
        }
        let (old, new) = (
            serde_json::from_str(old).ok()?,
            serde_json::from_str(new).ok()?,
        );
        return Some(Analysis {
            lost: if lists {
                registry::json(&old, &new)
            } else {
                None
            },
            mismatch: roundtrip::json(&old, &new),
            behavior: None,
        });
    }
    if !script(file)
        || !["const ", "let ", "var ", "function ", "import ", "class "]
            .iter()
            .any(|q| old.contains(q))
    {
        return None;
    }
    let mut parser = Parser::new();
    parser
        .set_language(&BuiltinLang::from_path(Path::new(file))?.ts_language())
        .ok()?;
    let before = scan(&mut parser, old, None)?;
    if before.formats.empty()
        && before.behavior.is_empty()
        && before.tables.is_empty()
        && !before
            .declared
            .iter()
            .any(|name| before.reads.contains_key(name))
    {
        return None;
    }
    let after = scan(&mut parser, new, Some(&before.declared))?;
    let mut lost = before
        .declared
        .iter()
        .filter_map(|&id| {
            if !before.reads.contains_key(id) || after.bound.contains(id) || host_name(id) {
                return None;
            }
            after.reads.get(id).copied()
        })
        .collect::<Vec<_>>();
    if !lost.is_empty()
        && !new.contains("/* global")
        && !new.contains("/*global")
        && !new.contains("eslint-env")
        && !new.contains("declare global")
    {
        lost.sort_unstable();
        return Some(Analysis {
            lost: Some(LostReference::Binding {
                first_line: lost[0],
                count: lost.len(),
            }),
            ..Analysis::default()
        });
    }
    Some(Analysis {
        lost: registry::compare(&before.tables, &after.tables),
        behavior: behavior::compare(&before.behavior, &after.behavior),
        mismatch: roundtrip::compare(&before.formats, &after.formats),
    })
}

fn host_name(name: &str) -> bool {
    matches!(
        name,
        "globalThis"
            | "global"
            | "console"
            | "process"
            | "window"
            | "document"
            | "location"
            | "history"
            | "navigator"
            | "self"
            | "parent"
            | "top"
            | "name"
            | "event"
            | "status"
            | "screen"
            | "length"
            | "origin"
            | "fetch"
            | "require"
            | "exports"
            | "module"
            | "__dirname"
            | "__filename"
            | "arguments"
            | "undefined"
            | "setTimeout"
            | "setInterval"
            | "clearTimeout"
            | "clearInterval"
            | "performance"
            | "crypto"
            | "localStorage"
            | "sessionStorage"
            | "alert"
            | "confirm"
            | "prompt"
            | "open"
            | "close"
            | "atob"
            | "btoa"
            | "structuredClone"
            | "Buffer"
            | "URL"
            | "Promise"
            | "JSON"
            | "Math"
            | "Object"
            | "Date"
            | "Array"
            | "String"
            | "Number"
            | "Boolean"
            | "Symbol"
            | "Set"
            | "Map"
            | "RegExp"
            | "Error"
    )
}

#[derive(Default)]
struct Snapshot<'a> {
    declared: BTreeSet<&'a str>,
    bound: BTreeSet<&'a str>,
    reads: BTreeMap<&'a str, usize>,
    tables: registry::Tables,
    behavior: behavior::Inventory<'a>,
    formats: roundtrip::Inventory<'a>,
}

fn scan<'a>(
    parser: &mut Parser,
    src: &'a str,
    tracked: Option<&BTreeSet<&str>>,
) -> Option<Snapshot<'a>> {
    let start = Instant::now();
    let mut stop = |_: &tree_sitter::ParseState| start.elapsed() > Duration::from_millis(25);
    let opts = ParseOptions::new().progress_callback(&mut stop);
    let tree =
        parser.parse_with_options(&mut |offset, _| &src.as_bytes()[offset..], None, Some(opts))?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut result = Snapshot {
        behavior: behavior::collect(root, src),
        formats: roundtrip::collect(root, src),
        ..Snapshot::default()
    };
    let mut cursor = root.walk();
    let mut visited = 0;
    loop {
        visited += 1;
        if visited > 60_000 || (visited % 512 == 0 && start.elapsed() > Duration::from_millis(35)) {
            return None;
        }
        let n = cursor.node();
        match n.kind() {
            "identifier"
            | "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern"
                if tracked.is_none_or(|names| {
                    let id = &src[n.byte_range()];
                    id == "JSON" || names.contains(id)
                }) =>
            {
                result.identifier(n, src)
            }
            "variable_declarator" => registry::collect(&mut result.tables, n, src),
            _ => {}
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                if result.bound.contains("JSON") {
                    result.formats.remove_json();
                }
                return Some(result);
            }
        }
    }
}

impl<'a> Snapshot<'a> {
    fn identifier(&mut self, n: Node<'_>, src: &'a str) {
        let name = &src[n.byte_range()];
        let Some(p) = n.parent() else { return };
        let field = |key| p.child_by_field_name(key) == Some(n);
        // Only plain, module-scope declarations establish a baseline.
        // Any possible rebinding anywhere in the new tree vetoes a finding.
        let decl = match p.kind() {
            "variable_declarator" if field("name") => p.parent(),
            "function_declaration" | "generator_function_declaration" | "class_declaration"
                if field("name") =>
            {
                Some(p)
            }
            "import_clause" | "namespace_import" | "import_specifier"
                if field("alias") || p.child_by_field_name("alias").is_none() =>
            {
                self.declared.insert(name);
                self.bound.insert(name);
                return;
            }
            _ => None,
        };
        if let Some(mut d) = decl {
            if let Some(export) = d.parent().filter(|x| x.kind() == "export_statement") {
                d = export;
            }
            if d.parent().is_some_and(|x| x.kind() == "program") {
                self.declared.insert(name);
            }
            self.bound.insert(name);
            return;
        }
        let read = match p.kind() {
            "variable_declarator" | "pair" => field("value"),
            "member_expression" | "subscript_expression" => field("object") || field("index"),
            "arrow_function" => field("body"),
            "object" => n.kind() == "shorthand_property_identifier",
            "unary_expression" => !src[p.byte_range()].starts_with("typeof"),
            "arguments"
            | "array"
            | "return_statement"
            | "call_expression"
            | "binary_expression"
            | "ternary_expression"
            | "await_expression"
            | "template_substitution"
            | "parenthesized_expression"
            | "new_expression"
            | "jsx_expression"
            | "throw_statement"
            | "spread_element"
            | "computed_property_name" => true,
            _ => false,
        };
        if read {
            self.reads.entry(name).or_insert(n.start_position().row + 1);
        } else {
            self.bound.insert(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bindings_require_a_read_and_no_possible_replacement() {
        let a = "import { cost as rate } from './pricing';\nconst total = rate * 2;";
        assert_eq!(
            compare("app.ts", a, "const total = rate * 2;"),
            Some(LostReference::Binding {
                first_line: 1,
                count: 1
            })
        );
        for b in [
            "function calc(rate: number) {return rate * 2;}",
            "const twice = (rate: number) => rate * 2;",
            "const {rate} = options; const total = rate * 2;",
            "import { rate } from './rates'; const total = rate * 2;",
            "const obj = {rate: 1}; const note = 'rate'; // rate",
            "const x = config.rate; const y = 'rate';",
            "/* global rate */ const total = rate * 2;",
            "if (typeof rate !== 'undefined') log(rate);",
            "const amount = (); console.log(rate);",
        ] {
            assert_eq!(compare("app.ts", a, b), None, "{b}");
        }
        assert_eq!(
            compare(
                "a.js",
                "const location = 0; log(location);",
                "log(location);"
            ),
            None
        );
        assert_eq!(compare("a.js", "log(rate);", "save(rate);"), None);
    }
    #[test]
    fn reads_can_be_shorthand_or_function_calls() {
        let a = "const step=1; function run(){ return step } run();";
        assert_eq!(
            compare("a.cjs", a, "run(); const args = {step};"),
            Some(LostReference::Binding {
                first_line: 1,
                count: 2
            })
        );
    }
    #[test]
    fn registry_needs_distinct_unambiguous_previously_complete_references() {
        let a = r#"{"channels":[{"id":"west"},{"id":"east"}],"feeds":[{"channelId":"west"},{"channelId":"east"}]}"#;
        let b = a.replace(r#""channelId":"west""#, r#""channelId":"north""#);
        assert_eq!(
            compare("app.json", a, &b),
            Some(LostReference::Registry {
                first_line: None,
                count: 1
            })
        );
        assert_eq!(compare("app.json", &b, a), None);
        assert_eq!(compare("app.json", &b, &b.replace("north", "south")), None);
        assert_eq!(compare("app.json", &a.replace("east", "west"), &b), None);
        assert_eq!(compare("app.json", a, &a.replace("west", "north")), None);
        assert_eq!(
            compare(
                "app.json",
                &a.replace("channels", "products"),
                &b.replace("channels", "products")
            ),
            None
        );
    }
    #[test]
    fn typed_registry_ignores_labels_and_does_not_run_project_functions() {
        let a="function groups(){const userGroups: Group[]=[{name:'x', label:t('x')},{name:'y', label:t('y')}];return userGroups;} const users=[{group:'x'},{group:'y'}];";
        let b = a.replace("group:'x'", "group:'q'");
        assert!(matches!(
            compare("ui.ts", a, &b),
            Some(LostReference::Registry { count: 1, .. })
        ));
        assert_eq!(
            compare("ui.ts", a, &b.replace("name:'x'", "name:build()")),
            None
        );
        assert_eq!(
            compare("ui.ts", a, &b.replace("group:'q'", "group:'q', ...props")),
            None
        );
        assert_eq!(
            compare("ui.ts", a, &b.replace("name:'x'", "name:'q'")),
            None
        );
    }
}
