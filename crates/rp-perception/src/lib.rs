//! Turns raw accessibility + DOM snapshots into the page text the agent reads.
//!
//! Pure code: no I/O, no tokio, no CDP types. `rp-browser` converts CDP responses into a
//! [`RawSnapshot`]; this crate filters what is rendered and visible, assigns stable element
//! references and serializes them in the `read_page` format of the browser toolset:
//!
//! ```text
//! link "Trang chủ" [ref_1]
//! searchbox "Tìm kiếm sản phẩm" [ref_2] value=""
//! button "Tìm" [ref_3]
//! ```

pub mod find;
pub mod normalize;
pub mod raw;
pub mod refs;
pub mod serialize;
pub mod tree;

pub use find::find;
pub use raw::{RawAxNode, RawDomNode, RawSnapshot, Rect, Viewport};
pub use refs::RefRegistry;
pub use serialize::{MAX_OUTPUT_CHARS, ReadOptions, read_page};
pub use tree::{Element, PageTree};
