//! Tempo facet persistence inside the root-bound snapshot database (ADR-0032).

use super::*;

const FACET_TEMPO: i64 = 2;
const BASIS_SIGNAL: i64 = 0;
const BASIS_NAME: i64 = 1;
/// The tempo map blob format (ADR-0056): a format tag, then a span count, then variable-length
/// span records. Format 1 was the pre-ADR-0056 fixed 25-byte record layout, which carried no
/// tag; readers reject anything but the current format loudly instead of misparsing it. Facet
/// rows are keyed by provider version, so the analyzer's version bump already makes old-format
/// rows unreachable — the tag guards foreign or hand-written rows.
const TEMPO_MAP_FORMAT: u8 = 2;
/// format (1) + span count (4).
const TEMPO_MAP_HEADER: usize = 5;
/// start (8) + bpm (4) + confidence (4) + grid tag (1): the shortest span record.
const TEMPO_SPAN_MIN_BYTES: usize = 17;
/// offset (4) + confidence (4) per stored grid.
const TEMPO_GRID_BYTES: usize = 8;

fn validate_key(key: &FacetKey) -> Result<(), IndexStoreError> {
    if key.provider.is_empty() || key.version.is_empty() {
        return Err(IndexStoreError::Corrupt(
            "facet provider and version must not be empty".into(),
        ));
    }
    Ok(())
}

fn validate_file(file: &FacetFile) -> Result<(), IndexStoreError> {
    validate_relative(&file.path, false)?;
    file.stamp.validate()
}

fn facet_stamp(file: &FacetFile) -> Result<Option<(i64, i64, i64)>, IndexStoreError> {
    let (seconds, nanos) = stamp_parts(&file.stamp)?;
    match (seconds, nanos) {
        (Some(seconds), Some(nanos)) => Ok(Some((
            as_i64(file.stamp.size, "facet file size")?,
            seconds,
            nanos,
        ))),
        _ => Ok(None),
    }
}

/// Whether a stored `(size, seconds, nanos)` stamp still describes the file. Copy tools and some
/// filesystems drop the sub-second part of modification times, so a time without one matches any
/// time within the same second; two precise times must match exactly (ADR-0028).
fn stamps_match(stored: (i64, i64, i64), current: (i64, i64, i64)) -> bool {
    let (size, seconds, nanos) = stored;
    let (current_size, current_seconds, current_nanos) = current;
    size == current_size
        && seconds == current_seconds
        && (nanos == current_nanos || nanos == 0 || current_nanos == 0)
}

fn validate_bpm(bpm: f32) -> Result<(), IndexStoreError> {
    if !bpm.is_finite() || bpm <= 0.0 {
        return Err(IndexStoreError::Corrupt(format!("invalid BPM {bpm}")));
    }
    Ok(())
}

fn validate_confidence(confidence: Option<f32>) -> Result<(), IndexStoreError> {
    if confidence.is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value)) {
        return Err(IndexStoreError::Corrupt(format!(
            "invalid facet confidence {confidence:?}"
        )));
    }
    Ok(())
}

fn validate_beat_offset(offset: f32) -> Result<(), IndexStoreError> {
    if !offset.is_finite() || offset < 0.0 {
        return Err(IndexStoreError::Corrupt(format!(
            "invalid beat offset {offset}"
        )));
    }
    Ok(())
}

fn basis_code(basis: Basis) -> i64 {
    match basis {
        Basis::Signal => BASIS_SIGNAL,
        Basis::Name => BASIS_NAME,
    }
}

fn decode_basis(code: i64) -> Result<Basis, IndexStoreError> {
    match code {
        BASIS_SIGNAL => Ok(Basis::Signal),
        BASIS_NAME => Ok(Basis::Name),
        other => Err(IndexStoreError::Corrupt(format!(
            "unknown tempo basis {other}"
        ))),
    }
}

