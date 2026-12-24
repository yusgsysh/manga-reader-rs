//! Manga Reader backend, rewritten in Rust.

pub mod app;
pub mod archive;
pub mod auth;
pub mod config;
pub mod crypto;
pub mod db;
pub mod exhentai;
pub mod gallerycache;
pub mod handlers;
pub mod http;
pub mod imagecache;
pub mod imageproc;
pub mod logging;
pub mod metrics;
pub mod middleware;
pub mod models;
pub mod prefill;
pub mod sql;
pub mod storage;
pub mod sync;
pub mod usercookie;
pub mod web;
pub mod webpcodec;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
