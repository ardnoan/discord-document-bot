use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("generation_logs", |table| {
            table.text("metrics_json").nullable();
        })
        .await
}
