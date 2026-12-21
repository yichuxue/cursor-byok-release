//! Cursor user rules: an upstream-first markdown mirror with an offline journal.
//!
//! Every knowledge-base mutation replays pending writes before trying upstream.
//! Successful list responses replace the local mirror; unavailable upstreams
//! leave the journal intact for a later request. `RunReady` reads this same
//! store, so an online list is enough for subsequent local runs to see rules.
//!
//! The ownership boundary differs from upstream's axum handlers: all disk work
//! runs on the blocking pool. An operation lock covers replay, upstream I/O and
//! the resulting write; a separate disk lock serializes blocking pool access,
//! including `RunReady` reads, without reacquiring the caller's operation lock.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::{Error, Result, protocol::proto::agent::v1 as pb};

const META_FILE: &str = "meta.json";
const RULE_EXTENSION: &str = "md";
const LOCAL_ID_PREFIX: &str = "local-";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JournalOp {
    Add,
    Update,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JournalEntry {
    pub op: JournalOp,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleRecord {
    pub id: String,
    pub knowledge: String,
    pub title: String,
    pub created_at: String,
    pub is_generated: bool,
    pub git_origin: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Meta {
    #[serde(default)]
    rules: BTreeMap<String, RuleMeta>,
    #[serde(default)]
    journal: Vec<JournalEntry>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct RuleMeta {
    #[serde(default)]
    title: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    is_generated: bool,
    #[serde(default)]
    git_origin: String,
}

#[derive(Debug)]
pub struct RuleStore {
    root: PathBuf,
}

impl RuleStore {
    /// Opens (and creates) the rules directory.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created.
    pub fn open(root: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    /// Every stored rule, newest first. Files whose name is not a valid id are
    /// skipped rather than failing the whole read.
    ///
    /// # Errors
    ///
    /// Fails when the directory or a rule file cannot be read.
    pub fn list(&self) -> Result<Vec<RuleRecord>> {
        let meta = self.read_meta();
        let mut records = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some(RULE_EXTENSION) {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            if validate_id(id).is_err() {
                continue;
            }
            let knowledge = std::fs::read_to_string(&path)?;
            records.push(assemble(id, knowledge, meta.rules.get(id), &path));
        }
        records.sort_by(|left, right| {
            timestamp(&right.created_at)
                .cmp(&timestamp(&left.created_at))
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(records)
    }

    /// One stored rule, or `None` when no file exists for `id`.
    ///
    /// # Errors
    ///
    /// Fails when `id` is not a valid rule id or the file cannot be read.
    pub fn get(&self, id: &str) -> Result<Option<RuleRecord>> {
        validate_id(id)?;
        let path = self.rule_path(id);
        let knowledge = match std::fs::read_to_string(&path) {
            Ok(knowledge) => knowledge,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let meta = self.read_meta();
        Ok(Some(assemble(id, knowledge, meta.rules.get(id), &path)))
    }

    /// Writes a rule and its metadata.
    ///
    /// # Errors
    ///
    /// Fails when `record.id` is not a valid rule id, or the rule file or the
    /// metadata index cannot be written.
    pub fn upsert(&self, record: &RuleRecord) -> Result<()> {
        validate_id(&record.id)?;
        crate::storage::write(&self.rule_path(&record.id), record.knowledge.as_bytes())?;
        let mut meta = self.read_meta();
        meta.rules.insert(record.id.clone(), RuleMeta::from(record));
        self.write_meta(&meta)
    }

    /// Deletes one rule and its metadata entry.
    ///
    /// # Errors
    ///
    /// Fails when `id` is not a valid rule id, or the file or metadata index
    /// cannot be written.
    pub(crate) fn remove(&self, id: &str) -> Result<()> {
        validate_id(id)?;
        remove_file_if_exists(&self.rule_path(id))?;
        let mut meta = self.read_meta();
        if meta.rules.remove(id).is_some() {
            self.write_meta(&meta)?;
        }
        Ok(())
    }

    /// Replaces a locally-created id with the id assigned by upstream, including
    /// any later journal entries for the same rule.
    pub(crate) fn promote(&self, old_id: &str, new_id: &str) -> Result<()> {
        validate_id(old_id)?;
        validate_id(new_id)?;
        std::fs::rename(self.rule_path(old_id), self.rule_path(new_id))?;
        let mut meta = self.read_meta();
        if let Some(rule) = meta.rules.remove(old_id) {
            meta.rules.insert(new_id.into(), rule);
        }
        for entry in &mut meta.journal {
            if entry.id == old_id {
                entry.id = new_id.into();
            }
        }
        self.write_meta(&meta)
    }

    /// Replaces the mirror after a complete upstream list. Callers hold the
    /// store lock and only do this after the journal has drained, so pending
    /// local writes cannot be overwritten by the response.
    pub(crate) fn replace_all(&self, records: &[RuleRecord]) -> Result<()> {
        let mut meta = self.read_meta();
        meta.rules.clear();
        for record in records {
            validate_id(&record.id)?;
            crate::storage::write(&self.rule_path(&record.id), record.knowledge.as_bytes())?;
            meta.rules.insert(record.id.clone(), RuleMeta::from(record));
        }
        for entry in std::fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some(RULE_EXTENSION) {
                continue;
            }
            let keep = path
                .file_stem()
                .and_then(|value| value.to_str())
                .is_some_and(|id| meta.rules.contains_key(id));
            if !keep {
                remove_file_if_exists(&path)?;
            }
        }
        self.write_meta(&meta)
    }

    pub(crate) fn journal_front(&self) -> Option<JournalEntry> {
        self.read_meta().journal.into_iter().next()
    }

    pub(crate) fn pop_journal(&self) -> Result<()> {
        let mut meta = self.read_meta();
        if !meta.journal.is_empty() {
            meta.journal.remove(0);
            self.write_meta(&meta)?;
        }
        Ok(())
    }

    pub(crate) fn record_add(&self, id: &str) -> Result<()> {
        let mut meta = self.read_meta();
        meta.journal.push(JournalEntry {
            op: JournalOp::Add,
            id: id.into(),
        });
        self.write_meta(&meta)
    }

    pub(crate) fn record_update(&self, id: &str) -> Result<()> {
        let mut meta = self.read_meta();
        if journal_contains(&meta.journal, id, JournalOp::Add) {
            // Replaying add reads the latest file, so a second update is redundant.
            return Ok(());
        }
        let op = if id.starts_with(LOCAL_ID_PREFIX) {
            JournalOp::Add
        } else {
            JournalOp::Update
        };
        if !journal_contains(&meta.journal, id, op) {
            meta.journal.push(JournalEntry { op, id: id.into() });
            self.write_meta(&meta)?;
        }
        Ok(())
    }

    pub(crate) fn record_remove(&self, id: &str) -> Result<()> {
        let mut meta = self.read_meta();
        let never_synced = journal_contains(&meta.journal, id, JournalOp::Add);
        meta.journal.retain(|entry| entry.id != id);
        if !never_synced && !id.starts_with(LOCAL_ID_PREFIX) {
            meta.journal.push(JournalEntry {
                op: JournalOp::Remove,
                id: id.into(),
            });
        }
        self.write_meta(&meta)
    }

    fn rule_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.{RULE_EXTENSION}"))
    }

    fn meta_path(&self) -> PathBuf {
        self.root.join(META_FILE)
    }

    fn read_meta(&self) -> Meta {
        let bytes = match std::fs::read(self.meta_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Meta::default(),
            Err(error) => {
                tracing::warn!(%error, "rules meta.json is unreadable; treating every rule as untitled");
                return Meta::default();
            }
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(%error, "rules meta.json is corrupt; starting from empty metadata");
            Meta::default()
        })
    }

    fn write_meta(&self, meta: &Meta) -> Result<()> {
        crate::storage::write(&self.meta_path(), &serde_json::to_vec_pretty(meta)?)?;
        Ok(())
    }
}

/// A rule read from disk plus whatever the metadata index knows about it. A
/// rule with no metadata entry falls back to its file name and mtime.
fn assemble(id: &str, knowledge: String, meta: Option<&RuleMeta>, path: &Path) -> RuleRecord {
    let meta = meta.cloned().unwrap_or_else(|| RuleMeta {
        title: id.to_owned(),
        created_at: file_modified_at(path),
        ..RuleMeta::default()
    });
    RuleRecord {
        id: id.to_owned(),
        knowledge,
        title: meta.title,
        created_at: meta.created_at,
        is_generated: meta.is_generated,
        git_origin: meta.git_origin,
    }
}

impl From<&RuleRecord> for RuleMeta {
    fn from(record: &RuleRecord) -> Self {
        Self {
            title: record.title.clone(),
            created_at: record.created_at.clone(),
            is_generated: record.is_generated,
            git_origin: record.git_origin.clone(),
        }
    }
}

fn journal_contains(journal: &[JournalEntry], id: &str, op: JournalOp) -> bool {
    journal.iter().any(|entry| entry.id == id && entry.op == op)
}

fn timestamp(created_at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(created_at).map_or(0, |time| time.timestamp_millis())
}

fn file_modified_at(path: &Path) -> String {
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .unwrap_or_else(|_| std::time::SystemTime::now());
    chrono::DateTime::<chrono::Utc>::from(modified)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn validate_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(Error::Protocol(format!("invalid rule id: {id:?}")));
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// The rule store behind every knowledge-base RPC.
#[derive(Clone)]
pub struct KnowledgeService {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for KnowledgeService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("KnowledgeService")
            .finish_non_exhaustive()
    }
}

struct Inner {
    store: RuleStore,
    /// Serializes replay, upstream I/O and the resulting local write.
    lock: tokio::sync::Mutex<()>,
    /// A separate disk lock: `run` is called while `lock` is already held.
    disk_lock: tokio::sync::Mutex<()>,
}

impl KnowledgeService {
    /// Opens the rule store under `root`.
    ///
    /// # Errors
    ///
    /// Fails when the rules directory cannot be created.
    pub fn with_root(root: PathBuf) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Inner {
                store: RuleStore::open(root)?,
                lock: tokio::sync::Mutex::new(()),
                disk_lock: tokio::sync::Mutex::new(()),
            }),
        })
    }

    /// The rules as Cursor sends them, read under the same lock as writes so a
    /// rule file and its metadata cannot be observed half-updated.
    pub async fn local_cursor_rules(&self) -> Vec<pb::CursorRule> {
        let records = match self.run(RuleStore::list).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(%error, "cannot read local rules; continuing without them");
                return Vec::new();
            }
        };
        records
            .into_iter()
            .filter(|record| !record.knowledge.trim().is_empty())
            .map(|record| pb::CursorRule {
                full_path: record.id,
                content: record.knowledge,
                source: i32::from(pb::CursorRuleSource::User),
                ..Default::default()
            })
            .collect()
    }

    /// Serializes a complete knowledge-base operation. The caller holds this
    /// guard across replay and upstream I/O; individual filesystem steps still
    /// go through `run`, which dispatches them to the blocking pool.
    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.inner.lock.lock().await
    }

    /// Runs one filesystem step of the operation holding the store lock. The
    /// blocking pool owns all directory and file I/O, never an async worker.
    pub async fn run<F, T>(&self, operation: F) -> Result<T>
    where
        F: FnOnce(&RuleStore) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || {
            let _guard = inner.disk_lock.blocking_lock();
            operation(&inner.store)
        })
        .await
        .map_err(|error| Error::context("rules task failed".to_owned(), error))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, knowledge: &str, created_at: &str) -> RuleRecord {
        RuleRecord {
            id: id.into(),
            knowledge: knowledge.into(),
            title: format!("title-{id}"),
            created_at: created_at.into(),
            is_generated: false,
            git_origin: String::new(),
        }
    }

    #[test]
    fn upserts_lists_and_removes_rules() {
        let root = tempfile::tempdir().unwrap();
        let store = RuleStore::open(root.path().join("rules")).unwrap();
        store
            .upsert(&record("100", "older", "2026-01-01T00:00:00.000Z"))
            .unwrap();
        store
            .upsert(&record("200", "newer", "2026-02-01T00:00:00.000Z"))
            .unwrap();
        let listed = store.list().unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|rule| rule.id.as_str())
                .collect::<Vec<_>>(),
            ["200", "100"]
        );
        store.remove("200").unwrap();
        assert!(store.get("200").unwrap().is_none());
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn local_cursor_rules_keep_their_identity_and_user_source() {
        let root = tempfile::tempdir().unwrap();
        let service = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        service
            .run(|store| {
                store.upsert(&record(
                    "local-rule",
                    "使用中文输出结果",
                    "2026-01-01T00:00:00.000Z",
                ))?;
                store.upsert(&record("blank", " \n ", "2026-02-01T00:00:00.000Z"))
            })
            .await
            .unwrap();
        let rules = service.local_cursor_rules().await;
        assert_eq!(rules.len(), 1, "blank rules must not reach the prompt");
        assert_eq!(rules[0].full_path, "local-rule");
        assert_eq!(rules[0].content, "使用中文输出结果");
        assert_eq!(rules[0].source, i32::from(pb::CursorRuleSource::User));
    }

    #[test]
    fn rejects_path_traversal_ids() {
        let root = tempfile::tempdir().unwrap();
        let store = RuleStore::open(root.path().join("rules")).unwrap();
        assert!(store.get("../escape").is_err());
        assert!(store.get("a/b").is_err());
        assert!(store.get("").is_err());
    }
}
