//! Agent memory.
//!
//! - [`working`]: what the agent learns during one task (`save_finding`), kept outside the
//!   conversation so it survives context clearing and compaction.
//! - [`episodic`]: site hints learned from earlier runs, per domain, with a confidence and an
//!   expiry date, stored in a JSON file.
//! - [`hints`]: how hints are shown to the model: as untrusted data, never as instructions.
//! - [`semantic`]: texts found again by meaning, such as findings of earlier research, with
//!   embeddings from [`embed`].

pub mod embed;
pub mod episodic;
pub mod hints;
pub mod semantic;
pub mod working;

pub use embed::{EmbedError, Embedder, HashEmbedder};
pub use episodic::{HintStore, MemoryError, SiteHint, domain_of};
pub use hints::render_hints;
pub use semantic::{Doc, FlatIndex, Hit, SemanticError, SemanticStore, VectorIndex};
pub use working::{Finding, WorkingMemory};
