use laravel::prelude::*;

use crate::http::handlers::{admin, language};
use crate::http::middleware::admin_auth::require_admin;

pub fn routes(route: &mut Router) {
    route.redirect("/", "/admin");

    route.post("/language", language::choose);

    route.get("/admin/login", admin::login_form);
    route.post("/admin/login", admin::login_submit);
    route.post("/admin/logout", admin::logout);

    route.middleware(require_admin).group(|route| {
        route.get("/admin", admin::dashboard);

        route.get("/admin/doc-types", admin::doc_types_index);
        route.get("/admin/doc-types/new", admin::doc_types_new);
        route.post("/admin/doc-types", admin::doc_types_store);
        route.get("/admin/doc-types/{id}", admin::doc_types_edit);
        route.post("/admin/doc-types/{id}", admin::doc_types_update);
        route.post("/admin/doc-types/{id}/toggle", admin::doc_types_toggle);
        route.post("/admin/doc-types/{id}/delete", admin::doc_types_delete);
        route.post(
            "/admin/doc-types/{id}/new-version",
            admin::doc_types_new_version,
        );
        route.post("/admin/doc-types/{id}/filename", admin::doc_types_filename);
        route.post("/admin/doc-types/{id}/preview", admin::doc_types_preview);

        route.post("/admin/doc-types/{id}/templates", admin::templates_upload);
        route.post("/admin/doc-types/{id}/templates/typst", admin::templates_save_typst);
        route.post("/admin/templates/{id}/activate", admin::templates_activate);
        route.post("/admin/templates/{id}/toggle", admin::templates_toggle);
        route.post("/admin/templates/{id}/label", admin::templates_label);
        route.post("/admin/templates/{id}/delete", admin::templates_delete);
        route.get("/admin/templates/{id}/download", admin::templates_download);

        route.get("/admin/starters/d2p-typ", admin::starter_d2p_typ);
        route.get("/admin/starters/d2p-docx", admin::starter_d2p_docx);
        route.get("/admin/starters/d2p-schema", admin::starter_d2p_schema);

        route.get("/admin/users", admin::users_index);
        route.post("/admin/users", admin::users_store);
        route.post("/admin/users/{id}/name", admin::users_name);
        route.post("/admin/users/{id}/toggle", admin::users_toggle);
        route.post("/admin/users/{id}/role", admin::users_role);
        route.post("/admin/users/{id}/delete", admin::users_delete);

        route.get("/admin/logs", admin::logs_index);
        route.get("/admin/logs/{id}/download", admin::logs_download);
    });
}
