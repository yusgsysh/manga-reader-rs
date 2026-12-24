//! SQL statements embedded from the top-level `sql/` directory.
//!
//! Query files group statements under `-- name: <key>` markers; schema files
//! contain `;`-separated DDL statements.

use std::collections::HashMap;
use std::sync::OnceLock;

const QUERY_FILES: &[&str] = &[
    include_str!("../sql/auth.sql"),
    include_str!("../sql/bookshelf.sql"),
    include_str!("../sql/db.sql"),
    include_str!("../sql/gallery_cache.sql"),
    include_str!("../sql/prefill.sql"),
    include_str!("../sql/progress.sql"),
    include_str!("../sql/reset_admin.sql"),
    include_str!("../sql/sync.sql"),
    include_str!("../sql/tag_settings.sql"),
    include_str!("../sql/user_setting.sql"),
];

const SQLITE_SCHEMA: &str = include_str!("../sql/schema.sqlite.sql");
const POSTGRES_SCHEMA: &str = include_str!("../sql/schema.postgres.sql");

fn sections(content: &'static str) -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    let mut name: Option<&'static str> = None;
    let mut body_start = 0usize;
    let mut offset = 0usize;
    for line in content.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        if let Some(rest) = line.strip_prefix("-- name:") {
            if let Some(name) = name {
                out.push((name, content[body_start..line_start].trim()));
            }
            name = Some(rest.trim());
            body_start = offset;
        }
    }
    if let Some(name) = name {
        out.push((name, content[body_start..].trim()));
    }
    out
}

fn catalog() -> &'static HashMap<&'static str, &'static str> {
    static CATALOG: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut map = HashMap::new();
        for file in QUERY_FILES {
            for (name, body) in sections(file) {
                assert!(!body.is_empty(), "empty SQL statement {name:?}");
                assert!(
                    map.insert(name, body).is_none(),
                    "duplicate SQL statement {name:?}"
                );
            }
        }
        map
    })
}

/// Fetch a named SQL statement from `sql/`.
pub fn get(name: &str) -> &'static str {
    catalog()
        .get(name)
        .copied()
        .unwrap_or_else(|| panic!("missing SQL statement {name:?} in sql/"))
}

/// Fetch a named SQL template and substitute `{key}` placeholders.
pub fn render(name: &str, vars: &[(&str, &str)]) -> String {
    let mut sql = get(name).to_string();
    for (key, value) in vars {
        sql = sql.replace(&format!("{{{key}}}"), value);
    }
    sql
}

/// Return DDL statements for `sqlite` or `postgres`.
pub fn schema(driver: &str) -> Vec<String> {
    let content = if driver == "postgres" {
        POSTGRES_SCHEMA
    } else {
        SQLITE_SCHEMA
    };
    let cleaned = content
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    cleaned
        .split(';')
        .map(str::trim)
        .filter(|stmt| !stmt.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_and_schema_load() {
        assert_eq!(get("db.ping"), "SELECT 1");
        assert!(get("progress.select").contains("{where}"));
        assert_eq!(schema("sqlite").len(), 32);
        assert_eq!(schema("postgres").len(), 32);
    }
}
