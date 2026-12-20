use std::collections::HashMap;

use sb_core::{Candidate, FacetKind, FacetValue, SelectionPolicy};

/// Picks the first candidate that has not failed yet and ignores `known`: the first listed
/// provider wins, the next one runs only after a failure.
#[derive(Copy, Clone, Debug, Default)]
pub struct FirstListed;

impl SelectionPolicy for FirstListed {
    fn uses_known(&self) -> bool {
        false
    }

    fn select(
        &self,
        _kind: FacetKind,
        candidates: &[Candidate],
        _known: &[FacetValue],
    ) -> Vec<String> {
        candidates
            .iter()
            .find(|c| !c.failed)
            .map(|c| vec![c.info.id.clone()])
            .unwrap_or_default()
    }
}

/// Picks every candidate that has not failed, in list order, and ignores `known`: each listed
/// provider reports its own value.
#[derive(Copy, Clone, Debug, Default)]
pub struct AllListed;

impl SelectionPolicy for AllListed {
    fn uses_known(&self) -> bool {
        false
    }

    fn select(
        &self,
        _kind: FacetKind,
        candidates: &[Candidate],
        _known: &[FacetValue],
    ) -> Vec<String> {
        candidates
            .iter()
            .filter(|c| !c.failed)
            .map(|c| c.info.id.clone())
            .collect()
    }
}

/// One policy per facet kind, falling back to a default:
///
/// ```ignore
/// let policy = ByKind::new(FirstListed).with(FacetKind::Tempo, AllListed);
/// ```
pub struct ByKind {
    default: Box<dyn SelectionPolicy>,
    overrides: HashMap<FacetKind, Box<dyn SelectionPolicy>>,
}

impl ByKind {
    pub fn new(default: impl SelectionPolicy + 'static) -> Self {
        Self {
            default: Box::new(default),
            overrides: HashMap::new(),
        }
    }

    /// Uses `policy` for `kind`, replacing an earlier one for it.
    pub fn with(mut self, kind: FacetKind, policy: impl SelectionPolicy + 'static) -> Self {
        self.overrides.insert(kind, Box::new(policy));
        self
    }

    fn policy(&self, kind: FacetKind) -> &dyn SelectionPolicy {
        self.overrides.get(&kind).unwrap_or(&self.default).as_ref()
    }
}

impl SelectionPolicy for ByKind {
    fn uses_known(&self) -> bool {
        self.default.uses_known() || self.overrides.values().any(|p| p.uses_known())
    }

    fn select(
        &self,
        kind: FacetKind,
        candidates: &[Candidate],
        known: &[FacetValue],
    ) -> Vec<String> {
        self.policy(kind).select(kind, candidates, known)
    }
}
