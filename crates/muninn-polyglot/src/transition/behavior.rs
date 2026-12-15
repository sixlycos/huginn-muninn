//! Compare pure, numeric predicates and local error paths. No program
//! execution. Unsupported syntax produces no example.
use super::*;
mod state;

#[derive(Debug)]
pub enum Behavior {
    Boundary(Example),
    BeforeReturn { write: usize, exit: usize },
}

#[derive(Debug)]
pub struct Example {
    pub line: usize,
    pub input: i32,
    pub before: bool,
    pub after: bool,
    function: String,
}

impl Example {
    /// Only a direct assertion about this case can quiet it. This does
    /// not imply the test ran, or discharge any required test.
    pub fn asserted_by(&self, text: &str) -> bool {
        if !text.contains(&self.function) || !text.contains(&self.input.to_string()) {
            return false;
        }
        let name = regex::escape(&self.function);
        let call = format!(r"{name}\s*\(\s*{}\s*\)", self.input);
        let expected = self.after;
        let pattern = format!(
            r"^(?:assert\.(?:strictEqual|equal)\(\s*{call}\s*,\s*{expected}\s*\)|expect\(\s*{call}\s*\)\.(?:toBe|toEqual)\(\s*{expected}\s*\))\s*;?$"
        );
        if text.contains("/*") || text.contains('`') {
            return false;
        }
        regex::Regex::new(&pattern)
            .is_ok_and(|r| text.lines().any(|s| s.len() < 512 && r.is_match(s.trim())))
    }
}

