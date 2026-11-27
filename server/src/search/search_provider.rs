//! Implements the configured external search provider adapter.
use std::{
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use semble_core::{ContentType, FindRelatedRequest, SearchEngine, SearchRequest, SembleConfig};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::{store::Store, Error, Result};

const ENGINE_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

static ENGINE: Mutex<Option<Arc<SearchEngine>>> = Mutex::const_new(None);
static ACTIVE_QUERIES: AtomicUsize = AtomicUsize::new(0);
static ENGINE_GENERATION: AtomicU64 = AtomicU64::new(0);

struct ActiveQueryGuard;

impl ActiveQueryGuard {
    fn acquire() -> Self {
        ACTIVE_QUERIES.fetch_add(1, Ordering::AcqRel);
        ENGINE_GENERATION.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for ActiveQueryGuard {
    fn drop(&mut self) {
        if ACTIVE_QUERIES.fetch_sub(1, Ordering::AcqRel) == 1 {
            schedule_engine_reap();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ContentSelection {
    #[default]
    Code,
    Docs,
    Config,
    All,
}

#[derive(Debug, Deserialize)]
struct SearchArguments {
    query: String,
    repo: String,
    #[serde(default = "default_top_k")]
    top_k: usize,
    #[serde(default = "default_snippet_lines")]
    max_snippet_lines: Option<usize>,
    #[serde(default)]
    content: ContentSelection,
}

#[derive(Debug, Deserialize)]
struct FindRelatedArguments {
    repo: String,
    file_path: String,
    line: usize,
    #[serde(default = "default_top_k")]
    top_k: usize,
    #[serde(default = "default_snippet_lines")]
    max_snippet_lines: Option<usize>,
    #[serde(default)]
    content: ContentSelection,
}

enum Operation {
    Search(SearchArguments),
    FindRelated(FindRelatedArguments),
}

pub(crate) async fn execute(
    tool_name: &str,
    arguments: Value,
    store: Option<Store>,
) -> std::result::Result<Value, String> {
    let operation = match tool_name {
        "semblesearch" => {
            Operation::Search(serde_json::from_value(arguments).map_err(|error| error.to_string())?)
        }
        "semblefindrelated" => Operation::FindRelated(
            serde_json::from_value(arguments).map_err(|error| error.to_string())?,
        ),
        _ => return Err(format!("unsupported Semble tool: {tool_name}")),
    };
    let _active = ActiveQueryGuard::acquire();
    let engine = engine(store).await.map_err(|error| error.to_string())?;
    tokio::task::spawn_blocking(move || match operation {
        Operation::Search(arguments) => engine
            .search(SearchRequest {
                query: arguments.query,
                repo: arguments.repo.into(),
                top_k: arguments.top_k,
                max_snippet_lines: arguments.max_snippet_lines,
                content: content(arguments.content),
            })
            .and_then(json_value),
        Operation::FindRelated(arguments) => engine
            .find_related(FindRelatedRequest {
                repo: arguments.repo.into(),
                file_path: arguments.file_path,
                line: arguments.line,
                top_k: arguments.top_k,
                max_snippet_lines: arguments.max_snippet_lines,
                content: content(arguments.content),
            })
            .and_then(json_value),
    })
    .await
    .map_err(|error| format!("Semble search worker failed: {error}"))?
    .map_err(|error| error.to_string())
}

async fn engine(store: Option<Store>) -> Result<Arc<SearchEngine>> {
    let mut cached = ENGINE.lock().await;
    if let Some(engine) = cached.as_ref() {
        return Ok(engine.clone());
    }
    let builder = match store {
        Some(store) => crate::network::blocking_client_builder(&store).await?,
        None => reqwest::blocking::Client::builder().use_native_tls(),
    };
    let loaded = tokio::task::spawn_blocking(move || {
        let client = builder.build()?;
        SearchEngine::load_default_with_client(SembleConfig::default(), &client)
            .map(Arc::new)
            .map_err(|error| Error::Config(format!("load Semble search engine: {error}")))
    })
    .await
    .map_err(|error| Error::Config(format!("load Semble search engine: {error}")))??;
    *cached = Some(loaded.clone());
    Ok(loaded)
}

fn schedule_engine_reap() {
    let generation = ENGINE_GENERATION
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        tokio::time::sleep(ENGINE_IDLE_TIMEOUT).await;
        if ENGINE_GENERATION.load(Ordering::Acquire) != generation
            || ACTIVE_QUERIES.load(Ordering::Acquire) != 0
        {
            return;
        }
        let mut cached = ENGINE.lock().await;
        if ENGINE_GENERATION.load(Ordering::Acquire) == generation
            && ACTIVE_QUERIES.load(Ordering::Acquire) == 0
        {
            cached.take();
        }
    });
}

fn json_value(response: semble_core::SearchResponse) -> semble_core::Result<Value> {
    serde_json::to_value(response)
        .map_err(|error| semble_core::Error::Serialization(error.to_string()))
}

fn content(selection: ContentSelection) -> Vec<ContentType> {
    match selection {
        ContentSelection::Code => vec![ContentType::Code],
        ContentSelection::Docs => vec![ContentType::Docs],
        ContentSelection::Config => vec![ContentType::Config],
        ContentSelection::All => vec![ContentType::Code, ContentType::Docs, ContentType::Config],
    }
}

fn default_top_k() -> usize {
    5
}

fn default_snippet_lines() -> Option<usize> {
    Some(10)
}