fn encode_tempo_map(map: Option<&TempoMap>) -> Result<Option<Vec<u8>>, IndexStoreError> {
    let Some(map) = map else {
        return Ok(None);
    };
    let count = u32::try_from(map.spans.len())
        .map_err(|_| IndexStoreError::Corrupt("too many tempo spans".into()))?;
    let mut bytes = Vec::with_capacity(TEMPO_MAP_HEADER + map.spans.len() * 26);
    bytes.push(TEMPO_MAP_FORMAT);
    bytes.extend_from_slice(&count.to_le_bytes());
    let mut previous = None;
    for (index, span) in map.spans.iter().enumerate() {
        if (index == 0 && span.start != 0) || previous.is_some_and(|start| span.start <= start) {
            return Err(IndexStoreError::Corrupt(
                "tempo spans must start at zero and increase strictly".into(),
            ));
        }
        validate_bpm(span.bpm)?;
        validate_confidence(Some(span.confidence))?;
        bytes.extend_from_slice(&span.start.to_le_bytes());
        bytes.extend_from_slice(&span.bpm.to_le_bytes());
        bytes.extend_from_slice(&span.confidence.to_le_bytes());
        match (span.beat, span.candidates.is_empty()) {
            (None, true) => bytes.push(0),
            (Some(beat), true) => {
                validate_beat_offset(beat.offset)?;
                validate_confidence(Some(beat.confidence))?;
                bytes.push(1);
                bytes.extend_from_slice(&beat.offset.to_le_bytes());
                bytes.extend_from_slice(&beat.confidence.to_le_bytes());
            }
            (Some(beat), false) => {
                // The contract invariant (ADR-0056): the primary grid is the first candidate.
                if span.candidates[0] != beat {
                    return Err(IndexStoreError::Corrupt(
                        "tempo span beat disagrees with its first candidate".into(),
                    ));
                }
                let n = u8::try_from(span.candidates.len())
                    .map_err(|_| IndexStoreError::Corrupt("too many beat candidates".into()))?;
                bytes.push(2);
                bytes.push(n);
                for candidate in &span.candidates {
                    validate_beat_offset(candidate.offset)?;
                    validate_confidence(Some(candidate.confidence))?;
                    bytes.extend_from_slice(&candidate.offset.to_le_bytes());
                    bytes.extend_from_slice(&candidate.confidence.to_le_bytes());
                }
            }
            (None, false) => {
                return Err(IndexStoreError::Corrupt(
                    "tempo span candidates without a primary grid".into(),
                ));
            }
        }
        previous = Some(span.start);
    }
    Ok(Some(bytes))
}

/// Reads `n` bytes at the cursor, advancing it; `None` when the blob ends early.
fn take<'a>(bytes: &'a [u8], cursor: &mut usize, n: usize) -> Option<&'a [u8]> {
    let end = cursor.checked_add(n)?;
    let slice = bytes.get(*cursor..end)?;
    *cursor = end;
    Some(slice)
}

