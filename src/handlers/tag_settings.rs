//! Tag preference settings (like/dislike weights) and three-way source sync.

use std::collections::HashMap;

use axum::extract::State;
use axum::Extension;
use serde::Deserialize;
use sqlx::any::AnyRow;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::db::{col_i64, col_str, ts_arg, uuid_blob, Arg};
use crate::http::{json_ok, parse_json_body, ApiError, ApiResult};
use crate::models::{TagPreference, TagSettingsResponse};

const MAX_TAG_SETTINGS: usize = 10_000;
const MIN_WEIGHT: i64 = -999;
const MAX_WEIGHT: i64 = 999;

#[derive(Debug, Deserialize)]
struct PutEntry {
    #[serde(default)]
    tag: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    weight: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct PutBody {
    #[serde(default)]
    tags: Vec<PutEntry>,
}

#[derive(Debug, Default)]
struct NormalizedRule {
    tag: String,
    action: String,
    weight: i64,
}

fn normalize_rule(entry: PutEntry) -> Result<NormalizedRule, String> {
    let tag = entry.tag.trim().to_ascii_lowercase();
    let action = entry.action.trim().to_string();
    if tag.is_empty() {
        return Err("tag must not be empty".to_string());
    }
    if action != "like" && action != "dislike" {
        return Err(format!(
            "invalid action {:?} for tag {:?}",
            entry.action, entry.tag
        ));
    }
    let weight = entry
        .weight
        .unwrap_or(if action == "dislike" { -10 } else { 10 });
    if !(MIN_WEIGHT..=MAX_WEIGHT).contains(&weight) {
        return Err(format!(
            "weight {weight} out of range [{MIN_WEIGHT}, {MAX_WEIGHT}] for tag {tag:?}"
        ));
    }
    Ok(NormalizedRule {
        tag,
        action,
        weight,
    })
}

fn row_to_rule(row: &AnyRow) -> TagPreference {
    TagPreference {
        tag: col_str(row, "tag"),
        action: col_str(row, "action"),
        weight: col_i64(row, "weight"),
    }
}

pub async fn load_tag_rules(
    db: &crate::db::Db,
    user_id: Uuid,
) -> Result<Vec<TagPreference>, sqlx::Error> {
    let rows = db
        .fetch_all(
            "SELECT tag, action, weight FROM tag_preference WHERE user_id = ? ORDER BY tag ASC",
            vec![Arg::Blob(uuid_blob(user_id))],
        )
        .await?;
    Ok(rows.iter().map(row_to_rule).collect())
}

pub async fn get_tag_settings(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult {
    let tags = load_tag_rules(&state.db, principal.id)
        .await
        .map_err(|e| ApiError::internal(format!("list tag settings failed: {e}")))?;
    Ok(json_ok(&TagSettingsResponse { tags }))
}

pub async fn put_tag_settings(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    body: axum::body::Bytes,
) -> ApiResult {
    let body: PutBody =
        parse_json_body(&body, 1 << 20).map_err(|_| ApiError::bad_request("invalid JSON body"))?;
    if body.tags.len() > MAX_TAG_SETTINGS {
        return Err(ApiError::bad_request(format!(
            "too many tags (max {MAX_TAG_SETTINGS})"
        )));
    }
    let mut normalized: Vec<NormalizedRule> = Vec::with_capacity(body.tags.len());
    let mut index_by_tag: HashMap<String, usize> = HashMap::with_capacity(body.tags.len());
    for entry in body.tags {
        let rule = normalize_rule(entry).map_err(ApiError::bad_request)?;
        if let Some(&i) = index_by_tag.get(&rule.tag) {
            normalized[i] = rule;
        } else {
            index_by_tag.insert(rule.tag.clone(), normalized.len());
            normalized.push(rule);
        }
    }
    normalized.sort_by(|a, b| a.tag.cmp(&b.tag));

    let uid = principal.id;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| ApiError::internal(format!("start transaction failed: {e}")))?;
    let del_sql = state.db.sql("DELETE FROM tag_preference WHERE user_id = ?");
    if let Err(e) = crate::db::bind_args(sqlx::query(&del_sql), vec![Arg::Blob(uuid_blob(uid))])
        .execute(&mut *tx)
        .await
    {
        let _ = tx.rollback().await;
        return Err(ApiError::internal(format!(
            "clear tag settings failed: {e}"
        )));
    }
    let now = chrono::Utc::now();
    let ins_sql = state.db.sql(
        "INSERT INTO tag_preference (user_id, tag, action, weight, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
    );
    for rule in &normalized {
        let args = vec![
            Arg::Blob(uuid_blob(uid)),
            Arg::Text(rule.tag.clone()),
            Arg::Text(rule.action.clone()),
            Arg::Int(rule.weight),
            ts_arg(now),
            ts_arg(now),
        ];
        if let Err(e) = crate::db::bind_args(sqlx::query(&ins_sql), args)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return Err(ApiError::internal(format!("save tag settings failed: {e}")));
        }
    }
    if let Err(e) = tx.commit().await {
        return Err(ApiError::internal(format!(
            "commit tag settings failed: {e}"
        )));
    }
    let tags = normalized
        .into_iter()
        .map(|r| TagPreference {
            tag: r.tag,
            action: r.action,
            weight: r.weight,
        })
        .collect();
    Ok(json_ok(&TagSettingsResponse { tags }))
}

