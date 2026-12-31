//! What a pane shows and where it has been.
//!
//! A [`GitHubBlock`] keeps the page it shows ([`Target`]), the pages Back
//! and Forward return to, and the title its view last read for it.

use crate::github::Target;

/// How many pages Back remembers.
const HISTORY: usize = 64;

/// A pane's page and history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubBlock {
    /// The page shown.
    pub target: Target,
    /// The pages Back returns to, the latest last.
    pub back: Vec<Target>,
    /// The pages Forward returns to, the next last.
    pub forward: Vec<Target>,
    /// What the page is called (its pull request's, issue's or run's
    /// title), once its answer landed; empty before.
    pub title: String,
}

impl GitHubBlock {
    /// A block on `target`.
    pub const fn new(target: Target) -> Self {
        Self {
            target,
            back: Vec::new(),
            forward: Vec::new(),
            title: String::new(),
        }
    }

    /// Shows `target`. Another page goes on the Back list; the same page on
    /// another tab, filter or job replaces it. False when it already shows.
    pub fn navigate(&mut self, target: Target) -> bool {
        if self.target == target {
            return false;
        }
        let previous = std::mem::replace(&mut self.target, target);
        if !previous.same_page(&self.target) {
            self.back.push(previous);
            if self.back.len() > HISTORY {
                self.back.remove(0);
            }
            self.title.clear();
        }
        self.forward.clear();
        true
    }

    /// Back to the previous page; false when there is none.
    pub fn back(&mut self) -> bool {
        let Some(previous) = self.back.pop() else {
            return false;
        };
        self.forward
            .push(std::mem::replace(&mut self.target, previous));
        self.title.clear();
        true
    }

    /// Forward to the next page; false when there is none.
    pub fn forward(&mut self) -> bool {
        let Some(next) = self.forward.pop() else {
            return false;
        };
        self.back.push(std::mem::replace(&mut self.target, next));
        self.title.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::{PullTab, Repo, State};

    fn pull(number: u64, tab: PullTab) -> Target {
        Target::Pull {
            repo: Repo::new("o", "r"),
            number,
            tab,
        }
    }

    #[test]
    fn tabs_replace_and_pages_stack() {
        let list = Target::Pulls {
            repo: Repo::new("o", "r"),
            state: State::Open,
            query: String::new(),
        };
        let mut block = GitHubBlock::new(list.clone());
        assert!(block.navigate(pull(1, PullTab::Conversation)));
        assert!(block.navigate(pull(1, PullTab::Files)));
        assert!(!block.navigate(pull(1, PullTab::Files)));
        assert_eq!(block.back, std::slice::from_ref(&list));
        assert!(block.back());
        assert_eq!(block.target, list);
        assert!(block.forward());
        assert_eq!(block.target, pull(1, PullTab::Files));
        assert!(!block.forward());
        // A new page drops what Forward held.
        assert!(block.back());
        assert!(block.navigate(pull(2, PullTab::Conversation)));
        assert!(block.forward.is_empty());
    }
}
