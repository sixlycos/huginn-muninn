//! Questions about a changed interface, and the part a particular assertion
//! observes. Syntax is evidence of intent only. The caller owns execution facts.
use crate::languages::BuiltinLang;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};
use tree_sitter::{Node, ParseOptions, Parser, Tree};

mod assertions;
pub mod discovery;
pub mod links;
pub use assertions::observations;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    InputCase,
    ResultField,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Observation {
    OtherField,
    OtherCase,
    Fixture,
    CallInput,
    FieldComparison,
}

// Names, field keys and literal values never leave the parser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub subject: Subject,
    pub line: usize,
    owner: u64,
    field: u64,
    value: u64,
    negated: bool,
    arg: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emitted: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mapping: Option<links::Mapping>,
    #[serde(default)]
    direct_input: bool,
}
impl Question {
    pub fn produces_field(&self) -> bool {
        self.emitted.is_some() || self.mapping.is_some()
    }

    pub fn can_link(&self, local: bool) -> bool {
        match self.subject {
            Subject::InputCase => {
                self.direct_input && !self.negated && self.arg == if local { None } else { Some(0) }
            }
            Subject::ResultField => !local && (self.emitted.is_some() || self.mapping.is_some()),
        }
    }

    /// Distinguish a single changed mapping from new keys or alternate returns.
    pub fn revises_result(&self, baseline: &[Self]) -> bool {
        self.subject == Subject::ResultField
            && baseline
                .iter()
                .filter(|q| {
                    q.subject == self.subject && q.owner == self.owner && q.field == self.field
                })
                .count()
                == 1
            && !baseline.iter().any(|q| q.same(self))
    }

    fn same(&self, other: &Self) -> bool {
        self.owner == other.owner
            && self.field == other.field
            && self.value == other.value
            && self.subject == other.subject
            && self.negated == other.negated
            && self.arg == other.arg
    }
}

fn hash(s: &str) -> u64 {
    u64::from_le_bytes(
        blake3::hash(s.as_bytes()).as_bytes()[..8]
            .try_into()
            .unwrap(),
    )
}
fn parse(path: &Path, src: &str) -> Option<Tree> {
    if src.len() > 96 * 1024 {
        return None;
    }
    let lang = BuiltinLang::from_path(path)?;
    if !matches!(
        lang,
        BuiltinLang::Python | BuiltinLang::JavaScript | BuiltinLang::Tsx | BuiltinLang::TypeScript
    ) {
        return None;
    }
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()).ok()?;
    let start = Instant::now();
    // Structural unit tests must tolerate scheduling pauses on shared runners.
    // Keep the interactive cutoff for every non-test build.
    let budget = if cfg!(test) {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(12)
    };
    let mut stop = |_: &tree_sitter::ParseState| start.elapsed() > budget;
    let tree = parser.parse_with_options(
        &mut |i, _| &src.as_bytes()[i..],
        None,
        Some(ParseOptions::new().progress_callback(&mut stop)),
    )?;
    (!tree.root_node().has_error()).then_some(tree)
}
fn visit(root: Node<'_>, mut f: impl FnMut(Node<'_>)) -> Option<()> {
    let mut c = root.walk();
    for _ in 0..16000 {
        f(c.node());
        if c.goto_first_child() {
            continue;
        }
        while !c.goto_next_sibling() {
            if !c.goto_parent() {
                return Some(());
            }
        }
    }
    None
}
fn text<'s>(n: Node<'_>, s: &'s str) -> &'s str {
    &s[n.byte_range()]
}

