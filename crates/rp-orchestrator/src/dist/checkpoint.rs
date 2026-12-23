//! Checkpoints in the NATS object store, so another worker can resume a task.
//!
//! The conversation only grows (ADR-003), so a save writes only the messages added since the
//! last one: object `<task>/m/<first>` holds messages from `first` on, and `<task>/head`
//! everything else with the list of those chunks. The head is written last, so a reader
//! never sees a head whose chunks are missing.
//!
//! Checkpoints hold the conversation and the browser's cookies. With a [`CheckpointKey`]
//! every object is sealed with ChaCha20-Poly1305 (the object's name is the associated data,
//! so objects cannot be swapped).

use async_trait::async_trait;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rp_agent::{Checkpoint, Checkpointer};
use rp_core::TaskId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncReadExt as _;

use super::{Cluster, DistError, Result, nats};

const SEALED: &[u8; 4] = b"RPC1";
const PLAIN: &[u8; 4] = b"RPP1";

/// The key that seals checkpoints at rest: 32 bytes.
#[derive(Clone)]
pub struct CheckpointKey([u8; 32]);

impl std::fmt::Debug for CheckpointKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CheckpointKey(…)")
    }
}

impl CheckpointKey {
    /// From 32 bytes in standard base64 (`openssl rand -base64 32`).
    pub fn from_base64(text: &str) -> Result<Self> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(|e| DistError::Checkpoint(format!("the key is not base64: {e}")))?;
        let key: [u8; 32] = bytes
            .try_into()
            .map_err(|_| DistError::Checkpoint("the key must be 32 bytes".into()))?;
        Ok(Self(key))
    }

    fn seal(&self, name: &str, data: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|e| DistError::Checkpoint(e.to_string()))?;
        let sealed = ChaCha20Poly1305::new(Key::from_slice(&self.0))
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: data,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| DistError::Checkpoint("sealing failed".into()))?;
        let mut out = Vec::with_capacity(4 + 12 + sealed.len());
        out.extend_from_slice(SEALED);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn open(&self, name: &str, data: &[u8]) -> Result<Vec<u8>> {
        let body = data
            .get(16..)
            .ok_or_else(|| DistError::Checkpoint(format!("{name} is cut short")))?;
        ChaCha20Poly1305::new(Key::from_slice(&self.0))
            .decrypt(
                Nonce::from_slice(&data[4..16]),
                Payload {
                    msg: body,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| DistError::Checkpoint(format!("{name} does not open with this key")))
    }
}

fn encode(key: Option<&CheckpointKey>, name: &str, data: &[u8]) -> Result<Vec<u8>> {
    match key {
        Some(k) => k.seal(name, data),
        None => {
            let mut out = Vec::with_capacity(4 + data.len());
            out.extend_from_slice(PLAIN);
            out.extend_from_slice(data);
            Ok(out)
        }
    }
}

fn decode(key: Option<&CheckpointKey>, name: &str, data: &[u8]) -> Result<Vec<u8>> {
    match (data.get(..4), key) {
        (Some(m), _) if m == PLAIN => Ok(data[4..].to_vec()),
        (Some(m), Some(k)) if m == SEALED => k.open(name, data),
        (Some(m), None) if m == SEALED => Err(DistError::Checkpoint(format!(
            "{name} is sealed and this worker has no checkpoint key"
        ))),
        _ => Err(DistError::Checkpoint(format!("{name} is not a checkpoint"))),
    }
}

#[derive(Serialize, Deserialize)]
struct Head {
    /// The checkpoint without its messages.
    checkpoint: Checkpoint,
    /// How many messages the conversation has.
    messages: usize,
    /// The first message of each chunk, in order.
    chunks: Vec<usize>,
}

fn head_name(task: TaskId) -> String {
    format!("{task}/head")
}

fn chunk_name(task: TaskId, first: usize) -> String {
    format!("{task}/m/{first:08}")
}

/// What is already stored of a task's conversation.
#[derive(Debug, Default)]
struct Stored {
    messages: usize,
    chunks: Vec<usize>,
}

/// Saves the checkpoints of one task.
pub struct NatsCheckpointer {
    cluster: Cluster,
    task: TaskId,
    key: Option<CheckpointKey>,
    stored: tokio::sync::Mutex<Stored>,
}

impl NatsCheckpointer {
    #[must_use]
    pub fn new(cluster: Cluster, task: TaskId, key: Option<CheckpointKey>) -> Self {
        Self {
            cluster,
            task,
            key,
            stored: tokio::sync::Mutex::new(Stored::default()),
        }
    }

