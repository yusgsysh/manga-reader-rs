//! Minimal singleflight helper keyed by string, backed by a watch channel so
//! waiters get the leader's result (or error) without duplicate work.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock};

use tokio::sync::{watch, Mutex};

pub type FlightMap<T> =
    LazyLock<Mutex<HashMap<String, watch::Receiver<Option<Result<Arc<T>, String>>>>>>;

pub async fn run<T, F, Fut>(
    group: &'static FlightMap<T>,
    key: String,
    f: F,
) -> Result<Arc<T>, String>
where
    T: Send + Sync + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, String>> + Send + 'static,
{
    let mut rx = {
        let mut map = group.lock().await;
        if let Some(rx) = map.get(&key) {
            rx.clone()
        } else {
            let (tx, rx) = watch::channel(None);
            map.insert(key.clone(), rx.clone());
            drop(map);
            let group_ref: &'static FlightMap<T> = group;
            let key_clone = key.clone();
            tokio::spawn(async move {
                let result = f().await.map(Arc::new);
                let _ = tx.send(Some(result));
                group_ref.lock().await.remove(&key_clone);
            });
            rx
        }
    };
    loop {
        let current = rx.borrow().clone();
        if let Some(result) = current {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err("singleflight aborted".to_string());
        }
    }
}
