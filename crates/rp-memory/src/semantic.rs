//! Semantic memory: texts found again by meaning (or, with [`HashEmbedder`], by shared
//! words), for example findings of earlier research.
//!
//! The index is flat and exact: every search compares the query with every stored vector.
//! At 384 dimensions that keeps a top-10 over 100 000 texts in a few milliseconds (release
//! build), without a native vector database. [`VectorIndex`] is the seam for one later.
//!
//! A store kept on disk is a folder with `meta.json` (model, texts, metadata) and
//! `vectors.f32` (little-endian floats). Vectors written by another model are discarded and
//! the texts embedded again on load.
//!
//! [`HashEmbedder`]: crate::embed::HashEmbedder

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::embed::{EmbedError, Embedder};

#[derive(Debug, thiserror::Error)]
pub enum SemanticError {
    #[error("semantic memory {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("semantic memory {path} is not valid: {reason}")]
    Corrupt { path: PathBuf, reason: String },
    #[error(transparent)]
    Embed(#[from] EmbedError),
    #[error("vector of length {got}, the index holds length {want}")]
    Dim { got: usize, want: usize },
}

/// Exact nearest-neighbour search by dot product (= cosine for unit vectors).
pub trait VectorIndex: Send + Sync {
    fn dim(&self) -> usize;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Appends a vector; it gets the next row number.
    fn push(&mut self, vector: &[f32]) -> Result<usize, SemanticError>;
    /// Replaces row `row` with the last row (row numbers of the last row change).
    fn swap_remove(&mut self, row: usize);
    fn replace(&mut self, row: usize, vector: &[f32]) -> Result<(), SemanticError>;
    /// The `k` best rows that pass `keep`, best first.
    fn search(&self, query: &[f32], k: usize, keep: &dyn Fn(usize) -> bool) -> Vec<(usize, f32)>;
}

/// All vectors in one contiguous buffer.
#[derive(Debug, Clone)]
pub struct FlatIndex {
    dim: usize,
    data: Vec<f32>,
}

impl FlatIndex {
    #[must_use]
    pub fn new(dim: usize) -> Self {
        Self {
            dim,
            data: Vec::new(),
        }
    }

    fn check(&self, v: &[f32]) -> Result<(), SemanticError> {
        if v.len() == self.dim {
            Ok(())
        } else {
            Err(SemanticError::Dim {
                got: v.len(),
                want: self.dim,
            })
        }
    }

    fn row(&self, i: usize) -> &[f32] {
        &self.data[i * self.dim..(i + 1) * self.dim]
    }

    fn raw(&self) -> &[f32] {
        &self.data
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Eight lanes so the compiler can vectorize the loop.
    let mut acc = [0.0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        for l in 0..8 {
            acc[l] += x[l] * y[l];
        }
    }
    let tail: f32 = ra.iter().zip(rb).map(|(x, y)| x * y).sum();
    acc.iter().sum::<f32>() + tail
}

/// A hit kept in a min-heap of size k (the worst hit on top).
#[derive(PartialEq)]
struct Scored(f32, usize);

impl Eq for Scored {}

impl PartialOrd for Scored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Scored {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed: the heap's top is the lowest score; on ties the later row goes first.
        other
            .0
            .total_cmp(&self.0)
            .then_with(|| self.1.cmp(&other.1))
    }
}

impl VectorIndex for FlatIndex {
    fn dim(&self) -> usize {
        self.dim
    }

    fn len(&self) -> usize {
        self.data.len() / self.dim.max(1)
    }

    fn push(&mut self, vector: &[f32]) -> Result<usize, SemanticError> {
        self.check(vector)?;
        self.data.extend_from_slice(vector);
        Ok(self.len() - 1)
    }

    fn swap_remove(&mut self, row: usize) {
        let n = self.len();
        if row >= n {
            return;
        }
        let last = n - 1;
        if row != last {
            let (head, tail) = self.data.split_at_mut(last * self.dim);
            head[row * self.dim..(row + 1) * self.dim].copy_from_slice(&tail[..self.dim]);
        }
        self.data.truncate(last * self.dim);
    }

