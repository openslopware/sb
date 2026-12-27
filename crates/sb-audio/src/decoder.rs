//! The decode stage: one `sb-decode` call per load, on its own thread, appending into the deck
//! (ADR-0038). The worker stays responsive to transport commands while the decode runs; the sink
//! appends under the deck lock and pumps the output, exactly as the old appsink callbacks did.
//! Dropping the handle cancels the decode and joins the thread, so a replaced load's thread is
//! always stopped before the deck changes hands.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use sb_core::{AudioProps, AudioSpec, BlockSink, CancelToken, DecodeError};

use crate::deck::{self, Deck};
use crate::output::DecoderOutput;
use crate::worker::Msg;

/// A running decode: cancel + join on drop.
pub(crate) struct DecoderHandle {
    cancel: CancelToken,
    thread: Option<JoinHandle<()>>,
}

impl DecoderHandle {
    fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for DecoderHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts decoding `path` at the source rate and channel count into the deck, trying `primary`
/// first and `fallback` when the primary fails before its first block (ADR-0038: the pure-Rust
/// backend leads; the fallback slot stays for a future second backend — ADR-0045 retired the
/// GStreamer one, so none is compiled today). A failure after the first
/// block is reported as-is: the worker may already have opened the output on that format.
/// `DecoderFormat` and `DecoderDone` report progress to the worker, tagged with `generation`.
/// `out` is the block sink the decode thread pumps into after each append; `None` when the
/// output engine pumps itself (PipeWire), and the decode thread only appends.
pub(crate) fn start(
    path: &Path,
    generation: u64,
    deck: Arc<Mutex<Deck>>,
    out: Option<DecoderOutput>,
    tx: Sender<Msg>,
    primary: &sb_decode::Engine,
    fallback: Option<&sb_decode::Engine>,
) -> Result<DecoderHandle, String> {
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let path: PathBuf = path.to_owned();
    let primary = primary.clone();
    let fallback = fallback.cloned();
    let thread = std::thread::Builder::new()
        .name("sb-audio-decode".into())
        .spawn(move || {
            let mut sink = DeckSink::new(generation, deck.clone(), out.clone(), tx.clone());
            let first = primary.decode(&path, &[AudioSpec::NATIVE], None, &mut sink, &token);
            let result = match first {
                Err(e)
                    if !matches!(e, DecodeError::Cancelled)
                        && !sink.begun
                        && fallback.is_some() =>
                {
                    log::warn!(
                        "{}: primary decoder failed ({e}); trying the fallback",
                        path.display()
                    );
                    let mut sink = DeckSink::new(generation, deck, out, tx.clone());
                    fallback.expect("checked above").decode(
                        &path,
                        &[AudioSpec::NATIVE],
                        None,
                        &mut sink,
                        &token,
                    )
                }
                other => other,
            };
            match result {
                Ok(_) => {
                    let _ = tx.send(Msg::DecoderDone {
                        generation,
                        result: Ok(()),
                    });
                }
                // Cancelled means a newer load replaced this one; it has moved on.
                Err(DecodeError::Cancelled) => {}
                Err(e) => {
                    let _ = tx.send(Msg::DecoderDone {
                        generation,
                        result: Err(e.to_string()),
                    });
                }
            }
        })
        .map_err(|e| format!("cannot start the decoder thread: {e}"))?;
    Ok(DecoderHandle {
        cancel,
        thread: Some(thread),
    })
}

/// Appends decoded blocks to the deck and pumps the output, on the decoder thread.
struct DeckSink {
    generation: u64,
    deck: Arc<Mutex<Deck>>,
    /// The block sink pumped into after each append; `None` when the output engine pumps
    /// itself from its own thread.
    out: Option<DecoderOutput>,
    tx: Sender<Msg>,
    rate: u32,
    channels: u16,
    /// `begin` was called: the worker may have opened the output on this format.
    begun: bool,
}

impl DeckSink {
    fn new(
        generation: u64,
        deck: Arc<Mutex<Deck>>,
        out: Option<DecoderOutput>,
        tx: Sender<Msg>,
    ) -> Self {
        Self {
            generation,
            deck,
            out,
            tx,
            rate: 0,
            channels: 0,
            begun: false,
        }
    }
}

impl BlockSink for DeckSink {
    fn begin(&mut self, props: &AudioProps) {
        self.begun = true;
        self.rate = props.sample_rate;
        self.channels = props.channels;
        let _ = self.tx.send(Msg::DecoderFormat {
            generation: self.generation,
            rate: props.sample_rate,
            channels: props.channels,
            estimate: props.frames,
        });
    }

    fn block(&mut self, _spec: usize, data: &[f32]) {
        if self.channels == 0 {
            return;
        }
        let mut deck = deck::lock(&self.deck);
        if deck.generation != self.generation {
            return;
        }
        deck.append(self.rate, self.channels, data.iter().copied());
        if deck.live
            && let Some(out) = &self.out
        {
            let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
            deck.pump(&mut *out);
        }
    }
}
