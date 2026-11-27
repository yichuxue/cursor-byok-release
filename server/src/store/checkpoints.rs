//! Persists immutable internal Conversation checkpoints.
use std::{num::NonZeroUsize, sync::Arc};

use lru::LruCache;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, Transaction};

use crate::{
    model::{CanonicalMessage, CheckpointId, ConversationId, RunId},
    Error, Result,
};

use super::{now_ms, Store};

/// Checkpoints kept in memory, so appending to a conversation does not load its
/// whole history from the database each time.
const MAX_CACHED_CHECKPOINTS: usize = 32;
/// Every checkpoint of a conversation holds a full copy of its history, so a few
/// long conversations would otherwise outweigh many short ones.
const MAX_CACHED_BYTES: usize = 32 * 1024 * 1024;

/// A checkpoint's messages together with the hash state that reaches them, so
/// that an extension only has to hash the added messages.
#[derive(Clone)]
pub(crate) struct CachedCheckpoint {
    messages: Arc<[CanonicalMessage]>,
    hasher: Sha256,
    /// Serialized size of the messages, as a measure of the memory the entry holds.
    bytes: usize,
}

pub(crate) struct CheckpointCache {
    entries: Mutex<LruCache<CheckpointId, CachedCheckpoint>>,
    max_bytes: usize,
}

impl Default for CheckpointCache {
    fn default() -> Self {
        Self::with_byte_budget(MAX_CACHED_BYTES)
    }
}

impl CheckpointCache {
    fn with_byte_budget(max_bytes: usize) -> Self {
        Self {
            entries: Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_CACHED_CHECKPOINTS).expect("non-zero cache size"),
            )),
            max_bytes,
        }
    }

    pub(crate) fn get(&self, checkpoint_id: CheckpointId) -> Option<CachedCheckpoint> {
        self.entries.lock().get(&checkpoint_id).cloned()
    }

    /// Adds a checkpoint once the transaction that wrote it has committed.
    pub(crate) fn insert(&self, checkpoint_id: CheckpointId, cached: CachedCheckpoint) {
        let mut entries = self.entries.lock();
        entries.push(checkpoint_id, cached);
        // The newest entry always stays, however large it is.
        while entries.len() > 1
            && entries
                .iter()
                .map(|(_, cached)| cached.bytes)
                .sum::<usize>()
                > self.max_bytes
        {
            entries.pop_lru();
        }
    }
}

impl CachedCheckpoint {
    fn from_messages(messages: Vec<CanonicalMessage>) -> Result<Self> {
        let mut hasher = Sha256::new();
        let bytes = update_hasher(&mut hasher, &messages)?;
        Ok(Self {
            messages: messages.into(),
            hasher,
            bytes,
        })
    }

    /// Extends the history and returns the result with the digest of the new state.
    fn extend(&self, additions: &[CanonicalMessage]) -> Result<(Self, [u8; 32])> {
        let mut hasher = self.hasher.clone();
        let added = update_hasher(&mut hasher, additions)?;
        let digest: [u8; 32] = hasher.clone().finalize().into();
        let mut messages = Vec::with_capacity(self.messages.len() + additions.len());
        messages.extend_from_slice(&self.messages);
        messages.extend_from_slice(additions);
        Ok((
            Self {
                messages: messages.into(),
                hasher,
                bytes: self.bytes + added,
            },
            digest,
        ))
    }

    /// Digest of the current history. The hash state stays usable for more messages.
    fn digest(&self) -> [u8; 32] {
        self.hasher.clone().finalize().into()
    }
}

impl Store {
    pub async fn ensure_conversation(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<CheckpointId> {
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let checkpoint = Self::ensure_conversation_tx(&mut tx, conversation_id).await?;
        tx.commit().await?;
        Ok(checkpoint)
    }

    pub async fn load_checkpoint_messages(
        &self,
        checkpoint_id: CheckpointId,
    ) -> Result<Vec<CanonicalMessage>> {
        Ok(self
            .load_cached_checkpoint(checkpoint_id)
            .await?
            .messages
            .to_vec())
    }

    async fn load_cached_checkpoint(
        &self,
        checkpoint_id: CheckpointId,
    ) -> Result<CachedCheckpoint> {
        if let Some(cached) = self.checkpoints.get(checkpoint_id) {
            return Ok(cached);
        }
        let mut tx = self.pool.begin().await?;
        let messages = Self::load_checkpoint_messages_tx(&mut tx, checkpoint_id.0).await?;
        tx.commit().await?;
        let cached = CachedCheckpoint::from_messages(messages)?;
        self.checkpoints.insert(checkpoint_id, cached.clone());
        Ok(cached)
    }

    pub(crate) async fn load_cached_checkpoint_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        checkpoint_id: CheckpointId,
    ) -> Result<CachedCheckpoint> {
        if let Some(cached) = self.checkpoints.get(checkpoint_id) {
            return Ok(cached);
        }
        let messages = Self::load_checkpoint_messages_tx(tx, checkpoint_id.0).await?;
        CachedCheckpoint::from_messages(messages)
    }

