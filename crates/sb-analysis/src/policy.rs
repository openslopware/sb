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
