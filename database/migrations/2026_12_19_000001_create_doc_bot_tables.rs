use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Allowed Discord users and roles (whitelist)
    tx.schema()
        .create("discord_users", |table| {
            table.id();
            table.string("discord_user_id").length(32).unique();
            table.string("username").nullable();
            table.string("full_name").nullable();
            table.string("role").default("user");
            table.boolean("is_allowed").default(true);
            table.timestamps();
        })
        .await?;

    // Dynamic document type definitions (zero-hardcode)
    tx.schema()
        .create("doc_types", |table| {
            table.id();
            table.string("slug").unique();
            table.string("name");
            table.text("description").nullable();
            table.string("output_format").default("pdf");
            table.string("input_mode").default("guided");
            table.text("schema_json");
            table.boolean("is_active").default(true);
            table.timestamps();
        })
        .await?;

    // Uploaded document templates (.typ for PDF or .docx for Word) stored in DB
    tx.schema()
        .create("doc_templates", |table| {
            table.id();
            table
                .foreign_id("doc_type_id")
                .references("doc_types")
                .cascade_on_delete();
            table.integer("version").default(1);
            table.string("filename");
            table.string("format");
            table.binary("content_bytes");
            table.boolean("is_active").default(false);
            table.timestamps();
            table.index(["doc_type_id", "format", "is_active"]);
        })
        .await?;

    // Active and historical user document sessions
    tx.schema()
        .create("doc_sessions", |table| {
            table.id();
            table.string("discord_user_id").length(32).index();
            table
                .foreign_id("doc_type_id")
                .references("doc_types")
                .cascade_on_delete();
            table.string("status").default("collecting_fields").index();
            table.string("current_step_key").nullable();
            table.text("fields_data").default("{}");
            table.timestamps();
        })
        .await?;

    // Draft photos referenced via Discord CDN URL (+ message metadata to refresh signed URLs)
    tx.schema()
        .create("session_photos", |table| {
            table.id();
            table
                .foreign_id("session_id")
                .references("doc_sessions")
                .cascade_on_delete();
            table.string("section_key").nullable();
            table.text("attachment_url");
            table.string("attachment_id").length(32).nullable();
            table.string("channel_id").length(32).nullable();
            table.string("message_id").length(32).nullable();
            table.text("caption").nullable();
            table.integer("sort_order").default(0);
            table.timestamps();
            table.index(["session_id", "sort_order"]);
        })
        .await?;

    // Audit log for generated documents
    tx.schema()
        .create("generation_logs", |table| {
            table.id();
            table.big_integer("session_id").nullable();
            table.string("discord_user_id").length(32);
            table.string("doc_type_slug");
            table.string("output_format");
            table.integer("photo_count").default(0);
            table.big_integer("duration_ms").default(0);
            table.string("status");
            table.text("error_message").nullable();
            table.timestamps();
        })
        .await?;

    Ok(())
}
