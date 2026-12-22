use laravel::db::Transaction;

/// The language a user chose with `/language`; null = the bot's default.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("discord_users", |table| {
            table.string("language").nullable();
        })
        .await
}