// Formatting a calculation should not introduce a verification question.
// Preserve token boundaries and the contents of string literals.
fn expression(n: Node<'_>, s: &str) -> u64 {
    if n.child_count() == 0 || n.byte_range().len() > 1024 {
        return hash(text(n, s));
    }
    let mut digest = blake3::Hasher::new();
    visit(n, |part| {
        if part.child_count() == 0 && !part.is_extra() {
            let bytes = text(part, s).as_bytes();
            digest
                .update(&(bytes.len() as u32).to_le_bytes())
                .update(bytes);
        }
    });
    u64::from_le_bytes(digest.finalize().as_bytes()[..8].try_into().unwrap())
}
fn key(n: Node<'_>, s: &str) -> Option<u64> {
    let v = text(n, s);
    match n.kind() {
        "identifier" | "property_identifier" => Some(hash(v)),
        "string" if v.starts_with(['\'', '"']) && v.len() >= 2 && !v.contains('\\') => {
            Some(hash(&v[1..v.len() - 1]))
        }
        _ => None,
    }
}
fn literal(n: Node<'_>, s: &str) -> Option<u64> {
    match n.kind() {
        "string" => key(n, s).map(|k| hash(&format!("str:{k}"))),
        "number" | "integer" | "true" | "false" | "null" | "none" => {
            Some(hash(&format!("#{}", text(n, s))))
        }
        _ => None,
    }
}
fn member<'a>(n: Node<'a>, s: &str) -> Option<(Node<'a>, u64)> {
    let (base, field) = match n.kind() {
        "member_expression" => ("object", "property"),
        "attribute" => ("object", "attribute"),
        "subscript" => ("value", "subscript"),
        "subscript_expression" => ("object", "index"),
        _ => return None,
    };
    let k = n.child_by_field_name(field)?;
    if n.kind().starts_with("subscript") && k.kind() != "string" {
        return None;
    }
    Some((n.child_by_field_name(base)?, key(k, s)?))
}
fn comparison(n: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if !matches!(n.kind(), "binary_expression" | "comparison_operator")
        || n.child_count() != 3
        || !matches!(n.child(1)?.kind(), "==" | "===" | "!=" | "!==")
    {
        return None;
    }
    Some((n.child(0)?, n.child(2)?))
}
fn owner(n: Node<'_>) -> Option<Node<'_>> {
    let mut cur = n;
    for _ in 0..32 {
        cur = cur.parent()?;
        match cur.kind() {
            "function_declaration" | "function_definition" | "arrow_function" => return Some(cur),
            "method_definition" | "function_expression" | "lambda" | "class_definition" => {
                return None
            }
            _ => {}
        }
    }
    None
}
fn question(n: Node<'_>, s: &str) -> Option<Question> {
    let (subject, field, value, input) = if n.kind() == "pair" {
        let obj = n.parent()?;
        if !matches!(obj.kind(), "object" | "dictionary") {
            return None;
        }
        let mut parent = obj.parent()?;
        if parent.kind() == "parenthesized_expression" {
            parent = parent.parent()?;
        }
        if !matches!(parent.kind(), "return_statement" | "arrow_function") {
            return None;
        }
        let val = n.child_by_field_name("value")?;
        (
            Subject::ResultField,
            key(n.child_by_field_name("key")?, s)?,
            expression(val, s),
            None,
        )
    } else {
        let (left, right) = comparison(n)?;
        let (access, value) = if let Some(v) = literal(right, s) {
            (left, v)
        } else {
            (right, literal(left, s)?)
        };
        let (base, field) = member(access, s)?;
        if base.kind() != "identifier" {
            return None;
        }
        let mut p = n.parent()?;
        while matches!(
            p.kind(),
            "parenthesized_expression" | "binary_expression" | "boolean_operator"
        ) {
            p = p.parent()?;
        }
        if !matches!(
            p.kind(),
            "if_statement"
                | "elif_clause"
                | "conditional_expression"
                | "ternary_expression"
                | "return_statement"
                | "arrow_function"
        ) {
            return None;
        }
        (Subject::InputCase, field, value, Some(text(base, s)))
    };
    let function = owner(n)?;
    let name = if function.kind() == "arrow_function" {
        function.parent()?.child_by_field_name("name")?
    } else {
        function.child_by_field_name("name")?
    };
    let arg = if let Some(base) = input {
        let index = if let Some(one) = function.child_by_field_name("parameter") {
            (text(one, s) == base).then_some(0)
        } else {
            let params = function.child_by_field_name("parameters")?;
            (0..params.named_child_count().min(16)).position(|i| {
                let Some(arg) = params.named_child(i) else {
                    return false;
                };
                let id = arg
                    .child_by_field_name("pattern")
                    .or_else(|| arg.child_by_field_name("name"))
                    .unwrap_or(arg);
                text(id, s) == base
            })
        };
        // For a local call result, no externally supplied argument can
        // demonstrate what that call returns. Keep that distinction.
        if index.is_none() {
            let block = function.child_by_field_name("body")?;
            let mut c = block.walk();
            let from_call = block
                .named_children(&mut c)
                .take(128)
                .take_while(|v| v.end_byte() <= n.start_byte())
                .any(|stmt| {
                    let Some(decl) = stmt.named_child(0) else {
                        return false;
                    };
                    let Some(id) = decl
                        .child_by_field_name("name")
                        .or_else(|| decl.child_by_field_name("left"))
                    else {
                        return false;
                    };
                    text(id, s) == base
                        && decl
                            .child_by_field_name("value")
                            .or_else(|| decl.child_by_field_name("right"))
                            .is_some_and(|v| {
                                matches!(
                                    v.kind(),
                                    "call" | "call_expression" | "await" | "await_expression"
                                )
                            })
                });
            if !from_call {
                return None;
            }
        }
        index
    } else {
        None
    };
    let output = (subject == Subject::ResultField)
        .then(|| links::output(n, function, field, s))
        .flatten();
    Some(Question {
        direct_input: subject == Subject::InputCase && links::direct_input(n, function, arg),
        emitted: output.and_then(|v| {
            if v.kind() == "string" {
                literal(v, s)
            } else {
                None
            }
        }),
        mapping: output.and_then(|v| links::mapping(v, function, s)),
        owner: key(name, s)?,
        negated: n
            .child(1)
            .is_some_and(|op| matches!(op.kind(), "!=" | "!==")),
        subject,
        field,
        value,
        arg,
        line: n.start_position().row + 1,
    })
}
pub fn inventory(path: &Path, s: &str) -> Option<Vec<Question>> {
    let tree = parse(path, s)?;
    let mut items = vec![];
    visit(tree.root_node(), |n| {
        if items.len() <= 128
            && matches!(
                n.kind(),
                "pair" | "binary_expression" | "comparison_operator"
            )
        {
            if let Some(q) = question(n, s) {
                items.push(q);
            }
        }
    })?;
    (items.len() <= 128).then_some(items)
}

/// Compare structural facts, ignoring movements and unchanged neighbours.
pub fn changed(path: &Path, old: &str, new: &str) -> Vec<Question> {
    if old == new
        || old.is_empty()
        || !(new.contains("==") || new.contains("!=") || new.contains(':'))
    {
        return vec![];
    }
    let Some(after) = inventory(path, new).filter(|v| !v.is_empty()) else {
        return vec![];
    };
    let Some(before) = inventory(path, old) else {
        return vec![];
    };
    difference(&before, after)
}

pub fn difference(before: &[Question], after: Vec<Question>) -> Vec<Question> {
    let mut delta = after
        .into_iter()
        .filter(|a| !before.iter().any(|b| a.same(b)))
        .collect::<Vec<_>>();
    delta.sort_by_key(|q| q.subject == Subject::ResultField);
    delta.truncate(8);
    delta
}

#[cfg(test)]
mod tests {
    use super::*;
    use Observation::*;

    #[test]
    fn result_changes_ignore_layout_but_keep_literals_and_distinguish_new_fields() {
        let js = Path::new("metrics.js");
        let old = "function f(n){return {size:n*2,label:'a b'}}";
        let formatted = "function f(n){return {size: n /* units */ * 2, label: 'a b'}}";
        assert!(changed(js, old, formatted).is_empty());
        let before = inventory(js, old).unwrap();
        let after = "function f(n){return {size:n*2,label:'ab',extra:n}}";
        let delta = changed(js, old, after);
        assert_eq!(delta.len(), 2);
        assert!(delta[0].revises_result(&before));
        assert!(!delta[1].revises_result(&before));
    }

    #[test]
    fn distinguish_field_and_branch_from_an_unrelated_comparison() {
        let cases = [
            (
                "src/store.js",
                "export function view(x){return {id:x.id, label:0}}",
                "export function view(x){if(x.kind==='queued')return null; return {id:x.id, label:x.name}}",
                "tests/a.js",
                "import {view as read} from '../src/store.js';\nconst actual=read({kind:'done'});\nassert.equal(actual.id,3);",
            ),
            (
                "src/store.py",
                "def view(x):\n return {'id': x.id, 'label': 0}",
                "def view(x):\n if x['kind']=='queued': return None\n return {'id': x.id, 'label': x.name}",
                "tests/test_a.py",
                "from src.store import view as read\nactual=read({'kind':'done'})\nassert actual.id == 3",
            ),
        ];
        for (file, old, new, test, body) in cases {
            let questions = changed(Path::new(file), old, new);
            assert_eq!(questions.len(), 2, "{questions:?}");
            let scan =
                |code: &str| observations(Path::new(file), &questions, Path::new(test), code);
            assert_eq!(
                scan(body),
                vec![Some((OtherCase, 3)), Some((OtherField, 3))]
            );
            assert_eq!(
                scan(
                    &body
                        .replace("done", "queued")
                        .replace("actual.id", "actual.label")
                ),
                vec![Some((Fixture, 3)), Some((FieldComparison, 3))]
            );
            assert_eq!(scan(&body.replace("store", "other")), vec![None, None]);
            assert_eq!(
                scan(&body.replace("actual.id", "unknown.id")),
                vec![None, None]
            );
            assert!(changed(Path::new(file), new, &format!("\n{new}")).is_empty());
        }
    }

    #[test]
    fn skip_shadowed_bindings_and_prefer_specific_assertions() {
        let file = Path::new("f.ts");
        let qs = changed(
            file,
            "export const run = x => ({a:x, b:0});",
            "export const run = x => ({a:x, b:1});",
        );
        let scan = |body: &str| {
            observations(
                file,
                &qs,
                Path::new("f.test.ts"),
                &format!("import {{run}} from './f';\n{body}"),
            )
        };
        assert_eq!(
            scan("function local(run){expect(run(1).a).toBe(1);}"),
            vec![None]
        );
        assert_eq!(
            scan("function local(){const run=mock;expect(run(1).a).toBe(1);}"),
            vec![None]
        );
        assert_eq!(
            scan("expect(run(1).a).toBe(1);\nexpect(run(1).b).toBe(1);"),
            vec![Some((FieldComparison, 3))]
        );
    }
}
