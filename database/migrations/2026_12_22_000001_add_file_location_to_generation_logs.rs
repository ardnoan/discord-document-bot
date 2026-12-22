use laravel::db::Transaction;

/// Where the sent document is, so an admin can download it again. All nullable: older logs,
/// failed ones, and files whose location could not be read have none.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("generation_logs", |table| {
            table.string("filename").nullable();
            table.big_integer("file_size").nullable();
            table.string("file_platform").nullable();
            table.text("file_ref").nullable();
        })
        .await
}
