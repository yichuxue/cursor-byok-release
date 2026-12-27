//! Multi-provider Web Search dispatcher (`ByokModel`, `DuckDuckGo`, `Andi`,
//! `Grok`, `Exa`, `Tavily`, `Brave`, `Jina`, `Firecrawl`) with parallel merge +
//! deduplication and automatic `DuckDuckGo` fallback.

use std::{collections::HashSet, time::Duration};

use futures_util::future::join_all;
use serde_json::{Value, json};
use url::Url;

use crate::{calls::CallStore, providers::ProviderStore};

use super::{
    SearchOutput, WebSearchDocument,
    config::{GrokSearchProtocol, SearchProviderConfig, SearchProviderKind, WebSearchConfig},
    grok::{GrokSearchParams, search_grok},
    html::{parse_duckduckgo_html, truncate_chars},
    json_post,
    model_search::run_byok_model_search,
    read_json_response,
};

const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub(crate) struct SearchContext<'a> {
    pub client: &'a reqwest::Client,
    pub providers: &'a ProviderStore,
    pub calls: &'a CallStore,
    pub turn_model_id: &'a str,
    pub explanation: Option<&'a str>,
}

pub(crate) async fn execute_search(
    ctx: &SearchContext<'_>,
    config: &WebSearchConfig,
    search_term: &str,
) -> std::result::Result<SearchOutput, String> {
    let max_results = usize::try_from(config.max_results).unwrap_or(10);
    let runnable: Vec<&SearchProviderConfig> = config
        .providers
        .iter()
        .filter(|entry| entry.is_runnable())
        .collect();

    if runnable.is_empty() {
        let docs = search_duckduckgo(ctx.client, search_term, max_results, None).await?;
        return Ok(SearchOutput {
            answer: None,
            documents: docs,
        });
    }

    if config.parallel && runnable.len() > 1 {
        let settled = join_all(
            runnable
                .iter()
                .map(|provider| run_single_provider(ctx, provider, search_term, max_results)),
        )
        .await;
        let mut answers = Vec::new();
        let mut merged_docs = Vec::new();
        let mut errors = Vec::new();
        for (provider, outcome) in runnable.iter().zip(settled) {
            match outcome {
                Ok(output) => {
                    if let Some(answer) = output.answer {
                        answers.push(answer);
                    }
                    merged_docs.extend(output.documents);
                }
                Err(error) => {
                    tracing::warn!(provider = ?provider.kind, %error, "parallel web search provider failed");
                    errors.push(error);
                }
            }
        }
        let deduped = deduplicate_documents(merged_docs, max_results);
        if answers.is_empty() && deduped.is_empty() && !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let answer = (!answers.is_empty()).then(|| answers.join("\n\n"));
        return Ok(SearchOutput {
            answer,
            documents: deduped,
        });
    }

    let primary = runnable[0];
    match run_single_provider(ctx, primary, search_term, max_results).await {
        Ok(output) => Ok(output),
        Err(error) if primary.kind != SearchProviderKind::Duckduckgo => {
            tracing::warn!(
                provider = ?primary.kind,
                %error,
                "primary web search provider failed; falling back to DuckDuckGo"
            );
            let docs = search_duckduckgo(ctx.client, search_term, max_results, None).await?;
            Ok(SearchOutput {
                answer: None,
                documents: docs,
            })
        }
        Err(error) => Err(error),
    }
}

async fn run_single_provider(
    ctx: &SearchContext<'_>,
    provider: &SearchProviderConfig,
    search_term: &str,
    max_results: usize,
) -> std::result::Result<SearchOutput, String> {
    let base = provider.base_url.as_deref();
    let documents = match provider.kind {
        SearchProviderKind::ByokModel => {
            return run_byok_model_search(
                ctx.providers,
                ctx.calls,
                provider.model_id.as_deref(),
                provider.reasoning_effort.as_deref(),
                ctx.turn_model_id,
                search_term,
                ctx.explanation,
            )
            .await;
        }
        SearchProviderKind::Grok => {
            let params = GrokSearchParams {
                api_key: &provider.api_key,
                base_url: base,
                model: provider.model_id.as_deref(),
                protocol: provider
                    .grok_protocol
                    .unwrap_or(GrokSearchProtocol::Responses),
                include_x_search: provider.grok_x_search,
                max_results,
                explanation: ctx.explanation,
            };
            return search_grok(ctx.client, &params, search_term).await;
        }
        SearchProviderKind::Duckduckgo => {
            search_duckduckgo(ctx.client, search_term, max_results, base).await?
        }
        SearchProviderKind::Andi => {
            search_andi(
                ctx.client,
                &provider.api_key,
                search_term,
                max_results,
                base,
            )
            .await?
        }
        SearchProviderKind::Exa => {
            search_exa(
                ctx.client,
                &provider.api_key,
                search_term,
                max_results,
                base,
            )
            .await?
        }
        SearchProviderKind::Tavily => {
            search_tavily(
                ctx.client,
                &provider.api_key,
                search_term,
                max_results,
                base,
            )
            .await?
        }
        SearchProviderKind::Brave => {
            search_brave(
                ctx.client,
                &provider.api_key,
                search_term,
                max_results,
                base,
            )
            .await?
        }
        SearchProviderKind::Jina => {
            search_jina(
                ctx.client,
                &provider.api_key,
                search_term,
                max_results,
                base,
            )
            .await?
        }
        SearchProviderKind::Firecrawl => {
            search_firecrawl(
                ctx.client,
                &provider.api_key,
                search_term,
                max_results,
                base,
            )
            .await?
        }
    };
    Ok(SearchOutput {
        answer: None,
        documents,
    })
}

