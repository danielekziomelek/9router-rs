//! Protocol translation: `OpenAI` chat / Responses / Anthropic formats and
//! the ordered-JSON shaping the Zen gate fingerprints.
//!
//! Behavior is ported unit by unit under rust-anything (see
//! `docs/PORTING.md`). Zen/Kilo lane behavior comes from
//! [bansos-router-go](https://github.com/jamesandrs/bansos-router-go),
//! the device-verified implementation; the original
//! [9router-go](https://github.com/luqman-v1/9router-go) Zen free lane
//! does not work against the gate.

pub mod anthropic;
pub mod caller_tools;
pub mod dsml;
pub mod json_string;
pub mod ordered;
pub mod responses;
pub mod responses_endpoint;
pub mod sanitize;
pub mod stream;
pub mod value;
