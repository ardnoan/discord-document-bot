use laravel::config::database::{Database, Source};
use laravel::config::{self, Env};

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);
    if let Some(connection) = database.connections.get_mut(&database.default)
        && let Source::Url(url) = &mut connection.source
    {
        *url = one_trip_per_query(url);
    }
    database
}

/// Preparing a statement costs a round trip of its own, on every new connection. The database can
/// be far away (0.2 s per trip) and connections are often new, so queries go out in one trip.
fn one_trip_per_query(url: &str) -> String {
    let postgres = url.starts_with("postgres://") || url.starts_with("postgresql://");
    if !postgres || url.contains("statement_cache_capacity") {
        return url.into();
    }
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}statement_cache_capacity=0")
}

#[cfg(test)]
mod tests {
    use super::one_trip_per_query;

    #[test]
    fn only_postgres_urls_change() {
        for (url, expected) in [
            (
                "postgres://a:b@h/db",
                "postgres://a:b@h/db?statement_cache_capacity=0",
            ),
            (
                "postgresql://a:b@h/db?sslmode=require",
                "postgresql://a:b@h/db?sslmode=require&statement_cache_capacity=0",
            ),
            (
                "postgres://h/db?statement_cache_capacity=50",
                "postgres://h/db?statement_cache_capacity=50",
            ),
            ("sqlite::memory:", "sqlite::memory:"),
        ] {
            assert_eq!(one_trip_per_query(url), expected);
        }
    }
}
