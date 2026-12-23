//! Text embeddings.
//!
//! - [`HashEmbedder`]: no model and no download. Words and character trigrams (accents
//!   folded, so `Hà Nội` meets `ha noi`) are hashed into a fixed number of dimensions. It
//!   finds texts that share words, not texts that only share meaning; it is the default
//!   and what the tests use.
//! - `FastEmbedder` (feature `fastembed`): a multilingual sentence model (ONNX) that runs on
//!   the CPU. It finds paraphrases and crosses languages, but downloads its model (about
//!   120 MB for multilingual-e5-small) on first use.

use rp_perception::normalize::words;

#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    #[error("embedding model: {0}")]
    Model(String),
}

/// Turns texts into vectors of length [`Embedder::dim`], normalized to length 1.
pub trait Embedder: Send + Sync {
    /// Identifies the model: vectors of different models must not be mixed.
    fn name(&self) -> &str;
    fn dim(&self) -> usize;
    /// Embeds stored texts.
    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError>;
    /// Embeds search queries (some models embed queries and passages differently).
    fn embed_queries(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed_passages(texts)
    }
}

/// Scales a vector to length 1 (a zero vector stays zero).
pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        for x in v {
            *x /= n;
        }
    }
}

/// FNV-1a, so vectors are the same on every machine and every run.
fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Words that carry little meaning in English and Vietnamese (accents folded).
pub const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "of", "in", "on", "at", "to", "for", "and", "or", "is", "are", "was", "were",
    "be", "by", "with", "what", "which", "how", "does", "do", "did", "it", "its", "this", "that",
    "from", "as", "la", "cua", "va", "co", "cac", "nhung", "mot", "duoc", "cho", "trong", "voi",
    "nao", "gi", "bao", "nhieu", "khong", "thi", "o", "tai", "den",
];

/// Feature hashing of words (weight 1) and character trigrams of words (weight 0.5).
#[derive(Debug, Clone)]
pub struct HashEmbedder {
    dim: usize,
    name: String,
}

impl Default for HashEmbedder {
    fn default() -> Self {
        Self::new(384)
    }
}

impl HashEmbedder {
    #[must_use]
    pub fn new(dim: usize) -> Self {
        let dim = dim.max(16);
        Self {
            dim,
            name: format!("hash-trigram-{dim}"),
        }
    }

    fn add(&self, v: &mut [f32], feature: &str, weight: f32) {
        let h = fnv(feature.as_bytes());
        let i = usize::try_from(h % self.dim as u64).unwrap_or(0);
        let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
        v[i] += sign * weight;
    }

    #[must_use]
    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut v = vec![0.0; self.dim];
        for w in words(text) {
            if STOP_WORDS.contains(&w.as_str()) {
                continue;
            }
            self.add(&mut v, &format!("w:{w}"), 1.0);
            let chars: Vec<char> = format!("^{w}$").chars().collect();
            for g in chars.windows(3) {
                let gram: String = g.iter().collect();
                self.add(&mut v, &format!("g:{gram}"), 0.5);
            }
        }
        normalize(&mut v);
        v
    }
}

impl Embedder for HashEmbedder {
    fn name(&self) -> &str {
        &self.name
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts.iter().map(|t| self.embed_one(t)).collect())
    }
}

#[cfg(feature = "fastembed")]
mod fast {
    use std::sync::Mutex;

    use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};

    use super::{EmbedError, Embedder, normalize};

    /// multilingual-e5-small through fastembed (ONNX Runtime, CPU).
    pub struct FastEmbedder {
        model: Mutex<TextEmbedding>,
        name: String,
        dim: usize,
    }

    impl FastEmbedder {
        /// Loads the model, downloading it into `cache_dir` the first time.
        pub fn multilingual_small(cache_dir: std::path::PathBuf) -> Result<Self, EmbedError> {
            let model = TextEmbedding::try_new(
                TextInitOptions::new(EmbeddingModel::MultilingualE5Small)
                    .with_cache_dir(cache_dir)
                    .with_show_download_progress(false),
            )
            .map_err(|e| EmbedError::Model(e.to_string()))?;
            Ok(Self {
                model: Mutex::new(model),
                name: "multilingual-e5-small".into(),
                dim: 384,
            })
        }

        fn run(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, EmbedError> {
            let mut model = self
                .model
                .lock()
                .map_err(|_| EmbedError::Model("the model lock is poisoned".into()))?;
            let mut out = model
                .embed(texts, Some(64))
                .map_err(|e| EmbedError::Model(e.to_string()))?;
            for v in &mut out {
                normalize(v);
            }
            Ok(out)
        }
    }

    impl Embedder for FastEmbedder {
        fn name(&self) -> &str {
            &self.name
        }

        fn dim(&self) -> usize {
            self.dim
        }

        // E5 models are trained with these prefixes.
        fn embed_passages(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
            self.run(texts.iter().map(|t| format!("passage: {t}")).collect())
        }

        fn embed_queries(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
            self.run(texts.iter().map(|t| format!("query: {t}")).collect())
        }
    }
}

#[cfg(feature = "fastembed")]
pub use fast::FastEmbedder;

#[cfg(test)]
mod tests {
    use super::*;

    fn cos(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn related_texts_are_closer_than_unrelated_ones() {
        let e = HashEmbedder::default();
        let q = e.embed_one("Dân số Hà Nội năm 2024");
        let near = e.embed_one("Năm 2024 dân số thành phố Ha Noi đạt 8,6 triệu người");
        let far = e.embed_one("Rust ownership and the borrow checker");
        assert!(
            cos(&q, &near) > cos(&q, &far) + 0.2,
            "{} vs {}",
            cos(&q, &near),
            cos(&q, &far)
        );
        assert!((cos(&near, &near) - 1.0).abs() < 1e-5);
        assert_eq!(
            e.embed_one("Hà Nội"),
            e.embed_one("ha noi"),
            "accents are folded"
        );
        assert!(e.embed_one("the of and").iter().all(|x| *x == 0.0));
    }
}