pub(crate) async fn search_duckduckgo(
    client: &reqwest::Client,
    search_term: &str,
    max_results: usize,
    base_url: Option<&str>,
) -> std::result::Result<Vec<WebSearchDocument>, String> {
    let base = base_url.map_or("https://html.duckduckgo.com", |s| s.trim_end_matches('/'));
    let mut url = Url::parse(&format!("{base}/html/"))
        .map_err(|error| format!("invalid DuckDuckGo URL: {error}"))?;
    url.query_pairs_mut().append_pair("q", search_term);
    let response = client
        .get(url)
        .timeout(SEARCH_TIMEOUT)
        .header("user-agent", BROWSER_USER_AGENT)
        .header("accept", "text/html")
        .send()
        .await
        .map_err(|error| format!("DuckDuckGo search failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("DuckDuckGo search failed: {}", response.status()));
    }
    let html = response
        .text()
        .await
        .map_err(|error| format!("DuckDuckGo read failed: {error}"))?;
    Ok(parse_duckduckgo_html(&html, max_results)
        .into_iter()
        .map(|item| WebSearchDocument {
            url: item.url,
            title: item.title,
            text: item.chunk,
        })
        .collect())
}

pub(crate) async fn search_andi(
    client: &reqwest::Client,
    api_key: &str,
    search_term: &str,
    max_results: usize,
    base_url: Option<&str>,
) -> std::result::Result<Vec<WebSearchDocument>, String> {
    let base = base_url.map_or("https://api.andiai.com", |s| s.trim_end_matches('/'));
    let mut url = Url::parse(&format!("{base}/api/v1/search"))
        .map_err(|error| format!("invalid Andi URL: {error}"))?;
    url.query_pairs_mut()
        .append_pair("q", search_term)
        .append_pair("limit", &max_results.to_string())
        .append_pair("format", "json")
        .append_pair("extracts", "true");
    let response = client
        .get(url)
        .timeout(SEARCH_TIMEOUT)
        .header("accept", "application/json")
        .header("x-api-key", api_key.trim())
        .send()
        .await
        .map_err(|error| format!("Andi search failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Andi search failed: {}", response.status()));
    }
    let payload = read_json_response(response, "Andi").await?;
    let items = payload
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let url = json_str(&item, "link").or_else(|| json_str(&item, "url"))?;
            let title = json_str(&item, "title")
                .or_else(|| json_str(&item, "source"))
                .unwrap_or_else(|| url.clone());
            let extracts = item
                .get("extracts")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|s| !s.is_empty());
            let text = extracts
                .or_else(|| json_str(&item, "desc"))
                .or_else(|| json_str(&item, "snippet"))
                .or_else(|| json_str(&item, "description"))
                .unwrap_or_default();
            Some(WebSearchDocument {
                url,
                title,
                text: truncate_chars(&text, 1000).to_owned(),
            })
        })
        .collect())
}