    async fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let store = self.cluster.checkpoints();
        let mut object = match store.get(name).await {
            Ok(o) => o,
            Err(e) if e.kind() == async_nats::jetstream::object_store::GetErrorKind::NotFound => {
                return Ok(None);
            }
            Err(e) => return Err(nats(e)),
        };
        let mut data = Vec::new();
        object.read_to_end(&mut data).await?;
        decode(self.key.as_ref(), name, &data).map(Some)
    }

    async fn put(&self, name: &str, data: &[u8]) -> Result<()> {
        let body = encode(self.key.as_ref(), name, data)?;
        self.cluster
            .checkpoints()
            .put(name, &mut body.as_slice())
            .await
            .map_err(nats)?;
        Ok(())
    }

    /// The task's last checkpoint, and a checkpointer that goes on from it.
    pub async fn load(
        cluster: Cluster,
        task: TaskId,
        key: Option<CheckpointKey>,
    ) -> Result<(Option<Checkpoint>, Self)> {
        let me = Self::new(cluster, task, key);
        let Some(head) = me.get(&head_name(task)).await? else {
            return Ok((None, me));
        };
        let head: Head = serde_json::from_slice(&head)?;
        let mut messages: Vec<Value> = Vec::with_capacity(head.messages);
        for first in &head.chunks {
            let name = chunk_name(task, *first);
            let chunk = me
                .get(&name)
                .await?
                .ok_or_else(|| DistError::Checkpoint(format!("{name} is missing")))?;
            if *first != messages.len() {
                return Err(DistError::Checkpoint(format!("{name} is out of order")));
            }
            messages.extend(serde_json::from_slice::<Vec<Value>>(&chunk)?);
        }
        messages.truncate(head.messages);
        let mut checkpoint = head.checkpoint;
        checkpoint.session.messages = messages;
        *me.stored.lock().await = Stored {
            messages: head.messages,
            chunks: head.chunks,
        };
        Ok((Some(checkpoint), me))
    }

    async fn write(&self, checkpoint: &Checkpoint) -> Result<()> {
        let mut stored = self.stored.lock().await;
        let all = &checkpoint.session.messages;
        if all.len() < stored.messages {
            // Not the same conversation (it never shrinks): start over.
            *stored = Stored::default();
        }
        if all.len() > stored.messages {
            let first = stored.messages;
            self.put(
                &chunk_name(self.task, first),
                &serde_json::to_vec(&all[first..])?,
            )
            .await?;
            stored.chunks.push(first);
            stored.messages = all.len();
        }
        let mut bare = checkpoint.clone();
        bare.session.messages = Vec::new();
        let head = Head {
            checkpoint: bare,
            messages: stored.messages,
            chunks: stored.chunks.clone(),
        };
        self.put(&head_name(self.task), &serde_json::to_vec(&head)?)
            .await
    }

    /// Removes the task's checkpoint (it ended).
    pub async fn delete(&self) -> Result<()> {
        let stored = std::mem::take(&mut *self.stored.lock().await);
        let store = self.cluster.checkpoints();
        // The head first: without it the chunks are never read.
        let mut errors = Vec::new();
        for name in std::iter::once(head_name(self.task))
            .chain(stored.chunks.iter().map(|f| chunk_name(self.task, *f)))
        {
            if let Err(e) = store.delete(&name).await
                && e.kind() != async_nats::jetstream::object_store::DeleteErrorKind::NotFound
            {
                errors.push(e.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(DistError::Checkpoint(errors.join("; ")))
        }
    }
}

#[async_trait]
impl Checkpointer for NatsCheckpointer {
    async fn save(&self, checkpoint: &Checkpoint) -> std::result::Result<(), String> {
        self.write(checkpoint).await.map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn key() -> CheckpointKey {
        CheckpointKey::from_base64(&base64::engine::general_purpose::STANDARD.encode([7u8; 32]))
            .unwrap()
    }

    #[test]
    fn sealed_objects_open_only_under_their_name_and_key() {
        let k = key();
        let sealed = encode(Some(&k), "t/head", b"cookies").unwrap();
        assert!(!sealed.windows(7).any(|w| w == b"cookies"));
        assert_eq!(decode(Some(&k), "t/head", &sealed).unwrap(), b"cookies");
        assert!(
            decode(Some(&k), "t/m/00000000", &sealed).is_err(),
            "swapped"
        );
        assert!(decode(None, "t/head", &sealed).is_err(), "no key");
        let other = CheckpointKey::from_base64(
            &base64::engine::general_purpose::STANDARD.encode([8u8; 32]),
        )
        .unwrap();
        assert!(decode(Some(&other), "t/head", &sealed).is_err());

        let plain = encode(None, "t/head", b"x").unwrap();
        assert_eq!(decode(Some(&k), "t/head", &plain).unwrap(), b"x");
        assert!(CheckpointKey::from_base64("c2hvcnQ=").is_err());
        assert_eq!(format!("{k:?}"), "CheckpointKey(…)");
    }
}