    pub async fn checkpoint_parent(
        &self,
        checkpoint_id: CheckpointId,
    ) -> Result<Option<CheckpointId>> {
        let parent = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT parent_checkpoint_id FROM conversation_checkpoints WHERE checkpoint_id = ?",
        )
        .bind(checkpoint_id.0)
        .fetch_optional(&self.pool)
        .await?
        .flatten()
        .map(CheckpointId);
        Ok(parent)
    }

    pub async fn load_current_messages(
        &self,
        conversation_id: &ConversationId,
    ) -> Result<Vec<CanonicalMessage>> {
        let Some(checkpoint_id) = sqlx::query_scalar::<_, i64>(
            "SELECT current_checkpoint_id FROM conversations WHERE conversation_id = ?",
        )
        .bind(conversation_id.as_str())
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(Vec::new());
        };
        self.load_checkpoint_messages(CheckpointId(checkpoint_id))
            .await
    }

    pub async fn match_checkpoint_prefix(
        &self,
        conversation_id: &ConversationId,
        base_checkpoint_id: CheckpointId,
        additions: &[CanonicalMessage],
    ) -> Result<(CheckpointId, usize)> {
        if additions.is_empty() {
            return Ok((base_checkpoint_id, 0));
        }
        let base = self.load_cached_checkpoint(base_checkpoint_id).await?;
        let mut checkpoint = base_checkpoint_id;
        let mut hasher = base.hasher;
        let mut matched_len = 0_usize;
        for (index, addition) in additions.iter().enumerate() {
            update_hasher(&mut hasher, std::slice::from_ref(addition))?;
            let digest: [u8; 32] = hasher.clone().finalize().into();
            let child = sqlx::query_scalar::<_, i64>(
                "SELECT checkpoint_id FROM conversation_checkpoints
                 WHERE conversation_id = ? AND parent_checkpoint_id = ? AND state_digest = ?",
            )
            .bind(conversation_id.as_str())
            .bind(checkpoint.0)
            .bind(digest.as_slice())
            .fetch_optional(&self.pool)
            .await?
            .map(CheckpointId);
            let Some(child) = child else {
                break;
            };
            checkpoint = child;
            matched_len = index + 1;
        }
        if matched_len == 0 {
            return Ok((base_checkpoint_id, 0));
        }
        let child_cached = self.load_cached_checkpoint(checkpoint).await?;
        let expected_len = base.messages.len() + matched_len;
        if child_cached.messages.len() != expected_len
            || !child_cached.messages.starts_with(&base.messages)
            || child_cached.messages[base.messages.len()..] != additions[..matched_len]
        {
            return Ok((base_checkpoint_id, 0));
        }
        Ok((checkpoint, matched_len))
    }

    pub async fn import_checkpoint(
        &self,
        conversation_id: &ConversationId,
        messages: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        let next_cached = CachedCheckpoint::from_messages(messages.to_vec())?;
        let digest = next_cached.digest();
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = Self::ensure_conversation_tx(&mut tx, conversation_id).await?;
        if let Some(existing) = sqlx::query_scalar::<_, i64>(
            "SELECT checkpoint_id FROM conversation_checkpoints
             WHERE conversation_id = ? AND state_digest = ?",
        )
        .bind(conversation_id.as_str())
        .bind(digest.as_slice())
        .fetch_optional(&mut *tx)
        .await?
        {
            tx.commit().await?;
            let existing = CheckpointId(existing);
            self.checkpoints.insert(existing, next_cached);
            return Ok(existing);
        }

        let current_cached = self.load_cached_checkpoint_tx(&mut tx, current).await?;
        let (parent, additions) = if messages.starts_with(&current_cached.messages) {
            (current, &messages[current_cached.messages.len()..])
        } else {
            let root: i64 = sqlx::query_scalar(
                "SELECT checkpoint_id FROM conversation_checkpoints
                 WHERE conversation_id = ? AND parent_checkpoint_id IS NULL",
            )
            .bind(conversation_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            (CheckpointId(root), messages)
        };
        let checkpoint =
            Self::insert_checkpoint_tx(&mut tx, conversation_id, parent, additions, digest).await?;
        tx.commit().await?;
        self.checkpoints.insert(current, current_cached);
        self.checkpoints.insert(checkpoint, next_cached);
        Ok(checkpoint)
    }

    pub async fn append_checkpoint(
        &self,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        additions: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        if additions.is_empty() {
            return Ok(expected);
        }
        let base = self.load_cached_checkpoint(expected).await?;
        self.append_from_cached(conversation_id, run_id, expected, &base, additions)
            .await
    }

    async fn append_from_cached(
        &self,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        base: &CachedCheckpoint,
        additions: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        let (next_cached, digest) = base.extend(additions)?;
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let checkpoint = Self::append_checkpoint_with_digest_tx(
            &mut tx,
            conversation_id,
            run_id,
            expected,
            additions,
            digest,
        )
        .await?;
        tx.commit().await?;
        self.checkpoints.insert(checkpoint, next_cached);
        Ok(checkpoint)
    }

    pub async fn replace_checkpoint(
        &self,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        messages: &[CanonicalMessage],
    ) -> Result<CheckpointId> {
        let next_cached = CachedCheckpoint::from_messages(messages.to_vec())?;
        let digest = next_cached.digest();
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::require_active_head_tx(&mut tx, conversation_id, run_id, expected).await?;
        let root: i64 = sqlx::query_scalar(
            "SELECT checkpoint_id FROM conversation_checkpoints
             WHERE conversation_id = ? AND parent_checkpoint_id IS NULL",
        )
        .bind(conversation_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let checkpoint = Self::insert_checkpoint_tx(
            &mut tx,
            conversation_id,
            CheckpointId(root),
            messages,
            digest,
        )
        .await?;
        let updated = sqlx::query(
            "UPDATE conversations SET current_checkpoint_id = ?, updated_at_ms = ?
             WHERE conversation_id = ? AND current_checkpoint_id = ? AND active_run_id = ?",
        )
        .bind(checkpoint.0)
        .bind(now_ms())
        .bind(conversation_id.as_str())
        .bind(expected.0)
        .bind(run_id.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err(Error::Store(format!(
                "lost active ownership while replacing checkpoint for run {run_id}"
            )));
        }
        sqlx::query("UPDATE runs SET head_checkpoint_id = ?, updated_at_ms = ? WHERE run_id = ?")
            .bind(checkpoint.0)
            .bind(now_ms())
            .bind(run_id.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.checkpoints.insert(checkpoint, next_cached);
        Ok(checkpoint)
    }

    pub async fn append_message_once(
        &self,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        message: &CanonicalMessage,
    ) -> Result<(CheckpointId, bool)> {
        let base = self.load_cached_checkpoint(expected).await?;
        if let Some(existing) = base.messages.iter().find(|existing| {
            existing.message_id == message.message_id
                || message.runtime_event_id.is_some()
                    && existing.runtime_event_id == message.runtime_event_id
        }) {
            return if existing == message {
                Ok((expected, false))
            } else {
                Err(Error::Store(format!(
                    "message id or runtime event reused with different content: {}",
                    message.message_id
                )))
            };
        }
        Ok((
            self.append_from_cached(
                conversation_id,
                run_id,
                expected,
                &base,
                std::slice::from_ref(message),
            )
            .await?,
            true,
        ))
    }

    pub(crate) async fn append_checkpoint_cached_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        additions: &[CanonicalMessage],
    ) -> Result<(CheckpointId, CachedCheckpoint)> {
        let base = self.load_cached_checkpoint_tx(tx, expected).await?;
        let (next_cached, digest) = base.extend(additions)?;
        let checkpoint = Self::append_checkpoint_with_digest_tx(
            tx,
            conversation_id,
            run_id,
            expected,
            additions,
            digest,
        )
        .await?;
        Ok((checkpoint, next_cached))
    }

    async fn append_checkpoint_with_digest_tx(
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &ConversationId,
        run_id: &RunId,
        expected: CheckpointId,
        additions: &[CanonicalMessage],
        digest: [u8; 32],
    ) -> Result<CheckpointId> {
        Self::require_active_head_tx(tx, conversation_id, run_id, expected).await?;
        if sqlx::query_scalar::<_, i64>(
            "SELECT checkpoint_id FROM conversation_checkpoints
             WHERE conversation_id = ? AND state_digest = ?",
        )
        .bind(conversation_id.as_str())
        .bind(digest.as_slice())
        .fetch_optional(&mut **tx)
        .await?
        .is_some()
        {
            return Err(Error::Store(
                "active append would reuse an existing checkpoint instead of creating a child"
                    .into(),
            ));
        }
        let checkpoint =
            Self::insert_checkpoint_tx(tx, conversation_id, expected, additions, digest).await?;
        let updated = sqlx::query(
            "UPDATE conversations SET current_checkpoint_id = ?, updated_at_ms = ?
             WHERE conversation_id = ? AND current_checkpoint_id = ? AND active_run_id = ?",
        )
        .bind(checkpoint.0)
        .bind(now_ms())
        .bind(conversation_id.as_str())
        .bind(expected.0)
        .bind(run_id.as_str())
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err(Error::Store(format!(
                "lost active ownership while appending checkpoint for run {run_id}"
            )));
        }
        sqlx::query("UPDATE runs SET head_checkpoint_id = ?, updated_at_ms = ? WHERE run_id = ?")
            .bind(checkpoint.0)
            .bind(now_ms())
            .bind(run_id.as_str())
            .execute(&mut **tx)
            .await?;
        Ok(checkpoint)
    }

    async fn insert_checkpoint_tx(
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &ConversationId,
        parent: CheckpointId,
        additions: &[CanonicalMessage],
        digest: [u8; 32],
    ) -> Result<CheckpointId> {
        for message in additions {
            Self::put_message_tx(tx, conversation_id, message).await?;
        }
        let checkpoint = sqlx::query(
            "INSERT INTO conversation_checkpoints
             (conversation_id, parent_checkpoint_id, state_digest, created_at_ms)
             VALUES (?, ?, ?, ?)",
        )
        .bind(conversation_id.as_str())
        .bind(parent.0)
        .bind(digest.as_slice())
        .bind(now_ms())
        .execute(&mut **tx)
        .await?
        .last_insert_rowid();
        for (ordinal, message) in additions.iter().enumerate() {
            sqlx::query(
                "INSERT INTO checkpoint_messages(checkpoint_id, ordinal, conversation_id, message_id)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(checkpoint)
            .bind(ordinal as i64)
            .bind(conversation_id.as_str())
            .bind(&message.message_id)
            .execute(&mut **tx)
            .await?;
        }
        Ok(CheckpointId(checkpoint))
    }
}

/// Feeds the messages to the hasher and returns how many bytes they took up.
fn update_hasher(hasher: &mut Sha256, messages: &[CanonicalMessage]) -> Result<usize> {
    let mut total = 0;
    for message in messages {
        let bytes = serde_json::to_vec(message)?;
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(&bytes);
        total += bytes.len();
    }
    Ok(total)
}

pub(crate) fn message_digest(messages: &[CanonicalMessage]) -> Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    update_hasher(&mut hasher, messages)?;
    Ok(hasher.finalize().into())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::model::{ContentPart, MessageContent, Origin, Role};

    fn message(id: &str) -> CanonicalMessage {
        CanonicalMessage {
            message_id: id.into(),
            role: Role::User,
            origin: Origin::User,
            content: MessageContent::Parts {
                parts: vec![ContentPart::Text {
                    text: format!("message {id}"),
                }],
            },
            runtime_event_id: None,
        }
    }

    async fn connected_store(path: &Path) -> Store {
        Store::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap()
    }

    /// A conversation whose head `root` is owned by the run `run`.
    async fn claimed_conversation(store: &Store) -> (ConversationId, CheckpointId) {
        let conversation = ConversationId("conversation".into());
        let root = store.ensure_conversation(&conversation).await.unwrap();
        sqlx::query("UPDATE conversations SET active_run_id = 'run' WHERE conversation_id = ?")
            .bind(conversation.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        (conversation, root)
    }

    async fn matched(
        store: &Store,
        conversation: &ConversationId,
        base: CheckpointId,
        additions: &[CanonicalMessage],
    ) -> (CheckpointId, usize) {
        store
            .match_checkpoint_prefix(conversation, base, additions)
            .await
            .unwrap()
    }

    /// root → one → two → three is one chain; `expected` is what a new run starts from.
    #[tokio::test]
    async fn prefix_matching_reuses_the_longest_verified_chain() {
        let directory = tempfile::tempdir().unwrap();
        let store = connected_store(&directory.path().join("test.db")).await;
        let (conversation, root) = claimed_conversation(&store).await;
        let run = RunId("run".into());
        let one = store
            .append_checkpoint(&conversation, &run, root, &[message("one")])
            .await
            .unwrap();
        let two = store
            .append_checkpoint(&conversation, &run, one, &[message("two")])
            .await
            .unwrap();
        let three = store
            .append_checkpoint(&conversation, &run, two, &[message("three")])
            .await
            .unwrap();

        assert_eq!(
            matched(
                &store,
                &conversation,
                one,
                &[message("two"), message("three")]
            )
            .await,
            (three, 2)
        );
        assert_eq!(
            matched(
                &store,
                &conversation,
                one,
                &[message("two"), message("other")]
            )
            .await,
            (two, 1)
        );
        assert_eq!(
            matched(&store, &conversation, one, &[message("other")]).await,
            (one, 0)
        );
        assert_eq!(matched(&store, &conversation, one, &[]).await, (one, 0));
    }

    #[tokio::test]
    async fn cached_checkpoints_agree_with_the_database() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.db");
        let store = connected_store(&path).await;
        let (conversation, root) = claimed_conversation(&store).await;
        let run = RunId("run".into());
        let mut history = Vec::new();
        let mut checkpoints = vec![root];
        let mut head = root;
        // Enough to evict from the cache by count, and far more messages than the budget.
        for index in 0..MAX_CACHED_CHECKPOINTS * 2 {
            let added = message(&format!("message-{index}"));
            head = store
                .append_checkpoint(&conversation, &run, head, std::slice::from_ref(&added))
                .await
                .unwrap();
            history.push(added);
            checkpoints.push(head);
        }

        // The second store starts with an empty cache, so it can only answer from the database.
        let uncached = connected_store(&path).await;
        for &checkpoint in &checkpoints {
            assert_eq!(
                store.load_checkpoint_messages(checkpoint).await.unwrap(),
                uncached.load_checkpoint_messages(checkpoint).await.unwrap(),
                "checkpoint {checkpoint}"
            );
        }
        let mut expected = Vec::new();
        for added in &history {
            expected.push(added.clone());
            let checkpoint = checkpoints[expected.len()];
            assert_eq!(
                store.load_checkpoint_messages(checkpoint).await.unwrap(),
                expected
            );
        }
    }

    /// Loading inside a transaction must not cache: the transaction may still roll back.
    #[tokio::test]
    async fn checkpoints_of_a_rolled_back_transaction_are_never_cached() {
        let directory = tempfile::tempdir().unwrap();
        let store = connected_store(&directory.path().join("test.db")).await;
        let conversation = ConversationId("conversation".into());
        let root = store.ensure_conversation(&conversation).await.unwrap();

        let mut transaction = store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let ghost = Store::insert_checkpoint_tx(
            &mut transaction,
            &conversation,
            root,
            &[message("ghost")],
            [7; 32],
        )
        .await
        .unwrap();
        let loaded = store
            .load_cached_checkpoint_tx(&mut transaction, ghost)
            .await
            .unwrap();
        assert_eq!(loaded.messages.len(), 1);
        drop(transaction);

        assert!(store.checkpoints.get(ghost).is_none());
        assert!(store
            .load_checkpoint_messages(ghost)
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn long_histories_are_evicted_by_size_but_the_newest_stays() {
        let cached = |count: usize| {
            CachedCheckpoint::from_messages(
                (0..count)
                    .map(|index| message(&index.to_string()))
                    .collect(),
            )
            .unwrap()
        };
        let one = cached(1).bytes;
        assert!(cached(3).bytes > cached(2).bytes && cached(2).bytes > one);

        let cache = CheckpointCache::with_byte_budget(one + cached(2).bytes);
        let (first, second, latest) = (CheckpointId(1), CheckpointId(2), CheckpointId(3));
        cache.insert(first, cached(1));
        cache.insert(second, cached(2));
        assert!(cache.get(first).is_some());

        cache.insert(latest, cached(3));
        assert!(cache.get(latest).is_some());
        assert!(cache.get(second).is_none());
        assert!(cache.get(first).is_none());

        let cache = CheckpointCache::with_byte_budget(one - 1);
        cache.insert(latest, cached(2));
        assert!(cache.get(latest).is_some());
    }
}
