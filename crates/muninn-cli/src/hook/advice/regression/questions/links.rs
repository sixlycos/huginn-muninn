//! Extend a check with a bounded set of explicitly referenced peers.
//! The ordinary path needs neither an index rebuild nor a directory scan.
use super::*;
use muninn_polyglot::observation::links::{routes, Link, Route, Usage};

#[derive(Default)]
pub(in crate::hook::advice::regression) struct Links {
    routes: Vec<(String, Route)>,
    inspected: usize,
}

impl Links {
    pub(in crate::hook::advice::regression) fn tracks(&self, file: &str) -> bool {
        self.routes.iter().any(|(f, _)| f == file)
    }
    pub(in crate::hook::advice::regression) fn add(
        &mut self,
        file: &str,
        via: &str,
        text: &str,
        questions: &[Question],
    ) {
        if self.inspected >= 4
            || self.routes.len() >= 4
            || !text.contains("import")
            || !questions.iter().any(|q| q.can_link(file == via))
        {
            return;
        }
        self.inspected += 1;
        for route in routes(via, text, is_test_rel_path(via)) {
            if self.routes.len() == 4 {
                break;
            }
            if route.files().all(candidate) {
                self.routes.push((file.into(), route));
            }
        }
    }
    pub(in crate::hook::advice::regression) fn load(
        &mut self,
        repo: &GitRepoPaths,
        texts: &mut BTreeMap<String, String>,
        budget: usize,
    ) {
        // Prioritize direct references before exploring possible delegates.
        self.routes
            .sort_by_key(|(file, r)| !r.files().any(|path| path == file));
        let mut remaining = budget.min(4);
        let mut tried = BTreeSet::new();
        for _ in 0..=4 {
            self.routes.retain(|(_, r)| r.files().all(candidate));
            let files = self
                .routes
                .iter()
                .flat_map(|(_, r)| r.files())
                .filter(|p| !texts.contains_key(*p) && tried.insert((*p).to_owned()))
                .take(remaining)
                .collect::<Vec<_>>();
            if !files.is_empty() {
                remaining -= files.len();
                texts.extend(read(repo, files));
            }
            let mut more = false;
            for (_, route) in &mut self.routes {
                more |= route.expand(texts);
            }
            if !more {
                break;
            }
        }
    }
    pub(in crate::hook::advice::regression) fn compare(
        &self,
        file: &str,
        before: &[Question],
        delta: &[Question],
        texts: &BTreeMap<String, String>,
    ) -> Vec<Link> {
        self.routes
            .iter()
            .filter(|(name, _)| name == file)
            .filter_map(|(_, r)| r.compare(file, before, delta, texts))
            .collect()
    }
}

pub(super) fn review(
    facts: &[Link],
    row: &Pending,
    texts: &BTreeMap<String, String>,
    focus: &mut Vec<Focus>,
) -> Option<String> {
    let file = &row.file;
    let identity = |link: &Link| {
        let mut id = link.route_id.to_string();
        for (path, line) in [
            (&link.producer, link.produced_at),
            (&link.consumer, link.compared_at),
        ] {
            id.push_str(&format!("\0{path}\0{line}\0{}", digest(&texts[path])));
        }
        for step in &link.through {
            id.push_str(&format!(
                "\0{}\0{}\0{}",
                step.file,
                step.line,
                digest(&texts[&step.file])
            ));
        }
        digest(&id)
    };
    for link in facts.iter().filter(|l| l.usage == Usage::Comparison) {
        let bound = Focus {
            slot: link.slot,
            test: Some((link.via.clone(), digest(&texts[&link.via]))),
            peer: Some(identity(link)),
        };
        if !row.addressed.contains(&bound) {
            focus.push(bound);
        }
    }
    let link = facts.iter().find(|l| {
        l.needs_review(facts)
            && !row.addressed.iter().any(|a| {
                a.slot == l.slot
                    && a.peer == Some(identity(l))
                    && a.test.as_ref().is_some_and(|(name, rev)| {
                        texts.get(name).is_some_and(|s| digest(s) == *rev)
                    })
            })
    })?;
    let a = format!("{}:{}", link.producer, link.produced_at);
    let b = format!("{}:{}", link.consumer, link.compared_at);
    let sites = if &link.producer == file {
        format!("{a} · to {b}")
    } else if &link.consumer == file {
        format!("{b} · from {a}")
    } else {
        format!("{file}:{} · to {b}", row.questions[link.slot].line)
    };
    if let Some(step) = link.through.first() {
        let detail = if &link.producer != file && &link.consumer != file {
            format!("from {a}")
        } else {
            format!("via {}:{}", step.file, step.line)
        };
        return Some(format!("{sites} · {detail} · The final value differs from the branch comparison. Check the composed result."));
    }
    Some(format!("{sites} · Returned literal differs from the branch comparison. Check the result with the producer's output."))
}
