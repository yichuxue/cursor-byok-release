use sqlx::SqliteConnection;

use crate::{store::credentials::CredentialStore, Result};

pub(in crate::store) async fn replace(
    connection: &mut SqliteConnection,
    credentials: &CredentialStore,
    id: &str,
    reference: &str,
) -> Result<()> {
    let previous: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT credential_ref FROM channel_grants
         WHERE channel_id = ?1 AND credential_ref <> ?2",
    )
    .bind(id)
    .bind(reference)
    .fetch_all(&mut *connection)
    .await?;
    sqlx::query(
        "UPDATE channel_grants SET status = 'retired'
         WHERE channel_id = ? AND status <> 'retired'",
    )
    .bind(id)
    .execute(&mut *connection)
    .await?;
    sqlx::query("INSERT INTO channel_grants(channel_id, label, credential_ref) VALUES(?, '', ?)")
        .bind(id)
        .bind(reference)
        .execute(&mut *connection)
        .await?;
    for old_ref in previous {
        credentials
            .delete_if_unreferenced_on(&mut *connection, &old_ref)
            .await?;
    }
    Ok(())
}
