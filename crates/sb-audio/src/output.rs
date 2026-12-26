//! The output-engine seam (ADR-0039): the deck pumps blocks into a [`BlockOutput`], and
//! output engines (GstOutput, PipeWireOutput) implement it plus the worker-facing
//! [`OutputEngine`] operations. Keeping this seam output-agnostic lets the deck, feed and
//! worker machinery stay unchanged when the output engine changes.

use gstreamer_app as gst_app;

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

/// The worker-facing side of the seam: the operations the worker needs whatever the
/// engine. An engine that pumps from its own output thread returns `None` from
/// [`OutputEngine::block_output`] and [`OutputEngine::decoder_src`]; every pump then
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

    /// The block sink for worker- and decoder-thread pumps; `None` when the engine pumps
    /// only from its own thread.
    fn block_output(&mut self) -> Option<&mut dyn BlockOutput>;

    /// The appsrc decoder-thread pumps push into; `None` when the engine pumps itself.
    fn decoder_src(&self) -> Option<gst_app::AppSrc>;

    /// Signals the end of the feed. Returns true when playback completion arrives as an
    /// output message (the Gst Eos); false when the engine reports heard frames only and
    /// hearing the tail end is itself the completion.
    fn end_of_stream(&mut self) -> bool;
}
