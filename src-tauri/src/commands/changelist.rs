use std::sync::Arc;

use tauri::State;

use crate::error::GitError;
use crate::store::changelist::{self, List};
use crate::store::db::{query, Db};

#[tauri::command]
pub async fn changelist_list(state: State<'_, Arc<Db>>, id: i64) -> Result<Vec<List>, GitError> {
    query(state.inner().clone(), move |conn| {
        changelist::load(conn, id)
    })
    .await
}

#[tauri::command]
pub async fn changelist_create(
    state: State<'_, Arc<Db>>,
    id: i64,
    name: String,
) -> Result<Vec<List>, GitError> {
    query(state.inner().clone(), move |conn| {
        changelist::create(conn, id, &name)
    })
    .await
}

#[tauri::command]
pub async fn changelist_rename(
    state: State<'_, Arc<Db>>,
    id: i64,
    list_id: i64,
    name: String,
) -> Result<Vec<List>, GitError> {
    query(state.inner().clone(), move |conn| {
        changelist::rename(conn, id, list_id, &name)
    })
    .await
}

#[tauri::command]
pub async fn changelist_delete(
    state: State<'_, Arc<Db>>,
    id: i64,
    list_id: i64,
) -> Result<Vec<List>, GitError> {
    query(state.inner().clone(), move |conn| {
        changelist::delete(conn, id, list_id)
    })
    .await
}

#[tauri::command]
pub async fn changelist_assign(
    state: State<'_, Arc<Db>>,
    id: i64,
    paths: Vec<String>,
    list_id: Option<i64>,
) -> Result<Vec<List>, GitError> {
    query(state.inner().clone(), move |conn| {
        changelist::assign(conn, id, &paths, list_id)
    })
    .await
}

#[tauri::command]
pub async fn changelist_set_active(
    state: State<'_, Arc<Db>>,
    id: i64,
    list_id: i64,
) -> Result<Vec<List>, GitError> {
    query(state.inner().clone(), move |conn| {
        changelist::set_active(conn, id, list_id)
    })
    .await
}
