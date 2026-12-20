use std::path::Path;

use sqlx::SqliteConnection;

use crate::{store::Store, Error, Result};

#[cfg(test)]
mod legacy_tests;

pub(super) async fn integrity(connection: &mut SqliteConnection) -> Result<()> {
    let status: String = sqlx::query_scalar("PRAGMA main.integrity_check(1)")
        .fetch_one(&mut *connection)
        .await?;
    if status != "ok"
        || sqlx::query("PRAGMA main.foreign_key_check")
            .fetch_optional(connection)
            .await?
            .is_some()
    {
        return Err(Error::Store(
            "SQLite integrity or foreign key check failed".into(),
        ));
    }
    Ok(())
}

pub(super) async fn attach(connection: &mut SqliteConnection, path: &Path) -> Result<()> {
    let mut url = url::Url::from_file_path(path)
        .map_err(|_| Error::Store("invalid database backup location".into()))?;
    url.set_query(Some("mode=ro&immutable=1"));
    sqlx::query("ATTACH DATABASE ? AS original")
        .bind(url.as_str())
        .execute(connection)
        .await?;
    Ok(())
}

pub(super) async fn upgrade(connection: &mut SqliteConnection, version: i64) -> Result<()> {
    for table in [
        "service_settings",
        "llm_calls",
        "llm_call_requests",
        "llm_call_response_chunks",
        "cursor_run_traces",
        "cursor_run_trace_artifacts",
        "blobs",
        "blob_edges",
        "conversations",
        "messages",
        "runs",
        "tool_rounds",
        "tool_round_calls",
        "input_anchors",
        "conversation_checkpoints",
        "checkpoint_messages",
    ] {
        unchanged(connection, table, version).await?;
    }
    if version >= 1008 {
        unchanged(connection, "llm_call_attempts", version).await?;
    } else if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM main.llm_call_attempts)")
        .fetch_one(&mut *connection)
        .await?
    {
        return Err(Error::Store("upgrade created historical attempts".into()));
    }
    if version >= 1011 {
        unchanged(connection, "model_pricing", version).await?;
    }
    if version >= 4 {
        unchanged(connection, "model_configs", version).await?;
    } else {
        converted_providers(connection).await?;
    }
    if version < 1001 {
        converted_models(connection, version).await?;
    } else {
        unchanged(connection, "channel_models", version).await?;
        unchanged(connection, "model_channels", version).await?;
        if version == 1001 {
            repaired_protocols(connection).await?;
        }
    }
    if version >= 1017 {
        unchanged(connection, "channel_grants", version).await?;
    } else {
        converted_grants(connection, version).await?;
    }
    if version >= 1027 {
        unchanged(connection, "credentials", version).await?;
    } else if version >= super::credentials::VERSION
        && sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM main.credentials)")
            .fetch_one(&mut *connection)
            .await?
    {
        return Err(Error::Store(
            "upgrade created unexpected credentials".into(),
        ));
    }
    let summaries = Store::summaries_on(connection).await?;
    let default: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(value_json, '$') FROM original.service_settings WHERE setting_key = ?",
    )
    .bind(crate::store::settings::DEFAULT_MODEL_ID_KEY)
    .fetch_optional(&mut *connection)
    .await?
    .flatten();
    if let Some(id) = default {
        let was_available: bool = if version >= 1001 {
            sqlx::query_scalar(
                "SELECT COALESCE((SELECT selected FROM original.channel_models WHERE model_hash = ?1),
                    EXISTS(SELECT 1 FROM original.model_configs WHERE model_hash = ?1))",
            ).bind(&id).fetch_one(&mut *connection).await?
        } else if version >= 4 {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM original.model_configs WHERE model_hash = ?)",
            )
            .bind(&id)
            .fetch_one(&mut *connection)
            .await?
        } else {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM original.provider_models WHERE model_hash = ? AND enabled = 1)")
                .bind(&id).fetch_one(&mut *connection).await?
        };
        if was_available
            != summaries
                .iter()
                .any(|model| model.model_hash == id && model.is_default)
        {
            return Err(Error::Store(
                "default model availability changed during upgrade".into(),
            ));
        }
    }
    Ok(())
}