fn tags_from_snapshot(snapshot: &crate::exhentai::MyTagsSnapshot) -> Vec<RemoteTag> {
    snapshot
        .tags
        .iter()
        .map(|t| RemoteTag {
            tag_id: t.tag_id,
            tag: t.tag.clone(),
            watch: t.watch,
            hide: t.hide,
            color: t.color.clone(),
            weight: t.weight,
        })
        .collect()
}

async fn load_tag_baseline(
    db: &crate::db::Db,
    user_id: Uuid,
) -> Result<Vec<TagPreference>, sqlx::Error> {
    let rows = db
        .fetch_all(
            "SELECT tag, action, weight FROM tag_sync_baseline WHERE user_id = ? ORDER BY tag ASC",
            vec![Arg::Blob(uuid_blob(user_id))],
        )
        .await?;
    Ok(rows.iter().map(row_to_rule).collect())
}

async fn apply_tag_sync_state(
    db: &crate::db::Db,
    user_id: Uuid,
    pulls: &[TagPullOp],
    baseline: &[TagPreference],
    after: &HashMap<String, Option<TagPreference>>,
) -> Result<(), String> {
    let mut final_rules: HashMap<String, TagPreference> = HashMap::new();
    for rule in baseline {
        final_rules.insert(sync_key(&rule.tag), rule.clone());
    }
    for (key, rule) in after {
        match rule {
            Some(r) => {
                final_rules.insert(key.clone(), r.clone());
            }
            None => {
                final_rules.remove(key);
            }
        }
    }
    let mut tx = db
        .begin()
        .await
        .map_err(|e| format!("start transaction: {e}"))?;
    let now = chrono::Utc::now();
    let del_pref_sql = db.sql("DELETE FROM tag_preference WHERE user_id = ? AND tag = ?");
    let ins_pref_sql = db.sql(
        "INSERT INTO tag_preference (user_id, tag, action, weight, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
    );
    for op in pulls {
        if let Some(existing) = &op.existing {
            if let Err(e) = crate::db::bind_args(
                sqlx::query(&del_pref_sql),
                vec![
                    Arg::Blob(uuid_blob(user_id)),
                    Arg::Text(existing.tag.clone()),
                ],
            )
            .execute(&mut *tx)
            .await
            {
                let _ = tx.rollback().await;
                return Err(format!("remove pulled tags: {e}"));
            }
        }
        if let Some(remote) = &op.remote {
            let args = vec![
                Arg::Blob(uuid_blob(user_id)),
                Arg::Text(remote.tag.clone()),
                Arg::Text(remote.action.clone()),
                Arg::Int(remote.weight),
                ts_arg(now),
                ts_arg(now),
            ];
            if let Err(e) = crate::db::bind_args(sqlx::query(&ins_pref_sql), args)
                .execute(&mut *tx)
                .await
            {
                let _ = tx.rollback().await;
                return Err(format!("import pulled tags: {e}"));
            }
        }
    }
    let del_base_sql = db.sql("DELETE FROM tag_sync_baseline WHERE user_id = ?");
    if let Err(e) = crate::db::bind_args(
        sqlx::query(&del_base_sql),
        vec![Arg::Blob(uuid_blob(user_id))],
    )
    .execute(&mut *tx)
    .await
    {
        let _ = tx.rollback().await;
        return Err(format!("clear tag sync baseline: {e}"));
    }
    let mut keys: Vec<&String> = final_rules.keys().collect();
    keys.sort();
    let ins_base_sql = db.sql(
        "INSERT INTO tag_sync_baseline (user_id, tag, action, weight, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
    );
    for key in keys {
        let rule = &final_rules[key];
        let args = vec![
            Arg::Blob(uuid_blob(user_id)),
            Arg::Text(key.clone()),
            Arg::Text(rule.action.clone()),
            Arg::Int(rule.weight),
            ts_arg(now),
            ts_arg(now),
        ];
        if let Err(e) = crate::db::bind_args(sqlx::query(&ins_base_sql), args)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return Err(format!("save tag sync baseline: {e}"));
        }
    }
    tx.commit()
        .await
        .map_err(|e| format!("commit tag sync state: {e}"))
}

