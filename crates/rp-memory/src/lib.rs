//! Agent memory.
//!
//! - [`working`]: what the agent learns during one task (`save_finding`), kept outside the
//!   conversation so it survives context clearing and compaction.
//! - [`episodic`]: site hints learned from earlier runs, per domain, with a confidence and an
//!   expiry date, stored in a JSON file.
//! - [`hints`]: how hints are shown to the model: as untrusted data, never as instructions.

pub mod episodic;
pub mod hints;
pub mod working;

pub use episodic::{HintStore, MemoryError, SiteHint, domain_of};
pub use hints::render_hints;
pub use working::{Finding, WorkingMemory};
