use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tauri::State;

use crate::config::spec::{self, Spec};
use crate::error::GitError;
use crate::git::commit::{self, Draft};
use crate::git::graph;
use crate::git::log::{self, Commit, CommitPage};
use crate::git::split::{self, Group};
use crate::store::db::{query, Db};
use crate::store::repos::{self, RepoKind};
use crate::write::guard::{self, Outcome};

/// 单页上限，供提交风格采样这类"只要最近一批"的调用使用。
/// 历史页走 `commit_list_all`，上限是 `log::MAX_HISTORY`。
pub(crate) const MAX_PAGE_SIZE: usize = 500;

#[derive(Default)]
pub struct MetaCache {
    by_repo: Mutex<HashMap<i64, Arc<log::Meta>>>,
}

impl MetaCache {
    fn reuse(&self, id: i64, head: Option<&str>, key: &str) -> Option<Arc<log::Meta>> {
        self.by_repo
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .filter(|meta| meta.head.as_deref() == head && meta.filter_key == key)
            .cloned()
    }

    fn remember(&self, id: i64, meta: Arc<log::Meta>) {
        self.by_repo
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, meta);
    }

    pub fn invalidate(&self, id: i64) {
        self.by_repo
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
    }
}

/// 分页读提交列表。只接受注册仓库的 id，路径由 Rust 侧解析（§7.1）。
/// browse（treeless 只读浏览）仓库允许读列表——这正是它存在的唯一理由。
#[tauri::command]
pub async fn commit_list(
    state: State<'_, Arc<Db>>,
    cache: State<'_, Arc<MetaCache>>,
    id: i64,
    skip: usize,
    limit: usize,
    filter: Option<log::Filter>,
    refresh_meta: Option<bool>,
) -> Result<CommitPage, GitError> {
    let (path, kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let limit = limit.clamp(1, MAX_PAGE_SIZE);
    let filter = filter.unwrap_or_default();
    let refresh = refresh_meta.unwrap_or(false);
    let cache = cache.inner().clone();

    tauri::async_runtime::spawn_blocking(move || {
        let spec = if filter.needs_post_filter() {
            match kind {
                RepoKind::Worktree => spec::load(&path),
                RepoKind::Browse => spec::load_at_head(&path),
            }
        } else {
            Spec::default()
        };
        let head = graph::head_sha(&path)?;
        let key = filter.key();
        let cached = if refresh {
            None
        } else {
            cache.reuse(id, head.as_deref(), &key)
        };
        let meta = match cached {
            Some(meta) => meta,
            None => {
                let meta = Arc::new(log::meta(&path, &filter, head)?);
                cache.remember(id, meta.clone());
                meta
            }
        };
        log::list_with_meta(&path, skip, limit, &filter, &spec, &meta)
    })
    .await
    .map_err(GitError::internal)?
}

#[tauri::command]
pub async fn commit_list_all(
    state: State<'_, Arc<Db>>,
    cache: State<'_, Arc<MetaCache>>,
    id: i64,
    filter: Option<log::Filter>,
    refresh_meta: Option<bool>,
) -> Result<CommitPage, GitError> {
    let (path, kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let filter = filter.unwrap_or_default();
    let refresh = refresh_meta.unwrap_or(false);
    let cache = cache.inner().clone();

    tauri::async_runtime::spawn_blocking(move || {
        let spec = if filter.needs_post_filter() {
            match kind {
                RepoKind::Worktree => spec::load(&path),
                RepoKind::Browse => spec::load_at_head(&path),
            }
        } else {
            Spec::default()
        };
        let head = graph::head_sha(&path)?;
        let key = filter.key();
        let cached = if refresh {
            None
        } else {
            cache.reuse(id, head.as_deref(), &key)
        };
        let meta = match cached {
            Some(meta) => meta,
            None => {
                let meta = Arc::new(log::meta(&path, &filter, head)?);
                cache.remember(id, meta.clone());
                meta
            }
        };
        log::list_all_with_meta(&path, &filter, &spec, &meta)
    })
    .await
    .map_err(GitError::internal)?
}

/// 读一条提交本身。从文件历史、blame 这些地方跳到一条不在当前列表页里的提交时用它。
#[tauri::command]
pub async fn commit_show(
    state: State<'_, Arc<Db>>,
    id: i64,
    sha: String,
) -> Result<Commit, GitError> {
    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let sha = super::detail::check_sha(&sha)?;

    tauri::async_runtime::spawn_blocking(move || log::show(&path, &sha))
        .await
        .map_err(GitError::internal)?
}

/// 用表单内容提交。
///
/// 只接受注册仓库的 id（§7.1），且 browse 仓库在解析路径这一步就被拒（§7.5）。
/// 规范判定在读到配置之后、执行 git 之前完成，前端禁用挡不住的东西这里再挡一次。
#[tauri::command]
pub async fn commit_create(
    state: State<'_, Arc<Db>>,
    id: i64,
    draft: Draft,
    amend: Option<bool>,
) -> Result<Commit, GitError> {
    let path = query(state.inner().clone(), move |conn| {
        repos::ensure_worktree(conn, id)
    })
    .await?;

    tauri::async_runtime::spawn_blocking(move || {
        let spec = spec::load(&path);
        if amend.unwrap_or(false) {
            commit::amend(&path, &spec, &draft)
        } else {
            commit::create(&path, &spec, &draft)
        }
    })
    .await
    .map_err(GitError::internal)?
}

/// 读仓库配置的 commit.template（去掉 `#` 注释行）。只填表单，不自动提交。
#[tauri::command]
pub async fn commit_template(
    state: State<'_, Arc<Db>>,
    id: i64,
) -> Result<Option<commit::CommitTemplate>, GitError> {
    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    tauri::async_runtime::spawn_blocking(move || commit::template(&path))
        .await
        .map_err(GitError::internal)?
}

/// 拆分提交的原料：全部未提交改动、文件清单与 diff。只读，不进 write_guard。
#[tauri::command]
pub async fn commit_split_context(
    state: State<'_, Arc<Db>>,
    id: i64,
) -> Result<split::Context, GitError> {
    let path = query(state.inner().clone(), move |conn| {
        repos::ensure_worktree(conn, id)
    })
    .await?;
    tauri::async_runtime::spawn_blocking(move || split::context(&path))
        .await
        .map_err(GitError::internal)?
}

/// 一次创建多条提交。整批放在 `CommitBatch` 作用域里：
/// 任何一组失败都会软回退 HEAD 并还原索引，工作区里的原料原地不动。
#[tauri::command]
pub async fn commit_split(
    state: State<'_, Arc<Db>>,
    id: i64,
    groups: Vec<Group>,
    expected_head: Option<String>,
) -> Result<SplitReport, GitError> {
    let db = state.inner().clone();
    let path = query(db.clone(), move |conn| repos::ensure_worktree(conn, id)).await?;

    tauri::async_runtime::spawn_blocking(move || -> Result<SplitReport, GitError> {
        // guard 的 expected_head 比对只在 Some 时生效：空仓库读到的 None 会在那里整段跳过。
        // 预览期间别处若建了第一个提交，这里显式拒掉，否则拆分会在一个用户没看过的历史上继续叠。
        if expected_head.is_none() {
            if let Some(actual) = crate::git::graph::head_sha(&path)? {
                return Err(GitError::HeadMoved {
                    expected: "<空仓库>".into(),
                    actual,
                });
            }
        }
        let spec = spec::load(&path);
        let mut commits = Vec::new();
        let outcome = guard::run(
            &db,
            guard::Request::new(id, path.clone(), "commit_split")
                .expecting_head(expected_head)
                .in_commit_batch_scope(),
            &mut || {
                commits = split::commit_groups(&path, &spec, &groups)?;
                Ok(())
            },
        )?;
        Ok(SplitReport { outcome, commits })
    })
    .await
    .map_err(GitError::internal)?
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitReport {
    #[serde(flatten)]
    pub outcome: Outcome,
    pub commits: Vec<Commit>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_meta(head: Option<&str>, key: &str, total: usize) -> Arc<log::Meta> {
        Arc::new(log::Meta {
            head: head.map(str::to_string),
            filter_key: key.to_string(),
            total,
            unpushed: std::collections::HashSet::new(),
        })
    }

    #[test]
    fn meta_cache_keys_on_head_and_filter_and_invalidates() {
        let cache = MetaCache::default();
        let key = "rev=HEAD|all=false|authors=|grep=|path=|since=|until=|types=|conformant=any";
        cache.remember(1, fake_meta(Some("abc"), key, 10));
        assert_eq!(cache.reuse(1, Some("abc"), key).unwrap().total, 10);
        assert!(cache.reuse(1, Some("def"), key).is_none());
        assert!(cache.reuse(1, Some("abc"), "other").is_none());
        assert!(cache.reuse(2, Some("abc"), key).is_none());
        cache.invalidate(1);
        assert!(cache.reuse(1, Some("abc"), key).is_none());
    }
}