pub async fn sync_tag_settings(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    body: axum::body::Bytes,
) -> ApiResult {
    #[derive(Debug, Default, Deserialize)]
    struct SyncBody {
        #[serde(default)]
        confirm_deletes: bool,
        #[serde(default)]
        conflict_resolution: String,
    }
    let trimmed = String::from_utf8_lossy(&body);
    let req: SyncBody = if trimmed.trim().is_empty() {
        SyncBody::default()
    } else {
        parse_json_body(&body, 1 << 20).map_err(|_| ApiError::bad_request("invalid JSON body"))?
    };
    match req.conflict_resolution.as_str() {
        "" | "remote" | "local" => {}
        other => {
            return Err(ApiError::bad_request(format!(
                "invalid conflict_resolution {other:?}"
            )));
        }
    }
    let uid = principal.id;
    let session = super::common::upstream_session(&state, uid).await?;
    let _guard = state.tag_sync_mu.lock().await;

    let local = load_tag_rules(&state.db, uid)
        .await
        .map_err(|e| ApiError::internal(format!("load tag settings failed: {e}")))?;
    let baseline = load_tag_baseline(&state.db, uid)
        .await
        .map_err(|e| ApiError::internal(format!("load tag sync baseline failed: {e}")))?;
    let snapshot = crate::exhentai::fetch_my_tags(&session)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("fetch mytags failed: {e}")))?;
    let remote = tags_from_snapshot(&snapshot);
    let mut plan = merge_tag_state(&local, &baseline, &remote, &req.conflict_resolution);

    let mut result = crate::models::TagSyncResult {
        unchanged: plan.unchanged,
        pulled: plan.pulls.len() as i64,
        pending_deletes: Vec::new(),
        conflicts: std::mem::take(&mut plan.conflicts),
        failed: Vec::new(),
        tags: Vec::new(),
        ..Default::default()
    };

    let adds = std::mem::take(&mut plan.adds);
    for (i, rule) in adds.iter().enumerate() {
        let mut tag = rule_to_remote(rule);
        tag.tag_id = 0;
        let sdk_tag = e_hentai_parser::UserTag {
            tag_id: 0,
            tag: tag.tag.clone(),
            watch: tag.watch,
            hide: tag.hide,
            color: tag.color.clone(),
            weight: tag.weight,
        };
        match crate::exhentai::add_user_tag_form(&session, &snapshot, &sdk_tag).await {
            Ok(()) => {
                result.added += 1;
                plan.baseline_after
                    .insert(sync_key(&rule.tag), Some(rule.clone()));
                crate::exhentai::pause_mutations().await;
            }
            Err(err) => {
                let _ = i;
                result.failed.push(crate::models::TagSyncFailure {
                    tag: rule.tag.clone(),
                    error: err.to_string(),
                });
            }
        }
    }
    let _ = plan.adds;

    let updates = std::mem::take(&mut plan.updates);
    for up in updates {
        let mut want = rule_to_remote(&up.rule);
        want.tag_id = up.remote.tag_id;
        let sdk_tag = e_hentai_parser::UserTag {
            tag_id: want.tag_id,
            tag: want.tag.clone(),
            watch: want.watch,
            hide: want.hide,
            color: want.color.clone(),
            weight: want.weight,
        };
        match crate::exhentai::set_user_tag(&session, &snapshot, &sdk_tag).await {
            Ok(()) => {
                result.updated += 1;
                plan.baseline_after
                    .insert(sync_key(&up.rule.tag), Some(up.rule.clone()));
                crate::exhentai::pause_mutations().await;
            }
            Err(err) => {
                result.failed.push(crate::models::TagSyncFailure {
                    tag: up.rule.tag.clone(),
                    error: err.to_string(),
                });
            }
        }
    }

    if !plan.deletes.is_empty() {
        let mut to_delete: Vec<RemoteTag> = Vec::new();
        for d in &plan.deletes {
            if d.consented || req.confirm_deletes {
                to_delete.push(d.remote.clone());
            } else {
                result.pending_deletes.push(d.remote.tag.clone());
            }
        }
        if !to_delete.is_empty() {
            let ids: Vec<i64> = to_delete.iter().map(|d| d.tag_id).collect();
            match crate::exhentai::delete_user_tags_form(&session, &snapshot, &ids).await {
                Ok(()) => {
                    result.deleted += to_delete.len() as i64;
                    for d in &to_delete {
                        plan.baseline_after.insert(sync_key(&d.tag), None);
                    }
                }
                Err(err) => {
                    for d in &to_delete {
                        result.failed.push(crate::models::TagSyncFailure {
                            tag: d.tag.clone(),
                            error: err.to_string(),
                        });
                    }
                }
            }
        }
    }

    apply_tag_sync_state(&state.db, uid, &plan.pulls, &baseline, &plan.baseline_after)
        .await
        .map_err(|e| ApiError::internal(format!("apply tag sync failed: {e}")))?;

    let tags = load_tag_rules(&state.db, uid)
        .await
        .map_err(|e| ApiError::internal(format!("reload tag settings failed: {e}")))?;
    result.tags = tags;
    Ok(json_ok(&result))
}

