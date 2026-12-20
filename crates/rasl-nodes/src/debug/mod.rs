//! Nodes for testing and debugging graphs without hardware. A port of `nodes/debug/`.

pub mod console_sink;
pub mod sine_source;

pub use console_sink::ConsoleSinkNode;
pub use sine_source::SineSourceNode;