    fn replace(&mut self, row: usize, vector: &[f32]) -> Result<(), SemanticError> {
        self.check(vector)?;
        if row < self.len() {
            self.data[row * self.dim..(row + 1) * self.dim].copy_from_slice(vector);
        }
        Ok(())
    }

    fn search(&self, query: &[f32], k: usize, keep: &dyn Fn(usize) -> bool) -> Vec<(usize, f32)> {
        if k == 0 || query.len() != self.dim {
            return Vec::new();
        }
        let mut heap: BinaryHeap<Scored> = BinaryHeap::with_capacity(k + 1);
        for i in 0..self.len() {
            let s = dot(self.row(i), query);
            if heap.len() == k && heap.peek().is_some_and(|w| s <= w.0) {
                continue;
            }
            if !keep(i) {
                continue;
            }
            heap.push(Scored(s, i));
            if heap.len() > k {
                heap.pop();
            }
        }
        let mut out: Vec<(usize, f32)> = heap.into_iter().map(|Scored(s, i)| (i, s)).collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out
    }
}

/// One remembered text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    pub id: String,
    pub text: String,
    /// Where it came from, such as a page URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Free labels for filtering, such as `task:<id>` or `kind:finding`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub created_at: u64,
}

impl Doc {
    #[must_use]
    pub fn new(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            source: None,
            tags: Vec::new(),
            created_at: 0,
        }
    }

    #[must_use]
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    #[must_use]
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    #[must_use]
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub doc: Doc,
    /// Cosine similarity, from -1 to 1.
    pub score: f32,
}

#[derive(Serialize, Deserialize)]
struct Meta {
    model: String,
    dim: usize,
    docs: Vec<Doc>,
}

const META: &str = "meta.json";
const VECTORS: &str = "vectors.f32";
/// Texts embedded per call when adding many at once.
const BATCH: usize = 256;

/// Texts with their vectors, searched by meaning.
pub struct SemanticStore {
    embedder: Arc<dyn Embedder>,
    index: FlatIndex,
    docs: Vec<Doc>,
    rows: HashMap<String, usize>,
    dir: Option<PathBuf>,
}

impl std::fmt::Debug for SemanticStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SemanticStore")
            .field("model", &self.embedder.name())
            .field("docs", &self.docs.len())
            .field("dir", &self.dir)
            .finish()
    }
}

impl SemanticStore {
    /// A store kept only in memory.
    #[must_use]
    pub fn in_memory(embedder: Arc<dyn Embedder>) -> Self {
        let dim = embedder.dim();
        Self {
            embedder,
            index: FlatIndex::new(dim),
            docs: Vec::new(),
            rows: HashMap::new(),
            dir: None,
        }
    }