#[derive(Default)]
pub(super) struct Inventory<'a> {
    predicates: BTreeMap<&'a str, Option<(usize, Expr<'a>)>>,
    states: state::Paths<'a>,
}
pub(super) fn compare(old: &Inventory<'_>, new: &Inventory<'_>) -> Option<Behavior> {
    if let Some((write, exit)) = state::difference(&old.states, &new.states) {
        return Some(Behavior::BeforeReturn { write, exit });
    }
    for (name, entry) in &new.predicates {
        let (Some(Some((_, before))), Some((line, after))) = (old.predicates.get(name), entry)
        else {
            continue;
        };
        if before == after {
            continue;
        }
        let mut points = BTreeSet::new();
        before.edges(&mut points);
        after.edges(&mut points);
        for x in points
            .iter()
            .copied()
            .chain(points.iter().flat_map(|v| [v - 1, v + 1]))
        {
            let (left, right) = (before.eval(x), after.eval(x));
            if left != right {
                return Some(Behavior::Boundary(Example {
                    line: *line,
                    input: x,
                    before: left,
                    after: right,
                    function: name.to_string(),
                }));
            }
        }
    }
    None
}
pub(super) fn function<'a, 's>(stmt: Node<'a>, s: &'s str) -> Option<(&'s str, Node<'a>)> {
    let (name, f) = match stmt.kind() {
        "function_declaration" => (stmt.child_by_field_name("name")?, stmt),
        "lexical_declaration" if stmt.named_child_count() == 1 => {
            let decl = stmt.named_child(0)?;
            let val = decl.child_by_field_name("value")?;
            if val.kind() != "arrow_function" {
                return None;
            }
            (decl.child_by_field_name("name")?, val)
        }
        _ => return None,
    };
    if name.kind() != "identifier" || name.byte_range().len() > 100 {
        return None;
    }
    Some((&s[name.byte_range()], f))
}
pub(super) fn collect<'s>(root: Node<'_>, s: &'s str) -> Inventory<'s> {
    let mut out = Inventory::default();
    let states = s.contains("useState");
    let mut c = root.walk();
    for stmt in root.named_children(&mut c).take(256) {
        let stmt = stmt.child_by_field_name("declaration").unwrap_or(stmt);
        let Some((name, f)) = function(stmt, s) else {
            continue;
        };
        let Some(body) = f.child_by_field_name("body") else {
            continue;
        };
        if states && body.kind() == "statement_block" {
            state::collect(&mut out.states, name, body, s)
        }
        if let Some(p) = predicate(f, body, s) {
            out.predicates
                .entry(name)
                .and_modify(|v| *v = None)
                .or_insert(Some(p));
        }
    }
    out
}
fn predicate<'s>(f: Node<'_>, body: Node<'_>, s: &'s str) -> Option<(usize, Expr<'s>)> {
    if body.byte_range().len() > 512 || f.child(0).is_some_and(|n| n.kind() == "async") {
        return None;
    }
    let arg = if let Some(arg) = f.child_by_field_name("parameter") {
        arg
    } else {
        let args = f.child_by_field_name("parameters")?;
        if args.named_child_count() != 1 {
            return None;
        }
        let arg = args.named_child(0)?;
        if arg.kind() == "required_parameter" {
            if arg.child_by_field_name("value").is_some() {
                return None;
            }
            if arg
                .child_by_field_name("type")
                .is_some_and(|ty| s[ty.byte_range()].trim_start_matches(':').trim() != "number")
            {
                return None;
            }
            arg.child_by_field_name("pattern")?
        } else {
            arg
        }
    };
    if arg.kind() != "identifier" {
        return None;
    }
    let expr = if body.kind() == "statement_block" {
        if body.named_child_count() != 1 {
            return None;
        }
        let ret = body.named_child(0)?;
        if ret.kind() != "return_statement" {
            return None;
        }
        ret.named_child(0)?
    } else {
        body
    };
    Some((
        expr.start_position().row + 1,
        Expr::parse(expr, s, &s[arg.byte_range()], 0)?,
    ))
}
#[derive(PartialEq)]
enum Expr<'s> {
    Test(&'s str, i32, bool),
    Either(bool, Box<Self>, Box<Self>),
    Not(Box<Self>),
}
impl<'s> Expr<'s> {
    fn parse(n: Node<'_>, s: &'s str, arg: &str, depth: u8) -> Option<Self> {
        if depth > 8 {
            return None;
        }
        let sub = |a| Self::parse(a, s, arg, depth + 1);
        match n.kind() {
            "parenthesized_expression" => sub(n.named_child(0)?),
            "unary_expression" if s[n.byte_range()].starts_with('!') => {
                Some(Self::Not(Box::new(sub(n.named_child(0)?)?)))
            }
            "binary_expression" => {
                let a = n.child_by_field_name("left")?;
                let b = n.child_by_field_name("right")?;
                let op = &s[n.child_by_field_name("operator")?.byte_range()];
                if matches!(op, "&&" | "||") {
                    return Some(Self::Either(
                        op == "&&",
                        Box::new(sub(a)?),
                        Box::new(sub(b)?),
                    ));
                }
                if !matches!(op, "<" | "<=" | ">" | ">=" | "===" | "!==") {
                    return None;
                }
                let (rhs, reverse) = if &s[a.byte_range()] == arg {
                    (b, false)
                } else if &s[b.byte_range()] == arg {
                    (a, true)
                } else {
                    return None;
                };
                let raw = &s[rhs.byte_range()];
                let v = raw.parse::<i32>().ok()?;
                if !(-10000..=10000).contains(&v) || v.to_string() != raw {
                    return None;
                }
                Some(Self::Test(op, v, reverse))
            }
            _ => None,
        }
    }
    fn edges(&self, out: &mut BTreeSet<i32>) {
        match self {
            Self::Test(_, n, _) => {
                out.insert(*n);
            }
            Self::Either(_, a, b) => {
                a.edges(out);
                b.edges(out)
            }
            Self::Not(a) => a.edges(out),
        }
    }
    fn eval(&self, x: i32) -> bool {
        match self {
            Self::Test(op, v, reverse) => {
                let (a, b) = if *reverse { (*v, x) } else { (x, *v) };
                match *op {
                    "<" => a < b,
                    "<=" => a <= b,
                    ">" => a > b,
                    ">=" => a >= b,
                    "===" => a == b,
                    "!==" => a != b,
                    _ => unreachable!(),
                }
            }
            Self::Either(true, a, b) => a.eval(x) && b.eval(x),
            Self::Either(false, a, b) => a.eval(x) || b.eval(x),
            Self::Not(a) => !a.eval(x),
        }
    }
}
impl Inventory<'_> {
    pub(super) fn is_empty(&self) -> bool {
        self.predicates.is_empty() && self.states.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn inspect(a: &str, b: &str) -> Option<Behavior> {
        analyze("sample.tsx", a, b).and_then(|v| v.behavior)
    }
    #[test]
    fn compare_only_reachable_boolean_results() {
        let f = |expr: &str| format!("export const allowed = (n: number) => {expr};");
        let a = f("n >= -4 && n < 5");
        let b = f("-4 <= n && n <= 4");
        assert!(inspect(&a, &b).is_none());
        assert!(inspect(&f("n > 100 && n === 4"), &f("n >= 100 && n === 4")).is_none());
        let Some(Behavior::Boundary(sample)) = inspect(&a, &f("n > -4 && n < 5")) else {
            panic!()
        };
        assert_eq!(
            (sample.input, sample.before, sample.after),
            (-4, true, false)
        );
        assert!(sample.asserted_by("expect(allowed(-4)).toBe(false);"));
        assert!(!sample.asserted_by("assert.equal(allowed(-4), true);"));
        assert!(!sample.asserted_by("// expect(allowed(-4)).toBe(false);"));
        let Some(Behavior::Boundary(sample)) = inspect(&f("!(n > 7)"), &f("n <= 10")) else {
            panic!()
        };
        assert!(sample.input > 7 && sample.input <= 10 && !sample.before && sample.after);
    }
    #[test]
    fn opaque_and_replaced_functions_are_quiet() {
        let a = "function f(n: number){return n > 5;}";
        for b in [
            "function g(n: number){return n >= 5;}",
            "function f(n: number){return n > limit();}",
            "function f(n: number){sideEffect(); return n >= 5;}",
            "function f(n: number){return n >= 55555555;}",
            "function f(n: number){return n > 1.5;}",
            "function f(n: number){return n > 4;",
            "async function f(n: number){return n > 6;}",
            "function f(n: number, k=0){return n >= 5;}",
        ] {
            assert!(inspect(a, b).is_none(), "{b}");
        }
    }
    #[test]
    fn reject_paths_distinguish_success_updates_rollbacks_and_ordinary_flags() {
        let page = |extra: &str, exit: &str, tail: &str| {
            format!("function Draft(){{const [text, put]=React.useState('');const [busy,setBusy]=useState(false); const send=async()=>{{const res=await store(text); {extra} if (!res.ok) {{ {exit} return; }} {tail} }};}}")
        };
        let a = page("", "", "");
        let broken = page("put('');", "", "");
        assert!(matches!(
            inspect(&a, &broken),
            Some(Behavior::BeforeReturn { .. })
        ));
        for v in [
            page("", "", "put('');"),
            page("put('');", "put(text);", ""),
            page("setBusy(null);", "", ""),
            page("put(text);", "", ""),
            page("if (!res.ok) put('');", "", ""),
        ] {
            assert!(inspect(&a, &v).is_none(), "{v}");
        }
        assert!(inspect(&broken, &page("put('');", "showError();", "")).is_none());
        assert!(inspect(&broken, &a).is_none());
    }
}