async fn unchanged(connection: &mut SqliteConnection, table: &str, version: i64) -> Result<()> {
    let source = if version < 6 {
        table.replace("checkpoint", "revision")
    } else {
        table.into()
    };
    let columns: Vec<(String, i64)> =
        sqlx::query_as("SELECT name, pk FROM pragma_table_info(?, 'original') ORDER BY cid")
            .bind(&source)
            .fetch_all(&mut *connection)
            .await?;
    let mut keys = Vec::new();
    let mut changes = Vec::new();
    for (name, primary) in columns {
        let before = name.replace('"', "\"\"");
        let after = if version < 6 {
            before.replace("revision_id", "checkpoint_id")
        } else {
            before.clone()
        };
        if primary > 0 {
            keys.push(format!("current.\"{after}\" = prior.\"{before}\""));
        } else if version < super::credentials::VERSION
            && table == "service_settings"
            && name == "value_json"
        {
            changes.push("(prior.setting_key NOT IN ('external_api','outbound_proxy') AND current.value_json IS NOT prior.value_json)".into());
        } else if !converted_column(table, &name, version) {
            changes.push(format!("current.\"{after}\" IS NOT prior.\"{before}\""));
        }
    }
    if keys.is_empty() {
        return Err(Error::Store(format!(
            "missing identity in backup table {source}"
        )));
    }
    if table == "llm_calls" && version < 1025 {
        changes.push("current.context_window_tokens IS NOT NULL".into());
    }
    if table == "channel_models" && version < 1026 {
        changes.push("current.declared_context_window_tokens IS NOT NULL".into());
    }
    if table == "llm_call_attempts" && version < 1018 {
        changes.push("current.deployment_grant_id IS NOT NULL".into());
    }
    if table == "llm_call_attempts" && version < 1024 {
        changes.push("current.max_output_tokens IS NOT NULL".into());
    }
    if table == "blobs" && version < 1019 {
        changes.push("current.trace_only IS NOT 0".into());
    }
    changes.push("current.rowid IS NULL".into());
    let different: bool = sqlx::query_scalar(&format!(
        "SELECT (SELECT COUNT(*) FROM original.{source}) != (SELECT COUNT(*) FROM main.{table})
            OR EXISTS(SELECT 1 FROM original.{source} AS prior
                LEFT JOIN main.{table} AS current ON {} WHERE {})",
        keys.join(" AND "),
        changes.join(" OR "),
    ))
    .fetch_one(connection)
    .await?;
    if different {
        return Err(Error::Store(format!(
            "upgrade changed existing rows in {table}"
        )));
    }
    Ok(())
}

fn converted_column(table: &str, name: &str, version: i64) -> bool {
    match (table, name) {
        ("model_channels", "protocol") => version == 1001,
        ("model_configs" | "model_channels", "api_key") => version < super::credentials::VERSION,
        ("model_channels", "credential_ref") => version == super::credentials::VERSION,
        _ => false,
    }
}

async fn converted_grants(connection: &mut SqliteConnection, version: i64) -> Result<()> {
    let invalid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM main.channel_grants
            WHERE grant_id <= 0 OR label <> '' OR status <> 'enabled' OR generation <> 0)
         OR EXISTS(SELECT 1 FROM main.llm_call_attempts WHERE channel_grant_id IS NOT NULL)",
    )
    .fetch_one(&mut *connection)
    .await?;
    if invalid {
        return Err(Error::Store(
            "unexpected channel grant state after upgrade".into(),
        ));
    }
    if version == super::credentials::VERSION {
        let mismatch: bool = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM main.channel_grants) !=
                    (SELECT COUNT(*) FROM original.model_channels WHERE credential_ref <> '')
             OR EXISTS(SELECT 1 FROM original.model_channels AS prior
                LEFT JOIN main.channel_grants AS current USING(channel_id)
                WHERE prior.credential_ref IS NOT COALESCE(current.credential_ref, ''))",
        )
        .fetch_one(connection)
        .await?;
        if mismatch {
            return Err(Error::Store(
                "channel grant references changed during upgrade".into(),
            ));
        }
    }
    Ok(())
}