pub(crate) async fn search_exa(
    client: &reqwest::Client,
    api_key: &str,
    search_term: &str,
    max_results: usize,
    base_url: Option<&str>,
) -> std::result::Result<Vec<WebSearchDocument>, String> {
    let base = base_url.map_or("https://api.exa.ai", |s| s.trim_end_matches('/'));
    let response = json_post(
        client,
        &format!("{base}/search"),
        SEARCH_TIMEOUT,
        &json!({
            "query": search_term,
            "numResults": max_results,
            "contents": { "highlights": true },
        }),
    )
    .header("x-api-key", api_key)
    .send()
    .await
    .map_err(|error| format!("Exa search failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Exa search failed: {}", response.status()));
    }
    let payload = read_json_response(response, "Exa").await?;
    let items = payload
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let url = json_str(&item, "url")?;
            let title = json_str(&item, "title")?;
            let highlights = item
                .get("highlights")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|s| !s.is_empty());
            let text = highlights
                .or_else(|| json_str(&item, "summary"))
                .or_else(|| json_str(&item, "text"))
                .unwrap_or_default();
            Some(WebSearchDocument {
                url,
                title,
                text: truncate_chars(&text, 1000).to_owned(),
            })
        })
        .collect())
}

pub(crate) async fn search_tavily(
    client: &reqwest::Client,
    api_key: &str,
    search_term: &str,
    max_results: usize,
    base_url: Option<&str>,
) -> std::result::Result<Vec<WebSearchDocument>, String> {
    let base = base_url.map_or("https://api.tavily.com", |s| s.trim_end_matches('/'));
    let response = json_post(
        client,
        &format!("{base}/search"),
        SEARCH_TIMEOUT,
        &json!({
            "api_key": api_key,
            "query": search_term,
            "max_results": max_results,
        }),
    )
    .send()
    .await
    .map_err(|error| format!("Tavily search failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Tavily search failed: {}", response.status()));
    }
    let payload = read_json_response(response, "Tavily").await?;
    let items = payload
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let url = json_str(&item, "url")?;
            let title = json_str(&item, "title")?;
            let text = json_str(&item, "content").unwrap_or_default();
            Some(WebSearchDocument {
                url,
                title,
                text: truncate_chars(&text, 1000).to_owned(),
            })
        })
        .collect())
}

pub(crate) async fn search_brave(
    client: &reqwest::Client,
    api_key: &str,
    search_term: &str,
    max_results: usize,
    base_url: Option<&str>,
) -> std::result::Result<Vec<WebSearchDocument>, String> {
    let base = base_url.map_or("https://api.search.brave.com", |s| s.trim_end_matches('/'));
    let mut url = Url::parse(&format!("{base}/res/v1/web/search"))
        .map_err(|error| format!("invalid Brave URL: {error}"))?;
    url.query_pairs_mut()
        .append_pair("q", search_term)
        .append_pair("count", &max_results.to_string())
        .append_pair("extra_snippets", "1");
    let response = client
        .get(url)
        .timeout(SEARCH_TIMEOUT)
        .header("accept", "application/json")
        .header("x-subscription-token", api_key)
        .send()
        .await
        .map_err(|error| format!("Brave search failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Brave search failed: {}", response.status()));
    }
    let payload = read_json_response(response, "Brave").await?;
    let items = payload
        .get("web")
        .and_then(|web| web.get("results"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let url = json_str(&item, "url")?;
            let title = json_str(&item, "title")?;
            let mut parts = Vec::new();
            if let Some(description) = json_str(&item, "description") {
                parts.push(description);
            }
            if let Some(snippets) = item.get("extra_snippets").and_then(Value::as_array) {
                for snippet in snippets.iter().filter_map(Value::as_str) {
                    if !snippet.trim().is_empty() {
                        parts.push(snippet.to_owned());
                    }
                }
            }
            let text = parts.join("\n");
            Some(WebSearchDocument {
                url,
                title,
                text: truncate_chars(&text, 1000).to_owned(),
            })
        })
        .collect())
}

pub(crate) async fn search_jina(
    client: &reqwest::Client,
    api_key: &str,
    search_term: &str,
    max_results: usize,
    base_url: Option<&str>,
) -> std::result::Result<Vec<WebSearchDocument>, String> {
    let base = base_url.map_or("https://s.jina.ai", |s| s.trim_end_matches('/'));
    let mut request = json_post(
        client,
        &format!("{base}/"),
        SEARCH_TIMEOUT,
        &json!({
            "q": search_term,
            "num": max_results,
        }),
    )
    .header("accept", "application/json")
    .header("x-respond-with", "no-content");
    if !api_key.trim().is_empty() {
        request = request.header("authorization", format!("Bearer {}", api_key.trim()));
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("Jina search failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Jina search failed: {}", response.status()));
    }
    let payload = read_json_response(response, "Jina").await?;
    let items = payload
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let url = json_str(&item, "url")?;
            let title = json_str(&item, "title")?;
            let text = json_str(&item, "description")
                .or_else(|| json_str(&item, "content"))
                .unwrap_or_default();
            Some(WebSearchDocument {
                url,
                title,
                text: truncate_chars(&text, 1000).to_owned(),
            })
        })
        .collect())
}

