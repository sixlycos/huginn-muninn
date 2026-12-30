//! Extend a check with a bounded set of explicitly referenced peers.
//! The ordinary path needs neither an index rebuild nor a directory scan.
use super::*;
use muninn_polyglot::observation::links::{routes, Link, Route};
use muninn_polyglot::observation::Question;

#[derive(Default)]
pub(super) struct Links {
    routes: Vec<(String, Route)>,
    inspected: usize,
}

impl Links {
    pub(super) fn tracks(&self, file: &str) -> bool {
        self.routes.iter().any(|(f, _)| f == file)
    }
    pub(super) fn add(&mut self, file: &str, via: &str, text: &str, questions: &[Question]) {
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
    pub(super) fn load(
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
    pub(super) fn compare(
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
