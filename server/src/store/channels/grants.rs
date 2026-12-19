use sqlx::SqliteConnection;

use crate::Result;

pub(in crate::store) async fn replace(
    connection: &mut SqliteConnection,
    id: &str,
    reference: &str,
) -> Result<()> {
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
        .execute(connection)
        .await?;
    Ok(())
}
