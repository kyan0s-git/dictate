//! Alignment and formatting (SPEC §5.6).

pub mod edit;
pub mod normalize;
pub mod speakers;

pub use edit::{align_words, AlignOp};
pub use speakers::{
    assign_speakers, build_segments, unweave_overlaps, SegmentationOptions, SpeakerTurn,
};