/// Source My Tags row viewed by the three-way merge. Mirrors the fields the
/// merge cares about while keeping the algorithm independent of the SDK type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RemoteTag {
    pub tag_id: i64,
    pub tag: String,
    pub watch: bool,
    pub hide: bool,
    pub color: String,
    pub weight: i64,
}

impl RemoteTag {
    pub(crate) fn to_rule(&self) -> TagPreference {
        let action = if self.hide {
            "dislike"
        } else if self.watch {
            "like"
        } else if self.weight < 0 {
            "dislike"
        } else {
            "like"
        };
        let weight = self.weight.clamp(MIN_WEIGHT, MAX_WEIGHT);
        TagPreference {
            tag: sync_key(&self.tag),
            action: action.to_string(),
            weight,
        }
    }
}

pub(crate) fn sync_key(tag: &str) -> String {
    tag.trim().to_ascii_lowercase()
}

pub(crate) fn rule_to_remote(rule: &TagPreference) -> RemoteTag {
    RemoteTag {
        tag_id: 0,
        tag: rule.tag.clone(),
        watch: rule.action == "like",
        hide: rule.action == "dislike",
        color: String::new(),
        weight: rule.weight,
    }
}

fn rule_changed(value: &TagPreference, has_v: bool, base: &TagPreference, has_b: bool) -> bool {
    if has_v != has_b {
        return true;
    }
    if !has_v {
        return false;
    }
    value.action != base.action || value.weight != base.weight
}

fn canonical_rule(key: &str, rule: &TagPreference) -> TagPreference {
    TagPreference {
        tag: key.to_string(),
        action: rule.action.clone(),
        weight: rule.weight,
    }
}

#[derive(Debug, Default)]
pub(crate) struct TagSyncUpdate {
    pub remote: RemoteTag,
    pub rule: TagPreference,
}

#[derive(Debug, Clone)]
pub(crate) struct TagSyncDelete {
    pub remote: RemoteTag,
    pub consented: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct TagPullOp {
    #[allow(dead_code)]
    pub key: String,
    pub existing: Option<TagPreference>,
    pub remote: Option<TagPreference>,
}

#[derive(Debug, Default)]
pub(crate) struct TagSyncPlan {
    pub adds: Vec<TagPreference>,
    pub updates: Vec<TagSyncUpdate>,
    pub deletes: Vec<TagSyncDelete>,
    pub pulls: Vec<TagPullOp>,
    pub conflicts: Vec<crate::models::TagSyncConflict>,
    pub baseline_after: HashMap<String, Option<TagPreference>>,
    pub unchanged: i64,
}

impl TagSyncPlan {
    fn add_pull(
        &mut self,
        key: &str,
        local: &TagPreference,
        has_local: bool,
        remote: &RemoteTag,
        has_remote: bool,
    ) {
        if !has_remote {
            if has_local {
                self.pulls.push(TagPullOp {
                    key: key.to_string(),
                    existing: Some(local.clone()),
                    remote: None,
                });
            }
            self.baseline_after.insert(key.to_string(), None);
            return;
        }
        let pulled = canonical_rule(key, &remote.to_rule());
        let existing = if has_local { Some(local.clone()) } else { None };
        self.pulls.push(TagPullOp {
            key: key.to_string(),
            existing,
            remote: Some(pulled.clone()),
        });
        self.baseline_after.insert(key.to_string(), Some(pulled));
    }

