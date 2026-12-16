//! Extend a check with at most one batch of explicitly referenced peers.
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
            if route.peer(file).is_some_and(candidate) {
                self.routes.push((file.into(), route));
            }
        }
    }
    pub(in crate::hook::advice::regression) fn load(
        &self,
        repo: &GitRepoPaths,
        texts: &mut BTreeMap<String, String>,
        budget: usize,
    ) {
        let files = self
            .routes
            .iter()
            .filter_map(|(file, r)| r.peer(file))
            .filter(|p| !texts.contains_key(*p))
            .collect::<BTreeSet<_>>();
        let files: Vec<_> = files.into_iter().take(budget).collect();
        if !files.is_empty() {
            texts.extend(read(repo, files));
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
        let (other, line) = if &link.producer == file {
            (&link.consumer, link.compared_at)
        } else {
            (&link.producer, link.produced_at)
        };
        digest(&format!("{other}\0{line}\0{}", digest(&texts[other])))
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
    } else {
        format!("{b} · from {a}")
    };
    Some(format!("{sites} · Returned literal differs from the branch comparison. Check the result with the producer's output."))
}