async fn repaired_protocols(connection: &mut SqliteConnection) -> Result<()> {
    let mismatch: bool = sqlx::query_scalar(
        "WITH expected AS (
            SELECT prior.channel_id, CASE WHEN prior.protocol = 'openai-chat'
                AND length(prior.channel_id) = 15
                AND prior.channel_id = printf('legacy-%08d', CAST(substr(prior.channel_id, 8) AS INTEGER))
                AND prior.created_at_ms = MIN(model.created_at_ms)
                AND prior.updated_at_ms = MAX(model.updated_at_ms)
                AND prior.name = COALESCE(MAX(NULLIF(trim(model.group_name), '')),
                    'Legacy ' || CAST(substr(prior.channel_id, 8) AS INTEGER))
                AND COUNT(*) = COUNT(model.model_hash)
                AND MIN(member.selected = 1 AND member.model_id = model.model_id
                    AND member.sort_order = model.sort_order AND member.created_at_ms = model.created_at_ms
                    AND model.model_type = 'openai' AND model.openai_endpoint = '/v1/responses'
                    AND model.base_url = prior.base_url AND model.use_full_url = prior.use_full_url
                    AND model.api_key = prior.api_key)
                THEN 'openai-responses' ELSE prior.protocol END AS protocol
            FROM original.model_channels AS prior
            LEFT JOIN original.channel_models AS member USING(channel_id)
            LEFT JOIN original.model_configs AS model USING(model_hash)
            GROUP BY prior.channel_id
        ) SELECT EXISTS(SELECT 1 FROM expected JOIN main.model_channels AS current USING(channel_id)
                        WHERE expected.protocol IS NOT current.protocol)",
    )
    .fetch_one(connection)
    .await?;
    if mismatch {
        return Err(Error::Store(
            "unexpected channel protocol after upgrade".into(),
        ));
    }
    Ok(())
}

async fn converted_providers(connection: &mut SqliteConnection) -> Result<()> {
    let mismatch: bool = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM original.provider_models) != (SELECT COUNT(*) FROM main.model_configs)
         OR EXISTS (SELECT 1 FROM original.provider_models AS prior
            LEFT JOIN original.provider_endpoints AS endpoint USING(provider_id)
            LEFT JOIN main.model_configs AS current USING(model_hash)
            WHERE endpoint.provider_id IS NULL OR current.model_hash IS NULL
               OR prior.model_id != current.model_id
               OR prior.display_name != current.display_name
               OR current.base_url IS NOT CASE
                    WHEN prior.request_url = '' THEN endpoint.base_url
                    WHEN prior.request_url LIKE 'http://%' OR prior.request_url LIKE 'https://%' THEN prior.request_url
                    ELSE replace(rtrim(endpoint.base_url, '/') || '/' || ltrim(prior.request_url, '/'), '/v1/v1/', '/v1/')
                  END
               OR current.use_full_url IS NOT (prior.request_url <> '')
               OR prior.endpoint_type != CASE WHEN current.model_type = 'anthropic' THEN 'anthropic'
                   WHEN current.openai_endpoint = '/v1/responses' THEN 'openai-responses' ELSE 'openai-chat' END)",
    ).fetch_one(connection).await?;
    if mismatch {
        return Err(Error::Store(
            "provider conversion changed an original model".into(),
        ));
    }
    Ok(())
}

async fn converted_models(connection: &mut SqliteConnection, version: i64) -> Result<()> {
    let selected = if version < 4 {
        "(SELECT enabled FROM original.provider_models WHERE model_hash = model.model_hash)"
    } else {
        "1"
    };
    let mismatch: bool = sqlx::query_scalar(&format!(
        "SELECT (SELECT COUNT(*) FROM main.model_configs) != (SELECT COUNT(*) FROM main.channel_models)
         OR EXISTS (SELECT 1 FROM main.model_configs AS model
            LEFT JOIN main.channel_models AS member ON model.model_hash = member.model_hash
            LEFT JOIN main.model_channels AS channel ON member.channel_id = channel.channel_id
            LEFT JOIN main.channel_grants AS source ON channel.channel_id = source.channel_id
            WHERE channel.channel_id IS NULL OR member.selected IS NOT {selected}
                OR model.model_id != member.model_id OR model.sort_order != member.sort_order
                OR member.declared_context_window_tokens IS NOT NULL
                OR model.base_url != channel.base_url OR model.use_full_url != channel.use_full_url
                OR model.credential_ref IS NOT COALESCE(source.credential_ref, '')
                OR channel.protocol != CASE WHEN model.model_type = 'anthropic' THEN 'anthropic'
                    WHEN model.openai_endpoint = '/v1/responses' THEN 'openai-responses' ELSE 'openai-chat' END)
         OR EXISTS (SELECT 1 FROM main.model_channels AS channel WHERE NOT EXISTS (
             SELECT 1 FROM main.channel_models WHERE channel_id = channel.channel_id))",
    )).fetch_one(connection).await?;
    if mismatch {
        return Err(Error::Store(
            "channel conversion changed model configuration or protocol".into(),
        ));
    }
    Ok(())
}