fn decode_tempo_map(bytes: Option<Vec<u8>>) -> Result<Option<Arc<TempoMap>>, IndexStoreError> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    if bytes.len() < TEMPO_MAP_HEADER || bytes[0] != TEMPO_MAP_FORMAT {
        return Err(IndexStoreError::Corrupt(format!(
            "unsupported tempo map format {}",
            bytes.first().copied().unwrap_or(u8::MAX)
        )));
    }
    let count = u32::from_le_bytes(bytes[1..5].try_into().unwrap()) as usize;
    if count > (bytes.len() - TEMPO_MAP_HEADER) / TEMPO_SPAN_MIN_BYTES {
        return Err(IndexStoreError::Corrupt(
            "tempo map span count does not match its byte length".into(),
        ));
    }
    let mut spans = Vec::with_capacity(count);
    let mut previous = None;
    let mut cursor = TEMPO_MAP_HEADER;
    for index in 0..count {
        let Some(head) = take(&bytes, &mut cursor, TEMPO_SPAN_MIN_BYTES) else {
            return Err(IndexStoreError::Corrupt(
                "invalid tempo map byte length".into(),
            ));
        };
        let start = u64::from_le_bytes(head[..8].try_into().unwrap());
        let bpm = f32::from_le_bytes(head[8..12].try_into().unwrap());
        let confidence = f32::from_le_bytes(head[12..16].try_into().unwrap());
        let (beat, candidates) = match head[16] {
            0 => (None, Vec::new()),
            1 => {
                let Some(grid) = take(&bytes, &mut cursor, TEMPO_GRID_BYTES) else {
                    return Err(IndexStoreError::Corrupt(
                        "invalid tempo map byte length".into(),
                    ));
                };
                let offset = f32::from_le_bytes(grid[..4].try_into().unwrap());
                let confidence = f32::from_le_bytes(grid[4..8].try_into().unwrap());
                validate_beat_offset(offset)?;
                validate_confidence(Some(confidence))?;
                (Some(BeatPhase { offset, confidence }), Vec::new())
            }
            2 => {
                let Some(&n) = take(&bytes, &mut cursor, 1).and_then(|b| b.first()) else {
                    return Err(IndexStoreError::Corrupt(
                        "invalid tempo map byte length".into(),
                    ));
                };
                if n == 0 {
                    return Err(IndexStoreError::Corrupt(
                        "tempo map candidate set is empty".into(),
                    ));
                }
                let Some(grids) = take(&bytes, &mut cursor, usize::from(n) * TEMPO_GRID_BYTES)
                else {
                    return Err(IndexStoreError::Corrupt(
                        "invalid tempo map byte length".into(),
                    ));
                };
                let mut candidates = Vec::with_capacity(usize::from(n));
                for chunk in grids.as_chunks::<TEMPO_GRID_BYTES>().0 {
                    let offset = f32::from_le_bytes(chunk[..4].try_into().unwrap());
                    let confidence = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
                    validate_beat_offset(offset)?;
                    validate_confidence(Some(confidence))?;
                    candidates.push(BeatPhase { offset, confidence });
                }
                // The primary grid is the first candidate (ADR-0056).
                (candidates.first().copied(), candidates)
            }
            other => {
                return Err(IndexStoreError::Corrupt(format!(
                    "unknown beat tag {other}"
                )));
            }
        };
        if (index == 0 && start != 0) || previous.is_some_and(|previous| start <= previous) {
            return Err(IndexStoreError::Corrupt(
                "tempo spans must start at zero and increase strictly".into(),
            ));
        }
        validate_bpm(bpm)?;
        validate_confidence(Some(confidence))?;
        spans.push(TempoSpan {
            start,
            bpm,
            confidence,
            beat,
            candidates,
        });
        previous = Some(start);
    }
    if cursor != bytes.len() {
        return Err(IndexStoreError::Corrupt(
            "tempo map has trailing bytes".into(),
        ));
    }
    Ok(Some(Arc::new(TempoMap { spans })))
}

impl SqliteIndexStore {
    fn current_facet_generation(&self) -> Result<i64, IndexStoreError> {
        as_i64(
            self.facet_generation.load(Ordering::SeqCst),
            "facet generation",
        )
    }
}