pub(crate) async fn search_firecrawl(
    client: &reqwest::Client,
    api_key: &str,
    search_term: &str,
    max_results: usize,
    base_url: Option<&str>,
) -> std::result::Result<Vec<WebSearchDocument>, String> {
    let base = base_url.map_or("https://api.firecrawl.dev", |s| s.trim_end_matches('/'));
    let response = json_post(
        client,
        &format!("{base}/v1/search"),
        SEARCH_TIMEOUT,
        &json!({
            "query": search_term,
            "limit": max_results,
        }),
    )
    .header("authorization", format!("Bearer {}", api_key.trim()))
    .send()
    .await
    .map_err(|error| format!("Firecrawl search failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Firecrawl search failed: {}", response.status()));
    }
    let payload = read_json_response(response, "Firecrawl").await?;
    let items = payload
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let url = json_str(&item, "url")?;
            let title = json_str(&item, "title").or_else(|| {
                item.get("metadata")
                    .and_then(|meta| json_str(meta, "title"))
            })?;
            let text = json_str(&item, "markdown")
                .or_else(|| json_str(&item, "content"))
                .or_else(|| json_str(&item, "description"))
                .unwrap_or_default();
            Some(WebSearchDocument {
                url,
                title,
                text: truncate_chars(&text, 1000).to_owned(),
            })
        })
        .collect())
}

pub(crate) fn deduplicate_documents(
    results: Vec<WebSearchDocument>,
    max_results: usize,
) -> Vec<WebSearchDocument> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::new();
    for doc in results {
        if deduped.len() >= max_results {
            break;
        }
        let key = Url::parse(&doc.url).map_or_else(
            |_| doc.url.clone(),
            |parsed| {
                let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
                format!("{host}{}", parsed.path())
            },
        );
        if seen.insert(key) {
            deduped.push(doc);
        }
    }
    deduped
}

fn json_str(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{WebSearchDocument, deduplicate_documents, json_str};

    fn doc(url: &str, title: &str, text: &str) -> WebSearchDocument {
        WebSearchDocument {
            url: url.to_owned(),
            title: title.to_owned(),
            text: text.to_owned(),
        }
    }

    #[test]
    fn deduplicate_documents_keeps_first_provider_order_and_respects_limit() {
        let guide = doc("https://Docs.Example.com/a?utm=p1#top", "P1 Guide", "first");
        let homepage = doc("https://example.org", "P1 Root", "root");
        let chapter = doc("https://docs.example.com/b", "P2 Next", "distinct");

        let deduped = deduplicate_documents(
            vec![
                guide.clone(),
                homepage.clone(),
                doc("http://docs.example.com/a?ref=p2", "Dup Guide", "second"),
                doc("https://EXAMPLE.ORG/?page=2#s", "Dup Root", "dup"),
                chapter.clone(),
                doc("https://other.example/c", "Overflow", "capped"),
            ],
            3,
        );

        assert_eq!(
            deduped,
            [guide, homepage, chapter],
            "first-seen provider docs should win without wasting limit slots"
        );
        assert_eq!(
            deduplicate_documents(vec![doc("https://example.com/a", "A", "x")], 0).len(),
            0
        );
    }

    #[test]
    fn deduplicate_documents_handles_missing_and_invalid_urls_by_raw_fallback() {
        let empty = doc("", "First No URL", "snippet a");
        let spaces = doc("   ", "Blank URL", "snippet c");
        let malformed = doc("not a url", "First Raw", "raw 1");
        let valid = doc("https://example.com/valid", "Valid URL", "ok");

        let deduped = deduplicate_documents(
            vec![
                empty.clone(),
                doc("", "Second No URL", "snippet b"),
                spaces.clone(),
                malformed.clone(),
                doc("not a url", "Dup Raw", "raw 2"),
                valid.clone(),
            ],
            10,
        );

        assert_eq!(
            deduped,
            [empty, spaces, malformed, valid],
            "empty and unparseable URLs should deduplicate by raw string in order"
        );
    }

    #[test]
    fn json_str_trims_valid_strings_and_rejects_missing_or_blank_fields() {
        let item = json!({
            "url": "  https://example.com/docs  ",
            "empty": "",
            "blank": " \t\n ",
            "null": null,
            "num": 42,
        });

        assert_eq!(
            json_str(&item, "url").as_deref(),
            Some("https://example.com/docs"),
            "valid string field should be trimmed"
        );
        for key in ["empty", "blank", "null", "num", "missing"] {
            assert_eq!(json_str(&item, key), None, "field {key} should be rejected");
        }
    }
}