    fn add_push(
        &mut self,
        key: &str,
        local: &TagPreference,
        has_local: bool,
        remote: &RemoteTag,
        has_remote: bool,
        consented: bool,
    ) {
        if has_remote {
            self.baseline_after.insert(
                key.to_string(),
                Some(canonical_rule(key, &remote.to_rule())),
            );
        } else {
            self.baseline_after.insert(key.to_string(), None);
        }
        if !has_local {
            self.deletes.push(TagSyncDelete {
                remote: remote.clone(),
                consented,
            });
        } else if !has_remote {
            self.adds.push(canonical_rule(key, local));
        } else {
            self.updates.push(TagSyncUpdate {
                remote: remote.clone(),
                rule: canonical_rule(key, local),
            });
        }
    }
}

fn conflict_side(rule: &TagPreference, has: bool) -> Option<TagPreference> {
    if !has {
        return None;
    }
    Some(canonical_rule(&sync_key(&rule.tag), rule))
}

pub(crate) fn merge_tag_state(
    local: &[TagPreference],
    baseline: &[TagPreference],
    remote: &[RemoteTag],
    resolution: &str,
) -> TagSyncPlan {
    let mut plan = TagSyncPlan::default();
    let local_by_key: HashMap<String, TagPreference> = local
        .iter()
        .cloned()
        .map(|r| (sync_key(&r.tag), r))
        .collect();
    let base_by_key: HashMap<String, TagPreference> = baseline
        .iter()
        .cloned()
        .map(|r| (sync_key(&r.tag), r))
        .collect();
    let remote_by_key: HashMap<String, RemoteTag> = remote
        .iter()
        .cloned()
        .map(|r| (sync_key(&r.tag), r))
        .collect();
    let mut keys: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    keys.extend(local_by_key.keys().cloned());
    keys.extend(base_by_key.keys().cloned());
    keys.extend(remote_by_key.keys().cloned());

    for key in keys {
        let local_rule = local_by_key.get(&key);
        let base_rule = base_by_key.get(&key);
        let remote_row = remote_by_key.get(&key);
        let has_local = local_rule.is_some();
        let has_base = base_rule.is_some();
        let has_remote = remote_row.is_some();
        if !has_local && !has_remote {
            if has_base {
                plan.baseline_after.insert(key.clone(), None);
            }
            continue;
        }
        let remote_rule = remote_row.map(|r| r.to_rule());
        if let (Some(lr), Some(rr)) = (local_rule, remote_rule.as_ref()) {
            if lr.action == rr.action && lr.weight == rr.weight {
                plan.unchanged += 1;
                plan.baseline_after.insert(
                    key.clone(),
                    Some(TagPreference {
                        tag: key.clone(),
                        action: lr.action.clone(),
                        weight: lr.weight,
                    }),
                );
                continue;
            }
        }
        let empty = TagPreference::default();
        let lr = local_rule.unwrap_or(&empty);
        let br = base_rule.unwrap_or(&empty);
        let rr = remote_rule.as_ref().unwrap_or(&empty);
        let local_changed = rule_changed(lr, has_local, br, has_base);
        let remote_changed = rule_changed(rr, has_remote, br, has_base);
        if local_changed && remote_changed {
            if resolution.is_empty() {
                plan.conflicts.push(crate::models::TagSyncConflict {
                    tag: key.clone(),
                    local: conflict_side(lr, has_local),
                    remote: conflict_side(rr, has_remote),
                });
                continue;
            }
            if resolution == "remote" {
                plan.add_pull(
                    &key,
                    lr,
                    has_local,
                    remote_row.unwrap_or(&RemoteTag::default()),
                    has_remote,
                );
            } else {
                plan.add_push(
                    &key,
                    lr,
                    has_local,
                    remote_row.unwrap_or(&RemoteTag::default()),
                    has_remote,
                    true,
                );
            }
        } else if remote_changed {
            plan.add_pull(
                &key,
                lr,
                has_local,
                remote_row.unwrap_or(&RemoteTag::default()),
                has_remote,
            );
        } else if local_changed {
            plan.add_push(
                &key,
                lr,
                has_local,
                remote_row.unwrap_or(&RemoteTag::default()),
                has_remote,
                false,
            );
        } else {
            plan.conflicts.push(crate::models::TagSyncConflict {
                tag: key.clone(),
                local: conflict_side(lr, has_local),
                remote: conflict_side(rr, has_remote),
            });
        }
    }
    plan
}
