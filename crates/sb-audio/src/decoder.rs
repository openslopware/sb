//! The decode stage: one `sb-decode` call per load, on its own thread, appending into the deck
//! (ADR-0038). The worker stays responsive to transport commands while the decode runs; the sink
//! appends under the deck lock and pumps the output, exactly as the old appsink callbacks did.
//! Dropping the handle cancels the decode and joins the thread, so a replaced load's thread is
//! always stopped before the deck changes hands.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use gstreamer_app as gst_app;
use sb_core::{AudioProps, AudioSpec, BlockSink, CancelToken, DecodeError};

use crate::deck::{self, Deck};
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

/// Starts decoding `path` at the source rate and channel count into the deck. `DecoderFormat`
/// and `DecoderDone` report progress to the worker, tagged with `generation`.
pub(crate) fn start(
    path: &Path,
    generation: u64,
    deck: Arc<Mutex<Deck>>,
    src: gst_app::AppSrc,
    tx: Sender<Msg>,
    engine: &sb_decode::Engine,
) -> Result<DecoderHandle, String> {
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let path: PathBuf = path.to_owned();
    let engine = engine.clone();
    let thread = std::thread::Builder::new()
        .name("sb-audio-decode".into())
        .spawn(move || {
            let mut sink = DeckSink {
                generation,
                deck,
                src,
                tx: tx.clone(),
                rate: 0,
                channels: 0,
            };
            match engine.decode(&path, &[AudioSpec::NATIVE], None, &mut sink, &token) {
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
    src: gst_app::AppSrc,
    tx: Sender<Msg>,
    rate: u32,
    channels: u16,
}

impl BlockSink for DeckSink {
    fn begin(&mut self, props: &AudioProps) {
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
        if deck.live {
            deck.pump(&self.src);
        }
    }
}
