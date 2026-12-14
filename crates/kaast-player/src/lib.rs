//! Player dello spettatore: riceve dall'host, decodifica (video in GPU quando possibile)
//! e riproduce audio e video sincronizzati in una finestra.
//!
//! - [`pipeline`]: thread di rete e decodifica, code e statistiche;
//! - [`audio_out`]: uscita audio, che fa anche da orologio;
//! - [`window`]: finestra con il video, disegnato con wgpu.

pub mod audio_out;
pub mod pipeline;
pub mod window;

pub use pipeline::{Pipeline, PipelineStats};
