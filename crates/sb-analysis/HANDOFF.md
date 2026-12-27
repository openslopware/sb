# sb-analysis handoff (T3a, T16, T17)
> **Status update (ADR-0045, 2026-12-27):** GStreamer was removed from the workspace; the
> "How T8 registers providers" snippet below (historical) now reads `Engine::symphonia()` /
> `SymphoniaProbe` with provider list `["symphonia-probe"]` — see `samplebrowser/src/lib.rs`.


The `Analysis` adapter: a pure-Rust engine over a `Registry` of decoders, stream analyzers and
file analyzers, with the `FirstListed` policy, an LRU facet cache and an Interactive lane.
Tested with sb-core fakes only (25 tests). No new dependencies.

## Public API

- `Engine::new(sink: EventSink, registry: Registry, policy: Arc<dyn SelectionPolicy>)`, which
  implements `sb_core::Analysis`. Dropping it cancels the running job and joins the worker.
- T16 adds public `Engine::with_store`, `Engine::with_tempo_store`, and cloneable `EngineHandle`.
  The latter shares one engine between interactive app requests and library background enumeration.
- `Registry::builder()` with `.decoder(Arc<dyn Decoder>)`, `.analyzer(Arc<dyn AnalyzerFactory>)`,
  `.file_analyzer(Arc<dyn FileAnalyzer>)`, `.providers(kind, ids)` and
  `.build() -> Result<Registry, RegistryError>`.
- `FirstListed` is the policy: the first candidate not yet failed, and `uses_known() == false`.

### How T8 registers providers

```rust
let registry = Registry::builder()
    .decoder(Arc::new(sb_decode::Engine::gst()))
    .file_analyzer(Arc::new(GstProbe::new()))          // cost Cheap: runs before the decode
    .analyzer(Arc::new(PeaksAnalyzerFactory { buckets }))
    .providers(FacetKind::Properties, ["gst-probe"])   // ids as returned by info().id
    .providers(FacetKind::Peaks, ["peaks"])
    .build()
    .expect("analysis registry");                      // fail startup loudly
let analysis = Engine::new(sink.clone(), registry, Arc::new(FirstListed));
```

Providers are held as `Arc`, so the composition root may keep its own handles. `info()` is read
once at `build`. Decoders are tried in registration order. `build` rejects duplicate ids across
all roles, a second list for one kind, unknown ids, and ids that name a decoder or a provider
whose `produces` lacks the kind.

## Design

### Data shapes

- `Request { path, kinds, priority }` (engine.rs). Kinds are deduplicated in request order.
  Two requests are identical when all three fields are equal.
- `Lanes { running: Option<Running>, interactive: Option<Request>, background: VecDeque<Request>,
  closed }` holds the scheduling state, behind one mutex. `Running { request, cancel, owed }`.
- Per job (plan.rs):
  - `Owed { kind, failed: Vec<ProviderIdx>, last_error }` is one per facet still owed.
  - `Pick { kind, provider }` is the policy's current choice for an owed facet.
  - `Plan { cheap, decode, expensive }` holds one round's picks, bucketed by stage in run order.
    It is data, and `execute` runs the earliest non-empty bucket.
  - `Attempt { provider, kinds, result }` is one provider run for the facets it was picked for.
- `Role::{Stream, File}` plus `Cost` decide the stage. A stream analyzer runs in the decode
  stage. A file analyzer runs in the cheap stage, or in the expensive stage when its cost is
  `Expensive`.
- Cache (cache.rs): `FacetFile { root-relative path, size, mtime }` ×
  `FacetKey { provider id, version, kind }` → `Facet`, behind the public `FacetStore` trait.
  `LruFacetStore` evicts whole files, with 256 files; T16 routes tempo to persistent storage.

### Planner loop

While facets are owed and the job is not cancelled, each round does the following:

1. **Pick.** Ask the policy for every owed facet with the candidates (failed flags set) and
   everything `known` so far. With nothing left to try, the facet leaves `owed`. If every
   candidate failed, or no list exists, the job emits `FacetFailed` with the last error.
   Otherwise the policy skipped the facet, and the job emits `FacetFailed` saying so.
2. **Cache.** A pick whose provider and version are cached for this file stamp is emitted
   right away and added to `known`. The round then restarts, so a known-using policy re-picks.
3. **Execute.** Run the earliest stage with work.
   - The cheap stage runs each picked file analyzer once for all kinds it was picked for.
   - The decode stage makes one `decode` call with the distinct `AudioSpec`s of all picked
     stream analyzers. It uses the first decoder whose `can_decode` is true and falls back to
     the next on error, each attempt with freshly created analyzers.
   - The expensive stage works like the cheap stage.
   - When `!policy.uses_known()` and both cheap and decode picks exist, the decode runs on a
     scoped thread alongside the cheap stage.
