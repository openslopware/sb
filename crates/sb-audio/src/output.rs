//! The output-engine seam (ADR-0039): the deck pumps blocks into a [`BlockOutput`], and
//! output engines (GstOutput today, PipeWireOutput next) implement it plus the
//! worker-facing operations. Keeping this seam output-agnostic lets the deck, feed and
//! worker machinery stay unchanged when the output engine changes.

/// The sink side of the seam: what the deck pumps blocks into.
pub(crate) trait BlockOutput {
    /// Bytes currently queued in the output; the pump tops up to the deck's lead.
    fn level_bytes(&self) -> u64;

    /// Push one block of interleaved f32 frames at output-timeline frame `out_frame`.
    /// Returns false when the output refused the block (full, flushing, stopped).
    fn push_block(&mut self, out_frame: u64, frames: u64, rate: u32, samples: &[f32]) -> bool;
}
