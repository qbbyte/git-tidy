use std::sync::Arc;

use tauri::Manager;

mod commands;
mod config;
mod error;
mod git;
mod store;
mod update;
mod write;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // 存储根：默认沿用系统目录；`--data-dir`、`GIT_TIDY_DATA_DIR` 或便携标记可改（见 store::paths）。
            // 自定义时偏好、索引库、克隆缓存合并到同一个根，搬目录只面对一个路径。
            let default_data = app.path().app_data_dir()?;
            let default_config = app.path().app_config_dir()?;
            let storage = store::paths::Storage::resolve(default_config, default_data)
                .map_err(|err| format!("{err:?}"))?;
            // 索引库落在存储根的 data_dir（§6.7）。开库失败就是启动失败，不做"没有库也能跑"的降级
            let db = store::db::Db::open(&storage.data_dir).map_err(|err| format!("{err:?}"))?;
            app.manage(Arc::new(db));
            // 个人偏好（§6.7 第二层）在存储根的 preferences.json。
            // 读坏了就用默认值，不报错——一份坏设置不该让应用起不来
            let prefs = store::prefs::Prefs::load(&storage.config_dir);
            // 远程认证方式在启动时就落到位：此刻起每一次 git 调用都按设置走，
            // 而不是等用户进一次设置页才生效
            git::auth::apply(&prefs.get().ssh);
            // 本机 ssh 配置也对齐一次：上次是直接改文件改回来的话，这里能把受管块
            // 校正到跟设置一致。写不进去不该拦着启动，设置页里会再报
            let _ = git::auth::sync_system(&prefs.get().ssh);
            app.manage(Arc::new(prefs));
            app.manage(Arc::new(store::usage::Usage::load(&storage.data_dir)));
            app.manage(storage);
            // 提交图的泳道分配结果（§6.3）。纯内存、以 HEAD 的 sha 为键，
            // 提交/amend/reset 之后键自己就变了，丢了只是慢一次，不会画错
            app.manage(Arc::new(commands::graph::Cache::default()));
            app.manage(Arc::new(commands::commit::MetaCache::default()));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::repo::repo_add,
            commands::repo::repo_list,
            commands::repo::repo_refresh,
            commands::repo::repo_rename,
            commands::repo::repo_remove,
            commands::repo::worktree_status,
            commands::repo::files_stage,
            commands::repo::files_unstage,
            commands::commit::commit_list,
            commands::commit::commit_list_all,
            commands::changelist::changelist_list,
            commands::changelist::changelist_create,
            commands::changelist::changelist_rename,
            commands::changelist::changelist_delete,
            commands::changelist::changelist_assign,
            commands::changelist::changelist_set_active,
            commands::commit::commit_show,
            commands::commit::commit_create,
            commands::commit::commit_template,
            commands::commit::commit_split_context,
            commands::commit::commit_split,
            commands::detail::commit_detail,
            commands::compare::compare_changes,
            commands::compare::compare_file_diff,
            commands::compare::range_diff,
            commands::forge::forge_urls,
            commands::diff::commit_file_diff,
            commands::diff::commit_diff,
            commands::diff::worktree_file_diff,
            commands::diff::staged_file_diff,
            commands::file::file_blame,
            commands::file::file_history,
            commands::file::file_tree,
            commands::file::file_content,
            commands::file::worktree_file_content,
            // P1：Git LFS（识别指针、显示真实大小、手动拉取缺失对象）
            commands::lfs::lfs_status,
            commands::lfs::lfs_pull,
            commands::sign::sign_status,
            commands::sign::sign_verify,
            commands::sign::sign_configure,
            commands::graph::commit_graph,
            commands::refs::refs_scan,
            commands::refs::refs_branches,
            commands::grep::grep_search,
            commands::pickaxe::pickaxe_search,
            commands::reflog::reflog_list,
            commands::reflog::reflog_reset,
            commands::submodule::submodule_list,
            commands::submodule::submodule_run,
            // P1：工作树管理（列表 / 新建 / 移除 / 清理失效登记）
            commands::worktree::worktree_list,
            commands::worktree::worktree_add,
            commands::worktree::worktree_remove,
            commands::worktree::worktree_prune,
            // P1：外部编辑器与合并工具（设置 → 外部工具）
            commands::tools::editor_open_file,
            commands::tools::mergetool_run,
            commands::spec::spec_for,
            commands::spec::message_check,
            commands::spec::commit_scopes,
            // M4 §7.21：符合率报告
            commands::report::compliance_report,
            commands::report::compliance_revisions,
            commands::report::commit_activity,
            // M4 §7.22：CHANGELOG 生成与导出
            commands::changelog::changelog_build,
            commands::changelog::changelog_previous_tag,
            commands::changelog::changelog_recent_tags,
            commands::changelog::changelog_read_target,
            commands::changelog::changelog_write,
            // M5 §7.23：个人偏好与外壳动作
            commands::prefs::prefs_get,
            commands::prefs::prefs_update,
            commands::prefs::prefs_reset,
            commands::prefs::prefs_path,
            commands::prefs::storage_info,
            commands::prefs::storage_set_data_dir,
            commands::prefs::storage_clear_data_dir,
            commands::prefs::ai_api_key_get,
            commands::prefs::ai_api_key_set,
            commands::prefs::ai_usage_list,
            commands::prefs::ai_usage_totals,
            commands::prefs::ai_usage_record,
            commands::prefs::ai_usage_clear,
            commands::prefs::ai_usage_export,
            commands::auth::ssh_probe,
            commands::auth::ssh_config_path,
            commands::shell::shell_open_terminal,
            // M5 §7.24：检查更新（只查不装）
            commands::update::update_compare,
            commands::update::update_check_on_startup,
            commands::update::update_endpoint,
            commands::remote::repo_add_remote,
            commands::remote::repo_materialize,
            // M2：写命令全部经 commands::write::guard 的六步
            commands::write::branch_create,
            commands::write::branch_delete,
            commands::write::branch_deletable,
            commands::write::branch_rename,
            commands::write::branch_switch,
            commands::write::upstream_set,
            commands::write::tag_create,
            commands::write::tag_delete,
            commands::write::op_cherry_pick,
            commands::write::op_revert,
            commands::write::op_reset,
            commands::write::op_abort,
            commands::write::remote_fetch,
            commands::write::remote_fetch_bg,
            commands::write::remote_pull,
            commands::write::remote_push,
            commands::write::remote_push_tag,
            commands::write::remote_delete_branch,
            commands::write::file_partial_support,
            commands::write::files_stage_hunks,
            commands::write::files_discard,
            commands::write::files_discard_hunks,
            // M3 §7.13：冲突解决器
            commands::write::conflict_list,
            commands::write::conflict_resolve,
            commands::write::conflict_accept_deletion,
            commands::write::conflict_blocks,
            commands::write::conflict_worktree_hash,
            commands::write::conflict_worktree_content,
            commands::write::conflict_save_draft,
            commands::write::conflict_mark_resolved,
            commands::write::conflict_reset,
            commands::write::conflict_undo_resolve,
            commands::write::conflict_continue,
            commands::write::write_journal,
            commands::write::write_backups,
            commands::write::write_backup_target,
            commands::write::write_undo,
            // 诊断：git 进程调用日志（只读内存，不落盘）
            commands::diag::git_command_log,
            commands::diag::git_command_log_clear
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