4. **Settle.** Ready facets were already emitted by the stage runner as each provider finished.
   Values in the provider's `produces` are cached and added to `known`. A missing or failed
   facet marks the provider failed, and the next round re-asks the policy.

Every round resolves a facet or fails a provider, so the loop terminates.

### Threads and cancellation

- **Caller thread** (`request`, `cancel_background`) only mutates `Lanes` under the mutex and
  notifies the worker. It never blocks on analysis.
- **Worker thread** (`sb-analysis`) exclusively owns the `Registry`, the policy `Arc` and the
  `FacetStore`. It runs one job at a time.
- **Scoped decode thread.** It exists only while a round runs cheap and decode concurrently. It
  borrows the read-only context and never touches the cache. Results flow back through the join.
- **Cancellation.** Each job gets a fresh `CancelToken`. A superseding request cancels it under
  the lanes lock. The token reaches the decoder and file analyzers, and the planner checks it
  before each round and before each provider call.
- **Supersession guarantee.** Every emit takes the lanes lock and checks the job's token. Every
  cancel happens under the same lock. So once `request(B)` returns, the superseded job A cannot
  emit again.

## How each guarantee is met (and the test that proves it)

| Guarantee | Mechanism | Test |
|---|---|---|
| One decode feeds every stream analyzer, each with its own spec | `run_decode` + `FanOut` (distinct specs, routing by spec index) | `one_decode_feeds_every_stream_analyzer_its_own_spec` |
| Stage 1 before the decode, with a known-using policy | earliest-stage execution, re-pick each round with `known` | `a_policy_using_known_sees_stage_one_facets_before_the_decode` |
| Expensive file analyzers after the decode | `Plan` bucket order | `expensive_file_analyzers_run_after_the_decode` |
| Decode starts without waiting for stage 1 when `!uses_known` | scoped thread in `execute` | `a_policy_ignoring_known_starts_the_decode_alongside_stage_one` |
| Decoder fallback, fresh analyzers per attempt | `run_decode` loop | `falls_back_to_the_next_decoder_that_accepts_the_file` |
| Provider fallback (file and stream) | `failed` marks + re-pick | `falls_back_to_the_next_provider_in_the_list` |
| `FacetFailed` only when every candidate failed, exactly once | `pick` | `facet_failed_only_once_every_candidate_failed`, `a_failing_decode_fails_the_stream_facets`, `a_kind_without_providers_fails` |
| Latest wins; superseded job cancelled and silent | `Lanes::submit_interactive` + locked emit | `a_newer_request_supersedes_and_cancels_the_running_one`, `returning_to_a_superseded_file_runs_it_again_and_drops_the_one_between` |
| An identical request keeps the running job | keep rule | `a_request_identical_to_the_running_one_keeps_it` |
| Cache hit runs no provider | cache step | `a_cache_hit_runs_no_provider` |
| Key includes size, mtime, provider version | `FileStamp`, `FacetKey` | `a_new_mtime_misses_the_cache`, `a_new_size_misses_the_cache`, `a_provider_version_bump_misses_the_cache` |
| LRU eviction by file | `LruFacetStore` | `cache::tests::evicts_the_least_recently_used_file` |
| Misconfigured registry rejected | `RegistryBuilder::build` | `a_misconfigured_registry_is_rejected` |
| A file analyzer picked for two kinds runs once | grouping in `run_files` | `a_file_analyzer_picked_for_two_facets_runs_once` |
| A panicking provider fails only itself | `guarded` (`catch_unwind`) | `a_panicking_provider_counts_as_failed` |
| Background behind Interactive, preempted, cancellable | `Lanes` | `background_requests_wait_behind_interactive_ones`, `an_interactive_request_preempts_running_background_work`, `cancel_background_drops_queued_background_work` |

## Deviations and interpretations

- **Keep rule.** A request identical to the running one is kept only while that job is not
  cancelled and still owes a facet. `Running.owed` is updated under the lock together with each
  emit. Without this, a repeat request that arrived between a job's last event and its cleanup
  was swallowed. The cache tests caught that race.
- **Cancelled jobs still cache** what finished providers produced. The cache tests caught the
  earlier version dropping those results.
- **Head of the selection.** Only the first usable id of a `select` result runs per ask. Fallback
  comes from re-asking after a failure (ADR-0007 step 5). Ids the policy returns that are not
  live candidates are ignored with a warning.
- **One decode per round, not per request.** If a stream analyzer fails and the policy picks
  another stream analyzer, that fallback costs a second decode.
