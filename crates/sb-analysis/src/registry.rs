use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use sb_core::{AnalyzerFactory, Decoder, FacetKind, FileAnalyzer, ProviderInfo};

/// Index into [`Registry::providers`].
pub(crate) type ProviderIdx = usize;

/// How a facet provider gets its input.
pub(crate) enum Role {
    /// PCM from the shared decode.
    Stream(Arc<dyn AnalyzerFactory>),
    /// The path itself.
    File(Arc<dyn FileAnalyzer>),
}

pub(crate) struct Provider {
    /// Read once at registration; ids and versions are fixed for the registry's lifetime.
    pub info: ProviderInfo,
    pub role: Role,
}

pub(crate) struct DecoderEntry {
    pub info: ProviderInfo,
    pub decoder: Arc<dyn Decoder>,
}

/// Every provider the engine may use, plus one ordered provider list per facet kind.
///
/// Built once by the composition root:
///
/// ```ignore
/// let registry = Registry::builder()
///     .decoder(Arc::new(sb_decode::Engine::symphonia()))
///     .file_analyzer(Arc::new(SymphoniaProbe::new()))
///     .analyzer(Arc::new(PeaksAnalyzerFactory { buckets: 2048 }))
///     .providers(FacetKind::Properties, ["symphonia-probe"])
///     .providers(FacetKind::Peaks, ["peaks"])
///     .build()?;
/// ```
///
/// Decoders are tried in registration order (the first whose `can_decode` is true, then the
/// next on failure). A requested kind without a provider list is reported as `FacetFailed`.
pub struct Registry {
    decoders: Vec<DecoderEntry>,
    providers: Vec<Provider>,
    lists: HashMap<FacetKind, Vec<ProviderIdx>>,
}

impl Registry {
    pub fn builder() -> RegistryBuilder {
        RegistryBuilder::default()
    }

    pub(crate) fn decoders(&self) -> &[DecoderEntry] {
        &self.decoders
    }

    pub(crate) fn provider(&self, idx: ProviderIdx) -> &Provider {
        &self.providers[idx]
    }

    /// The configured providers for `kind`, in preference order.
    pub(crate) fn list(&self, kind: FacetKind) -> &[ProviderIdx] {
        self.lists.get(&kind).map_or(&[], Vec::as_slice)
    }
}

#[derive(Default)]
pub struct RegistryBuilder {
    decoders: Vec<Arc<dyn Decoder>>,
    providers: Vec<(ProviderInfo, Role)>,
    lists: Vec<(FacetKind, Vec<String>)>,
}

impl RegistryBuilder {
    pub fn decoder(mut self, decoder: Arc<dyn Decoder>) -> Self {
        self.decoders.push(decoder);
        self
    }

    pub fn analyzer(mut self, factory: Arc<dyn AnalyzerFactory>) -> Self {
        self.providers
            .push((factory.info(), Role::Stream(factory.clone())));
        self
    }

    /// Runs before the decode unless its cost is `Expensive`, then after it.
    pub fn file_analyzer(mut self, analyzer: Arc<dyn FileAnalyzer>) -> Self {
        self.providers
            .push((analyzer.info(), Role::File(analyzer.clone())));
        self
    }

    /// The providers for `kind`, by id, most preferred first.
    pub fn providers<I, S>(mut self, kind: FacetKind, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.lists
            .push((kind, ids.into_iter().map(Into::into).collect()));
        self
    }

    /// Fails on duplicate ids, a second list for one kind, and list entries that are not a
    /// registered analyzer or file analyzer producing that kind.
    pub fn build(self) -> Result<Registry, RegistryError> {
        let decoders: Vec<DecoderEntry> = self
            .decoders
            .into_iter()
            .map(|decoder| DecoderEntry {
                info: decoder.info(),
                decoder,
            })
            .collect();
        let mut ids = HashSet::new();
        for id in decoders
            .iter()
            .map(|d| &d.info.id)
            .chain(self.providers.iter().map(|(info, _)| &info.id))
        {
            if !ids.insert(id.as_str()) {
                return Err(RegistryError::DuplicateId(id.clone()));
            }
        }
        let providers: Vec<Provider> = self
            .providers
            .into_iter()
            .map(|(info, role)| Provider { info, role })
            .collect();
        let mut lists = HashMap::new();
        for (kind, names) in self.lists {
            let entries = names
                .into_iter()
                .map(|id| resolve(&decoders, &providers, kind, id))
                .collect::<Result<Vec<_>, _>>()?;
            if lists.insert(kind, entries).is_some() {
                return Err(RegistryError::DuplicateList(kind));
            }
        }
        Ok(Registry {
            decoders,
            providers,
            lists,
        })
    }
}

fn resolve(
    decoders: &[DecoderEntry],
    providers: &[Provider],
    kind: FacetKind,
    id: String,
) -> Result<ProviderIdx, RegistryError> {
    match providers.iter().position(|p| p.info.id == id) {
        Some(idx) if providers[idx].info.produces.contains(&kind) => Ok(idx),
        Some(_) => Err(RegistryError::DoesNotProduce { kind, id }),
        None if decoders.iter().any(|d| d.info.id == id) => {
            Err(RegistryError::DoesNotProduce { kind, id })
        }
        None => Err(RegistryError::UnknownProvider { kind, id }),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    /// Two providers (of any role) share an id.
    DuplicateId(String),
    /// [`RegistryBuilder::providers`] was called twice for one kind.
    DuplicateList(FacetKind),
    /// A provider list names an id that nothing registered.
    UnknownProvider { kind: FacetKind, id: String },
    /// A provider list names a decoder, or a provider whose `produces` lacks the kind.
    DoesNotProduce { kind: FacetKind, id: String },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistryError::DuplicateId(id) => write!(f, "provider id {id:?} registered twice"),
            RegistryError::DuplicateList(kind) => {
                write!(f, "two provider lists for {kind:?}")
            }
            RegistryError::UnknownProvider { kind, id } => {
                write!(f, "{kind:?} list names unregistered provider {id:?}")
            }
            RegistryError::DoesNotProduce { kind, id } => {
                write!(
                    f,
                    "{kind:?} list names {id:?}, which does not produce {kind:?}"
                )
            }
        }
    }
}

impl std::error::Error for RegistryError {}