impl FacetStore for SqliteIndexStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        validate_file(file)?;
        validate_key(key)?;
        let expected = facet_stamp(file)?;
        if key.kind != sb_core::FacetKind::Tempo || expected.is_none() {
            return Ok(None);
        }
        let expected = expected.unwrap();
        let generation = self.current_facet_generation()?;
        let result = (|| {
            let conn = self.lock();
            let path = os_str_bytes(file.path.as_os_str());
            let identity = params![
                path.as_ref(),
                key.provider.as_str(),
                key.version.as_str(),
                FACET_TEMPO,
                generation
            ];
            let row = conn
                .query_row(
                    "SELECT size, mtime_secs, mtime_nanos, bpm, basis, confidence, tempo_map
                     FROM facets
                     WHERE path = ?1 AND provider = ?2 AND version = ?3 AND kind = ?4
                       AND generation = ?5",
                    identity,
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, f32>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, Option<f32>>(5)?,
                            row.get::<_, Option<Vec<u8>>>(6)?,
                        ))
                    },
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some((size, seconds, nanos, bpm, basis, confidence, map)) = row else {
                return Ok(None);
            };
            if !stamps_match((size, seconds, nanos), expected) {
                return Ok(None);
            }
            let decoded = (|| -> Result<Facet, IndexStoreError> {
                validate_bpm(bpm)?;
                validate_confidence(confidence)?;
                Ok(Facet {
                    value: FacetValue::Tempo(Tempo {
                        bpm,
                        basis: decode_basis(basis)?,
                        map: decode_tempo_map(map)?,
                    }),
                    confidence,
                })
            })();
            match decoded {
                Ok(facet) => Ok(Some(facet)),
                Err(error) => {
                    log::warn!(
                        "ignoring invalid stored tempo facet for {}: {error}",
                        file.path.display()
                    );
                    conn.execute(
                        "DELETE FROM facets
                         WHERE path = ?1 AND provider = ?2 AND version = ?3 AND kind = ?4
                           AND generation = ?5",
                        identity,
                    )
                    .map_err(sqlite_err)?;
                    Ok(None)
                }
            }
        })();
        if result.is_err() {
            self.mark_unavailable();
        }
        result
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        validate_file(file)?;
        validate_key(&key)?;
        if key.kind != sb_core::FacetKind::Tempo {
            return Ok(());
        }
        let FacetValue::Tempo(tempo) = &facet.value else {
            return Err(IndexStoreError::Corrupt(
                "tempo facet key holds a different value kind".into(),
            ));
        };
        validate_bpm(tempo.bpm)?;
        validate_confidence(facet.confidence)?;
        let map = encode_tempo_map(tempo.map.as_deref())?;
        let Some((size, seconds, nanos)) = facet_stamp(file)? else {
            return Ok(());
        };
        let basis = basis_code(tempo.basis);
        let generation = self.current_facet_generation()?;
        let result = (|| {
            let conn = self.lock();
            let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
            let path = os_str_bytes(file.path.as_os_str());
            let identity = params![
                path.as_ref(),
                key.provider.as_str(),
                key.version.as_str(),
                FACET_TEMPO,
                generation
            ];
            // Once a fresh value exists, older reindex generations are unreachable garbage.
            tx.execute(
                "DELETE FROM facets
                 WHERE path = ?1 AND provider = ?2 AND version = ?3 AND kind = ?4
                   AND generation < ?5",
                identity,
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "INSERT OR REPLACE INTO facets
                 (path, provider, version, kind, generation, size, mtime_secs, mtime_nanos,
                  bpm, basis, confidence, tempo_map)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    os_str_bytes(file.path.as_os_str()).as_ref(),
                    key.provider.as_str(),
                    key.version.as_str(),
                    FACET_TEMPO,
                    generation,
                    size,
                    seconds,
                    nanos,
                    tempo.bpm,
                    basis,
                    facet.confidence,
                    map
                ],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)
        })();
        if result.is_err() {
            self.mark_unavailable();
        }
        result
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        // Advance the local fence before any I/O, then persist it before deleting. A persisted
        // fence keeps older rows unreachable after reopening even if deletion fails. If both meta
        // writes and the delete fail, only the current process is guaranteed to stay fenced.
        let previous = self
            .facet_generation
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
                current.checked_add(1)
            })
            .map_err(|_| IndexStoreError::Corrupt("facet generation overflow".into()))?;
        let next = previous + 1;
        let result = {
            // These are deliberately separate autocommit statements: a failed delete must not
            // roll back the fence. Attempt the delete even if the meta write fails; if it works,
            // old rows are gone even though the caller still sees the persistence failure.
            let floor = {
                let conn = self.lock();
                let first = meta_put_u64(&conn, META_FACET_GENERATION, next);
                if first.is_ok() {
                    first
                } else {
                    // A transient meta failure must not leave the next process without a fence.
                    // Success on retry makes the final state valid even though the delete below
                    // still decides whether this clear itself succeeds.
                    let retry = meta_put_u64(&conn, META_FACET_GENERATION, next);
                    if retry.is_ok() { Ok(()) } else { first }
                }
            };
            let delete = {
                let conn = self.lock();
                conn.execute("DELETE FROM facets", [])
                    .map_err(sqlite_err)
                    .map(|_| ())
            };
            match (floor, delete) {
                (Err(error), _) => Err(error),
                (Ok(()), Err(error)) => Err(error),
                (Ok(()), Ok(())) => Ok(()),
            }
        };
        if result.is_err() {
            self.mark_unavailable();
        }
        result
    }

    fn retain(&self, present: &HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        for path in present {
            validate_relative(path, false)?;
        }
        let result = (|| {
            let conn = self.lock();
            let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
            tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS present_facet_paths (path BLOB PRIMARY KEY);
                 DELETE FROM present_facet_paths;",
            )
            .map_err(sqlite_err)?;
            for path in present {
                tx.execute(
                    "INSERT INTO present_facet_paths (path) VALUES (?1)",
                    [os_str_bytes(path.as_os_str()).as_ref()],
                )
                .map_err(sqlite_err)?;
            }
            tx.execute(
                "DELETE FROM facets WHERE path NOT IN (SELECT path FROM present_facet_paths)",
                [],
            )
            .map_err(sqlite_err)?;
            tx.execute("DROP TABLE present_facet_paths", [])
                .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)
        })();
        if result.is_err() {
            self.mark_unavailable();
        }
        result
    }
}