- **Background lane.** The lane is a FIFO queue with no duplicates, run only when no Interactive
  request is pending, and preempted (cancelled and requeued at the front) by an Interactive request.
  `cancel_background` clears the queue and cancels a running background job. T16's library supplies
  Complete-only tempo work in bounded chunks.
- `Engine::with_store` and `Engine::with_tempo_store` are public composition APIs. The latter keeps
  peaks/properties in the local LRU and routes tempo to the injected persistent `FacetStore`.

## Known gaps

- Failures are not cached, so a failing first-listed provider runs again on every request
  before its fallback.
- Analysis always decodes the whole file (`range: None`).
- Dropping `Engine` joins the worker, so a provider that ignores `CancelToken` blocks the drop.
- A panic inside `Analyzer::process` surfaces through the decode call and is attributed to the
  decoder. The next decoder is then tried, with fresh analyzers.
- The wake function runs while the lanes lock is held. That is safe under its contract ("must
  not call back into the core").

## Contract requests

1. Resolved in sb-core: a facet the policy skips is reported as `FacetFailed`.
2. **Confidence has no source.** What: `Provenance.confidence` exists, but no provider role can
   report one (`Analyzer::finish` and `FileAnalyzer::analyze` return bare `FacetValue`s). Why:
   tempo and key estimates (post-MVP) need it. Local workaround: always `None`.
3. Resolved in sb-core: `Analyzer::version` is gone; `ProviderInfo.version` is the only version.

## New dependencies

None. The crate uses `sb-core`, `lru` and `log`. `crossbeam-channel` stays declared but unused,
because the lanes use a `Mutex` + `Condvar`. T8 may drop it.

## T16: persistent facets and extraction races

- `FacetFile::read(path, optional_root)` stats the file and lexically strips the browse root. A miss
  outside the root, a non-file, or unavailable mtime bypasses caching rather than guessing identity.
- `TieredFacetStore` routes only `FacetKind::Tempo` to the persistent store. Cache read/write failures
  are logged and treated as a miss/write failure, not a fatal analysis error. Every `Ok(Facet)` is
  cached with its confidence, including completed tempo estimates below 0.1 (ADR-0033); genuine
  provider errors remain retryable and are not negatively cached.
- Provider-failure warnings include the request's full path, so a genuine tempo error such as
  `tempo failed for Tempo on /lib/kick.wav: no onsets to detect a tempo from: …` identifies the file
  in the logfile. Completed low-confidence estimates no longer emit provider-failure warnings.
- The planner re-stats before every cache read, cache emission, and provider emission. A changed stamp
  restarts the whole request with fresh owed/known state, so old provider results and cache hits cannot
  leak into later rounds. At most three restarts are allowed; exhaustion emits `file keeps changing`
  only for remaining unsuccessful kinds, never for a kind already reported by an earlier attempt.
  Successful results are cached under the unchanged stamp.
- Background dedupe uses a `HashSet` alongside the FIFO, keeping submission O(1) on large libraries;
  membership is removed on pop and cleared on cancellation, including interactive requeue.
  `Analysis::background_idle()` reports whether that FIFO and the running request are empty of
  Background work, including cancellation cleanup; Interactive requests and queued Interactive work
  do not count. `Analysis::background_pending()` counts queued/running Background requests without
  cancellation requested, so `submitted - pending` reports settled progress without counting
  Interactive work or double-counting a superseded attempt and its requeue.
- Tests prove a second engine hits a shared store with zero provider calls, including a completed
  low-confidence tempo facet; provider-version bumps miss, root relocation preserves a relative hit,
  and changes during both provider execution and cache reads emit only fresh results. A continuously
  changing file stops after three restarts before later background work proceeds, neither restart
  exhaustion nor clean post-restart settlement fails an already-reported kind, background-idle
  tracking ignores Interactive work while covering running and queued Background requests, and
  provider-failure log formatting includes the file path using a genuine retryable error. Pending
  counts cover running/queued work, Interactive exclusion, failure cleanup, and preemption without
  double-counting. The targeted suite passes 51 tests.

## T17: facet request priority

- `Reporter` carries the running request's `Priority`, and every `FacetReady` includes it alongside
  the existing provider provenance. Cache hits and fresh provider results therefore have the same
  lane identity; `FacetFailed` is unchanged. The fake analyzer emits the same field, allowing app
  tests to prove folder aggregates exclude Interactive readings.
- A real-engine regression requests tempo in both lanes and checks every emitted event's priority.
- `Reporter::emit` holds the lane lock through the event-sink call, making `cancel_background` an
  emission barrier for generation fences. A gated running-Background regression proves cancellation
  suppresses all later facet events; the targeted suite passes 53 tests.
