//! The output-engine seam (ADR-0039): the deck pumps blocks into a [`BlockOutput`], and
//! output engines (PipeWireOutput, FakeOutput) implement it plus the worker-facing
//! [`OutputEngine`] operations. Keeping this seam output-agnostic lets the deck, feed and
//! worker machinery stay unchanged when the output engine changes, and lets a build compile
//! any subset of the engines.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

#[cfg(feature = "pipewire-output")]
use crate::output_devices::OutputRoute;

/// The atomics an output engine publishes through, handed to the player together: the
/// heard playhead `position()` reads, and the measured playhead-to-speaker latency in
/// microseconds (ADR-0053) `Player::output_latency` reads.
pub(crate) struct Publications {
    pub heard: Arc<AtomicU64>,
    pub output_latency: Arc<AtomicU64>,
}

/// The sink side of the seam: what the deck pumps blocks into.
pub(crate) trait BlockOutput {
    /// Bytes currently queued in the output; the pump tops up to the target level.
    fn level_bytes(&self) -> u64;

    /// How full the pump tops the output up to. `deck_lead` is the deck's own lead; an
    /// engine that pulls blocks on its own schedule (PipeWire's process callback) answers
    /// its buffer capacity instead, so one pump fills exactly one buffer.
    fn target_level_bytes(&self, deck_lead: u64) -> u64;

    /// Push one block of interleaved f32 frames at output-timeline frame `out_frame`.
    /// Returns false when the output refused the block (full, flushing, stopped).
    fn push_block(&mut self, out_frame: u64, frames: u64, rate: u32, samples: &[f32]) -> bool;
}

/// The decoder thread's handle to an engine's block sink: shared and lockable, and
/// cloneable because a fallback decode builds a second sink around the same output.
pub(crate) type DecoderOutput = Arc<Mutex<dyn BlockOutput + Send>>;

/// The worker-facing side of the seam: the operations the worker needs whatever the
/// engine. An engine that pumps from its own output thread returns `None` from
/// [`OutputEngine::block_output`] and [`OutputEngine::decoder_output`]; every pump then
/// happens in the engine's own thread. `Send` because the worker owns the engine on its
/// own thread.
pub(crate) trait OutputEngine: Send {
    /// Starts the output timeline at 0 on `rate`/`channels`, topping up to `lead_bytes`.
    fn start(&mut self, rate: u32, channels: u16, lead_bytes: u64, play: bool) -> bool;

    /// Pauses or resumes the output.
    fn set_playing(&mut self, play: bool) -> bool;

    /// Restarts the output timeline at 0, moving the feed to the deck's flush target.
    fn flush(&mut self) -> bool;

    /// Output frames heard so far on this timeline; audio sinks compensate for device
    /// latency.
    fn heard_frames(&self, rate: u32) -> Option<u64>;

    /// Stops output and invalidates every message posted so far.
    fn stop(&mut self);

    /// Bumped by `stop`, so every output message from before is recognisably stale.
    fn epoch(&self) -> u64;

    /// The block sink for worker-thread pumps; `None` when the engine pumps only from its
    /// own thread.
    fn block_output(&mut self) -> Option<&mut dyn BlockOutput>;

    /// The block sink the decoder thread pumps into after each append; `None` when the
    /// engine pumps only from its own thread.
    fn decoder_output(&self) -> Option<DecoderOutput>;

    /// Signals the end of the feed. Returns true when playback completion arrives as an
    /// output message from the engine; false when the engine reports heard frames only and
    /// hearing the tail end is itself the completion.
    fn end_of_stream(&mut self) -> bool;

    /// Selects the output route (ADR-0052): which output device and channel pair the
    /// stream plays to. [`OutputRoute::default`] restores the default routing. Applied
    /// immediately, in every worker phase, so the next start uses it too. A mid-playback
    /// switch must keep the deck timeline continuous: heard frames stay monotonic and the
    /// playhead does not jump. Only the PipeWire engine routes outputs.
    #[cfg(feature = "pipewire-output")]
    fn select_output(&mut self, route: OutputRoute) -> bool;
}
