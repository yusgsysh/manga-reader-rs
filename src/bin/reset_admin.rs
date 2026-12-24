//! Reset an existing administrator password directly in the database and clear
//! TOTP/recovery codes. Never prints the password or its hash.

use std::io::Read;

use manga_reader::config;
use manga_reader::crypto::hash_password;
use manga_reader::db::{col_blob, ts_arg, Arg, Db};

fn env_or(key: &str, fallback: &str) -> String {
    match std::env::var(key) {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => fallback.to_string(),
    }
}

fn bind_uuid_arg(bytes: &[u8]) -> Arg {
    Arg::Blob(bytes.to_vec())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("reset-admin: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut driver = env_or("MANGA_READER_DB_DRIVER", "sqlite");
    let mut path = env_or("MANGA_READER_DB_PATH", "data/manga-reader.db");
    let mut dsn = std::env::var("MANGA_READER_DB_DSN").unwrap_or_default();
    if dsn.trim().is_empty() {
        dsn = std::env::var("DATABASE_URL").unwrap_or_default();
    }
    let mut username = "admin".to_string();
    let mut password_file = String::new();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < args.len() {
        let flag = args[i].as_str();
        if flag == "-h" || flag == "--help" {
            println!("Usage: reset-admin [-driver sqlite|postgres] [-db path] [-dsn dsn] [-username admin] [-password-file path]");
            return Ok(());
        }
        let needs_value = matches!(
            flag,
            "-driver"
                | "--driver"
                | "-db"
                | "--db"
                | "-dsn"
                | "--dsn"
                | "-username"
                | "--username"
                | "-password-file"
                | "--password-file"
        );
        if !needs_value {
            return Err(format!("unknown flag {flag}"));
        }
        if i + 1 >= args.len() {
            return Err(format!("missing value for {flag}"));
        }
        let value = args[i + 1].clone();
        match flag {
            "-driver" | "--driver" => driver = value,
            "-db" | "--db" => path = value,
            "-dsn" | "--dsn" => dsn = value,
            "-username" | "--username" => username = value,
            "-password-file" | "--password-file" => password_file = value,
            _ => unreachable!(),
        }
        i += 2;
    }

    let password = read_password(&password_file)?;
    if password.len() < 8 {
        return Err("new password must be at least 8 characters".to_string());
    }

    driver = driver.trim().to_ascii_lowercase();
    if driver == "pg" || driver == "postgresql" {
        driver = "postgres".to_string();
    }
    let chosen_dsn = if !dsn.trim().is_empty() {
        dsn.trim().to_string()
    } else {
        path
    };

    let runtime = tokio::runtime::Runtime::new().map_err(|e| format!("start runtime: {e}"))?;
    let target_username = username.clone();
    runtime.block_on(async move {
        let db = Db::new(&driver, &chosen_dsn)
            .await
            .map_err(|e| format!("open database: {e}"))?;
        reset_password(&db, &target_username, &password).await
    })?;
    eprintln!("password reset and TOTP cleared for user {username:?}");
    Ok(())
}

fn read_password(path: &str) -> Result<String, String> {
    if !path.is_empty() {
        let data = std::fs::read_to_string(path).map_err(|e| format!("read password file: {e}"))?;
        return Ok(trim_line(&data));
    }
    let mut data = String::new();
    std::io::stdin()
        .read_to_string(&mut data)
        .map_err(|e| format!("read new password from stdin: {e}"))?;
    if data.is_empty() {
        return Err("read new password from stdin: empty input".to_string());
    }
    Ok(trim_line(&data))
}

fn trim_line(value: &str) -> String {
    value.trim_end_matches(['\r', '\n']).to_string()
}

async fn reset_password(db: &Db, username: &str, password: &str) -> Result<(), String> {
    let username = username.trim();
    if username.is_empty() {
        return Err("username must not be empty".to_string());
    }
    let row = db
        .fetch_optional(
            "SELECT id FROM users WHERE username = ? LIMIT 1",
            vec![Arg::Text(username.to_string())],
        )
        .await
        .map_err(|e| format!("read user: {e}"))?
        .ok_or_else(|| format!("user {username:?} not found"))?;
    let id = col_blob(&row, "id");
    let hash = hash_password(password)?;
    let now = chrono::Utc::now();
    db.execute(
        "UPDATE users SET password_hash = ?, status = ?, token_version = token_version + 1, totp_secret_ciphertext = '', totp_enabled = ?, totp_confirmed_at = NULL, recovery_code_hashes = CAST(? AS JSONB), updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?",
        vec![
            Arg::Text(hash),
            Arg::Text(config::STATUS_ACTIVE.to_string()),
            Arg::Bool(false),
            Arg::Text("[]".to_string()),
            ts_arg(now),
            bind_uuid_arg(&id),
        ],
    )
    .await
    .map_err(|e| format!("update password: {e}"))?;
    Ok(())
}