    /// Opens the store in `dir`, or starts an empty one there. Call [`Self::save`] to write.
    pub fn open(
        dir: impl Into<PathBuf>,
        embedder: Arc<dyn Embedder>,
    ) -> Result<Self, SemanticError> {
        let dir = dir.into();
        let mut store = Self::in_memory(embedder);
        store.dir = Some(dir.clone());
        let meta_path = dir.join(META);
        let meta = match std::fs::read(&meta_path) {
            Ok(bytes) => {
                serde_json::from_slice::<Meta>(&bytes).map_err(|e| SemanticError::Corrupt {
                    path: meta_path.clone(),
                    reason: e.to_string(),
                })?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(store),
            Err(source) => {
                return Err(SemanticError::Io {
                    path: meta_path,
                    source,
                });
            }
        };
        let vec_path = dir.join(VECTORS);
        let same_model = meta.model == store.embedder.name() && meta.dim == store.embedder.dim();
        let vectors = if same_model {
            match std::fs::read(&vec_path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(source) => {
                    return Err(SemanticError::Io {
                        path: vec_path,
                        source,
                    });
                }
            }
        } else {
            None
        };
        match vectors {
            Some(bytes) if bytes.len() == meta.docs.len() * meta.dim * 4 => {
                store.index.data = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect();
                for (i, d) in meta.docs.iter().enumerate() {
                    store.rows.insert(d.id.clone(), i);
                }
                store.docs = meta.docs;
            }
            Some(_) => {
                return Err(SemanticError::Corrupt {
                    path: vec_path,
                    reason: "the vector file does not match the texts".into(),
                });
            }
            None => store.add(meta.docs)?,
        }
        Ok(store)
    }

    #[must_use]
    pub fn embedder(&self) -> &Arc<dyn Embedder> {
        &self.embedder
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Doc> {
        self.rows.get(id).map(|&i| &self.docs[i])
    }

    /// Adds texts, embedding them in batches. A text with an id already stored replaces it.
    pub fn add(&mut self, docs: Vec<Doc>) -> Result<(), SemanticError> {
        for batch in docs.chunks(BATCH) {
            let texts: Vec<&str> = batch.iter().map(|d| d.text.as_str()).collect();
            let vectors = self.embedder.embed_passages(&texts)?;
            for (doc, v) in batch.iter().zip(vectors) {
                if let Some(&row) = self.rows.get(&doc.id) {
                    self.index.replace(row, &v)?;
                    self.docs[row] = doc.clone();
                } else {
                    let row = self.index.push(&v)?;
                    self.rows.insert(doc.id.clone(), row);
                    self.docs.push(doc.clone());
                }
            }
        }
        Ok(())
    }

    /// Forgets the text with this id. Returns whether it was there.
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(row) = self.rows.remove(id) else {
            return false;
        };
        self.index.swap_remove(row);
        self.docs.swap_remove(row);
        if let Some(moved) = self.docs.get(row) {
            self.rows.insert(moved.id.clone(), row);
        }
        true
    }

    /// Forgets every text `drop` picks. Returns how many.
    pub fn remove_where(&mut self, drop: impl Fn(&Doc) -> bool) -> usize {
        let ids: Vec<String> = self
            .docs
            .iter()
            .filter(|d| drop(d))
            .map(|d| d.id.clone())
            .collect();
        for id in &ids {
            self.remove(id);
        }
        ids.len()
    }

    /// The `k` texts closest to `query` among those `keep` accepts, best first.
    pub fn search(
        &self,
        query: &str,
        k: usize,
        keep: impl Fn(&Doc) -> bool,
    ) -> Result<Vec<Hit>, SemanticError> {
        let mut q = self.embedder.embed_queries(&[query])?;
        let Some(q) = q.pop() else {
            return Ok(Vec::new());
        };
        Ok(self.search_vector(&q, k, keep))
    }

    /// Like [`Self::search`] with a vector already embedded.
    #[must_use]
    pub fn search_vector(&self, query: &[f32], k: usize, keep: impl Fn(&Doc) -> bool) -> Vec<Hit> {
        self.index
            .search(query, k, &|row| keep(&self.docs[row]))
            .into_iter()
            .map(|(row, score)| Hit {
                doc: self.docs[row].clone(),
                score,
            })
            .collect()
    }

    /// Writes the store to its folder (nothing for an in-memory store).
    pub fn save(&self) -> Result<(), SemanticError> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |source| SemanticError::Io { path, source }
        };
        std::fs::create_dir_all(dir).map_err(io(dir))?;
        let meta = Meta {
            model: self.embedder.name().to_owned(),
            dim: self.embedder.dim(),
            docs: self.docs.clone(),
        };
        let meta_bytes = serde_json::to_vec(&meta).map_err(|e| SemanticError::Corrupt {
            path: dir.join(META),
            reason: e.to_string(),
        })?;
        let vec_bytes: Vec<u8> = self
            .index
            .raw()
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        // Vectors first: a crash between the two renames leaves a vector file that does not
        // match, which `open` reports instead of silently mixing.
        for (name, bytes) in [(VECTORS, vec_bytes), (META, meta_bytes)] {
            let path = dir.join(name);
            let tmp = dir.join(format!("{name}.tmp"));
            std::fs::write(&tmp, bytes).map_err(io(&tmp))?;
            std::fs::rename(&tmp, &path).map_err(io(&path))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::HashEmbedder;

    fn store() -> SemanticStore {
        let mut s = SemanticStore::in_memory(Arc::new(HashEmbedder::default()));
        s.add(vec![
            Doc::new("a", "Giá vé tàu Hà Nội đi Sài Gòn là 1,2 triệu đồng")
                .with_tag("kind:finding"),
            Doc::new("b", "The Eiffel tower is 330 metres tall").with_tag("kind:finding"),
            Doc::new("c", "Rust 1.94 stabilised new const generics features"),
        ])
        .unwrap();
        s
    }

    #[test]
    fn finds_by_shared_words_and_filters() {
        let s = store();
        let hits = s.search("giá vé tàu hỏa Hà Nội", 2, |_| true).unwrap();
        assert_eq!(hits[0].doc.id, "a");
        assert!(hits[0].score > hits[1].score);
        let hits = s
            .search("Eiffel tower height", 3, |d| d.has_tag("kind:finding"))
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].doc.id, "b");
    }

    #[test]
    fn replaces_and_removes_by_id() {
        let mut s = store();
        s.add(vec![Doc::new("b", "Mount Fuji is 3776 metres high")])
            .unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(s.search("Fuji", 1, |_| true).unwrap()[0].doc.id, "b");
        assert!(s.remove("a"));
        assert!(!s.remove("a"));
        // "c" moved into a's row and must still be found under its own id.
        assert_eq!(s.get("c").unwrap().id, "c");
        assert_eq!(
            s.search("const generics", 1, |_| true).unwrap()[0].doc.id,
            "c"
        );
        assert_eq!(s.remove_where(|_| true), 2);
        assert!(s.is_empty());
        assert!(s.search("anything", 5, |_| true).unwrap().is_empty());
    }

    #[test]
    fn saves_and_loads_and_re_embeds_for_another_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sem");
        let mut s = SemanticStore::open(&path, Arc::new(HashEmbedder::default())).unwrap();
        assert!(s.is_empty());
        s.add(store().docs.clone()).unwrap();
        s.save().unwrap();

        let back = SemanticStore::open(&path, Arc::new(HashEmbedder::default())).unwrap();
        assert_eq!(back.len(), 3);
        assert_eq!(back.get("a"), s.get("a"));
        assert_eq!(back.search("Eiffel", 1, |_| true).unwrap()[0].doc.id, "b");

        let other = SemanticStore::open(&path, Arc::new(HashEmbedder::new(128))).unwrap();
        assert_eq!(other.index.dim(), 128);
        assert_eq!(other.search("Eiffel", 1, |_| true).unwrap()[0].doc.id, "b");

        std::fs::write(path.join(VECTORS), [0u8; 12]).unwrap();
        assert!(matches!(
            SemanticStore::open(&path, Arc::new(HashEmbedder::default())),
            Err(SemanticError::Corrupt { .. })
        ));
    }

    #[test]
    fn flat_index_keeps_the_k_best() {
        let mut idx = FlatIndex::new(2);
        for v in [[1.0, 0.0], [0.0, 1.0], [0.7, 0.7], [-1.0, 0.0]] {
            idx.push(&v).unwrap();
        }
        let hits = idx.search(&[1.0, 0.0], 2, &|_| true);
        assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), vec![0, 2]);
        let hits = idx.search(&[1.0, 0.0], 10, &|r| r != 0);
        assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), vec![2, 1, 3]);
        assert!(idx.push(&[1.0]).is_err());
        idx.swap_remove(0);
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.search(&[-1.0, 0.0], 1, &|_| true)[0].0, 0);
    }
}
