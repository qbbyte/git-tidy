use std::path::PathBuf;
use std::sync::Arc;

use tauri::State;

use crate::config::spec;
use crate::error::GitError;
use crate::git::changelog::{self, Changelog, Options, Range};
use crate::git::process;
use crate::store::db::{lock, query, Db};
use crate::store::repos::{self, RepoKind};
use crate::write::{backup, journal};

/// CHANGELOG 生成（需求 6.5）。
///
/// 区间默认 `<上一个 tag>..HEAD`（`git describe --tags --abbrev=0`）；
/// 仓库一个 tag 都没有时 `previous_tag` 是 `null`，界面让人手选起点。
/// 判定与分组都走 `config::check` 与 `Spec.groups`——和表单、报告同一份规则。
#[tauri::command]
pub async fn changelog_build(
    state: State<'_, Arc<Db>>,
    id: i64,
    from: Option<String>,
    to: Option<String>,
    include_sha: Option<bool>,
    include_date: Option<bool>,
) -> Result<Changelog, GitError> {
    let (path, kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let range = Range { from, to };
    let options = Options {
        include_sha: include_sha.unwrap_or(true),
        include_date: include_date.unwrap_or(false),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let loaded = match kind {
            RepoKind::Worktree => spec::load(&path),
            RepoKind::Browse => spec::load_at_head(&path),
        };
        changelog::build(&path, &loaded, &range, &options)
    })
    .await
    .map_err(GitError::internal)?
}

/// 区间候选：上一个 tag（可为空）+ 最近若干 tag，供界面下拉。
#[tauri::command]
pub async fn changelog_previous_tag(
    state: State<'_, Arc<Db>>,
    id: i64,
    to: Option<String>,
) -> Result<Option<String>, GitError> {
    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let to = to.unwrap_or_else(|| "HEAD".to_string());
    tauri::async_runtime::spawn_blocking(move || changelog::previous_tag(&path, &to))
        .await
        .map_err(GitError::internal)
}

/// 起点候选：最近若干 tag（按创建时间倒序），供界面下拉/自动补全。
#[tauri::command]
pub async fn changelog_recent_tags(
    state: State<'_, Arc<Db>>,
    id: i64,
    limit: Option<usize>,
) -> Result<Vec<String>, GitError> {
    let (path, _kind) = query(state.inner().clone(), move |conn| repos::locate(conn, id)).await?;
    let limit = limit.unwrap_or(20).clamp(1, 100);
    tauri::async_runtime::spawn_blocking(move || changelog::recent_tags(&path, limit))
        .await
        .map_err(GitError::internal)?
}

/// 写操作的结果：除了"写到哪了"，还要给得出"怎么回去"。
#[derive(serde::Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AppendResult {
    pub path: String,
    pub bytes: usize,
    pub journal_id: i64,
    pub backup_ref: String,
    /// 撤销办法：写的是工作区文件，还原点是仓库状态，所以这句话必须写出来，
    /// 界面不能只显示"成功"
    pub undo_hint: String,
}

/// 写入前的预览：目标文件当前长什么样。
///
/// 需求 6.5 要求"写前展示 diff"。工具侧没有文件读命令，所以这里按用户选定的路径
/// 读一次，把末尾一段带回去给界面拼"上面已有 / 下面新增"两段预览。
/// 只给末尾：CHANGELOG 可能很长，整份塞进 IPC 没有意义，用户要看的也是接缝那一段。
///
/// 同样拒绝 `.git` 子树：读 `.git/config` / `.git/HEAD` 也不该由这个命令完成，
/// 与 `changelog_write` 的校验对齐（纵深防御，不只依赖前端一定走 dialog）。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetPreview {
    pub path: String,
    pub exists: bool,
    pub bytes: usize,
    pub digest: String,
    /// 文件末尾最多 TAIL_LIMIT 个字符
    pub tail: String,
}

/// 尾部预览上限。够看清接缝，又不至于把 IPC 撑爆。
const TAIL_LIMIT: usize = 4000;

#[tauri::command]
pub async fn changelog_read_target(path: String) -> Result<TargetPreview, GitError> {
    let target = PathBuf::from(&path);
    if is_git_internal_path(&target) {
        return Err(GitError::Internal("不允许读取 .git 目录内的文件".into()));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = read_target_bytes(std::path::Path::new(&path))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let tail = if text.chars().count() > TAIL_LIMIT {
            let start = text
                .char_indices()
                .nth(text.chars().count() - TAIL_LIMIT)
                .map_or(0, |(index, _)| index);
            text[start..].to_string()
        } else {
            text
        };
        let exists = std::path::Path::new(&path).exists();
        Ok(TargetPreview {
            exists,
            path,
            bytes: bytes.len(),
            digest: changelog::digest(&bytes),
            tail,
        })
    })
    .await
    .map_err(GitError::internal)?
}

/// 追加/写入 CHANGELOG 文件（需求 6.5：写前展示 diff，路径走 dialog 授权）。
///
/// 这一步改的是**工作区文件**，所以：
/// - `expected_digest` 是预览时目标文件内容的指纹。对不上就拒写——预览之后
///   文件被别人改过时，硬写就是把别人的改动冲掉；
/// - 目标在工作区里且有未提交改动时一并拒绝：这个文件正被别人手改着；
/// - 落一条写操作日志（§7.17），让这次改动在「操作记录」里看得见。
#[tauri::command]
pub async fn changelog_write(
    state: State<'_, Arc<Db>>,
    id: i64,
    path: String,
    markdown: String,
    expected_digest: String,
) -> Result<AppendResult, GitError> {
    let target = PathBuf::from(&path);
    if target.as_os_str().is_empty() {
        return Err(GitError::Internal("没有选择写入路径".into()));
    }
    if target.is_dir() {
        return Err(GitError::Internal("选中的是一个目录，不是文件".into()));
    }
    // 拒绝 `.git` 内部路径：写入 `.git/config` / `.git/hooks/*` 等于任意代码执行
    if is_git_internal_path(&target) {
        return Err(GitError::Internal("不允许写入 .git 目录内的文件".into()));
    }
    let repo = query(state.inner().clone(), move |conn| {
        repos::ensure_worktree(conn, id)
    })
    .await?;

    let db = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        write_changelog(&db, id, &repo, &target, &markdown, &expected_digest)
    })
    .await
    .map_err(GitError::internal)?
}

fn write_changelog(
    db: &Arc<Db>,
    id: i64,
    repo: &std::path::Path,
    target: &std::path::Path,
    markdown: &str,
    expected_digest: &str,
) -> Result<AppendResult, GitError> {
    let existing = read_target_bytes(target)?;
    let actual = changelog::digest(&existing);
    if actual != expected_digest {
        return Err(GitError::ConcurrentEdit {
            detail: format!(
                "{} 的内容和预览时不一致（现在 {actual}，预览时 {expected_digest}）。重新生成一次再写",
                file_name(target)
            ),
        });
    }
    // 目标在工作区里且正被手改时拒写：这不是并发问题，是"两个人改同一个文件"
    if target.starts_with(repo) && is_dirty(repo, target)? {
        return Err(GitError::NotClean {
            detail: format!(
                "{} 有未提交改动，先提交或暂存它，再写 CHANGELOG",
                file_name(target)
            ),
        });
    }

    let head_before = process::run(Some(repo), &["rev-parse", "HEAD"])
        .ok()
        .filter(|out| out.success)
        .map(|out| out.stdout.trim().to_string());
    let backup_ref = backup::create(repo, head_before.as_deref().unwrap_or(zero_oid()))?;

    let journal_id = {
        let conn = lock(&db.conn);
        journal::start(
            &conn,
            id,
            "changelog_write",
            None,
            Some(&file_name(target)),
            &backup_ref,
            head_before.as_deref(),
        )?
    };

    // 追加而不是覆盖：已有内容保持在上面，新的一段接在后面。
    // 已有内容时去掉新一段的 `# Changelog` 一级标题——render() 每次都带标题，
    // 纯追加会让文件里出现第二个 H1。空文件 / 新建文件保留标题。
    let appended = if existing.is_empty() {
        markdown
    } else {
        without_title(markdown)
    };
    // 末尾先补一个空行，否则新章节会粘在上一行文字上
    let mut buffer = String::from_utf8_lossy(&existing).into_owned();
    if !buffer.is_empty() && !appended.is_empty() && !buffer.ends_with("\n\n") {
        if !buffer.ends_with('\n') {
            buffer.push('\n');
        }
        buffer.push('\n');
    }
    buffer.push_str(appended);

    let outcome = atomic_write(target, buffer.as_bytes()).and_then(|_| {
        let conn = lock(&db.conn);
        journal::finish(
            &conn,
            journal_id,
            journal::Status::Ok,
            head_before.as_deref(),
            None,
        )
    });

    if let Err(err) = outcome {
        let conn = lock(&db.conn);
        journal::finish(
            &conn,
            journal_id,
            journal::Status::RolledBack,
            head_before.as_deref(),
            Some(&format!("{err:?}")),
        )?;
        return Err(err);
    }

    Ok(AppendResult {
        path: target.to_string_lossy().into_owned(),
        bytes: buffer.len(),
        journal_id,
        backup_ref,
        undo_hint: format!(
            "这次只改了工作区文件，仓库状态没动。要撤销：git checkout -- {}",
            relative_or_absolute(repo, target)
        ),
    })
}

/// 去掉追加正文开头的 `# Changelog` 一级标题（只认第一行正好是这个标题）。
///
/// `changelog::render` 每次都输出完整文档（H1 + 区间 H2），复制/预览需要它；
/// 但追加进已有文件时再写一遍 H1 就会在文件里堆出多个一级标题。
fn without_title(markdown: &str) -> &str {
    let trimmed = markdown.trim_start_matches(['\r', '\n']);
    let first_line_end = trimmed.find('\n').unwrap_or(trimmed.len());
    if trimmed[..first_line_end].trim_end() == "# Changelog" {
        return trimmed[first_line_end..].trim_start_matches(['\r', '\n']);
    }
    trimmed
}

/// 目标文件在工作区里是否有未提交改动（含未跟踪的新文件）。
fn is_dirty(repo: &std::path::Path, target: &std::path::Path) -> Result<bool, GitError> {
    let relative = target.strip_prefix(repo).unwrap_or(target);
    let out = process::run(
        Some(repo),
        &["status", "--porcelain", "--", &relative.to_string_lossy()],
    )?;
    Ok(out.success && !out.stdout.trim().is_empty())
}

/// 同目录临时文件 + rename：写到一半断电也不会把原来的 CHANGELOG 截断成半个文件。
fn atomic_write(target: &std::path::Path, bytes: &[u8]) -> Result<(), GitError> {
    use std::io::Write;
    let parent = target
        .parent()
        .ok_or_else(|| GitError::Internal(format!("无法确定 {} 的父目录", target.display())))?;
    std::fs::create_dir_all(parent)
        .map_err(|err| GitError::Internal(format!("无法创建 {}：{err}", parent.display())))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| GitError::Internal(format!("无法创建临时文件：{err}")))?;
    tmp.write_all(bytes)
        .map_err(|err| GitError::Internal(format!("无法写入临时文件：{err}")))?;
    tmp.persist(target)
        .map_err(|err| GitError::Internal(format!("无法替换目标文件：{err}")))?;
    Ok(())
}

fn zero_oid() -> &'static str {
    "0000000000000000000000000000000000000000"
}

/// 读目标文件，区分"文件不存在"（等价于空内容）与其它 IO 错误（权限不足等）。
/// 旧版用 `unwrap_or_default()` 把所有错误都变成空串，掩盖了权限问题。
fn read_target_bytes(target: &std::path::Path) -> Result<Vec<u8>, GitError> {
    match std::fs::read(target) {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(GitError::Internal(format!(
            "无法读取 {}：{err}",
            target.display()
        ))),
    }
}

/// "文件不存在"与"文件是空的"是同一件事：写入结果一样，指纹也该一样。
/// 不然预览时给的是空串、写入时算出的是空内容的哈希，第一次追加就被自己拒掉。
#[cfg(test)]
pub fn empty_digest() -> String {
    changelog::digest(&[])
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn relative_or_absolute(repo: &std::path::Path, target: &std::path::Path) -> String {
    match target.strip_prefix(repo) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => target.to_string_lossy().into_owned(),
    }
}

/// 判断路径是否落在 `.git` 子树内——拒绝读写 git 内部文件（config/hooks/HEAD 等）。
///
/// 先尝试 `canonicalize`：解析符号链接与 `\\?\` 前缀，避免符号链接把真实目标指到
/// `.git` 子树里。目标文件可能还不存在（新建 CHANGELOG），canonicalize 失败时
/// 退回手写词法折叠（处理 `.`/`..`），与 `git/conflict.rs::normalize` 同思路。
/// 大小写折叠不在这层做：真正的 `.git` 目录不会被建成 `.GIT`，而前端正常流程
/// 只经系统保存对话框，OS 给的不是短名；短名注入需要程序化传参，已被 CSP 挡掉。
fn is_git_internal_path(path: &std::path::Path) -> bool {
    let resolved = match std::fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(_) => normalize_lexically(path),
    };
    resolved.components().any(|comp| comp.as_os_str() == ".git")
}

/// 纯词法折叠 `.` 与 `..`：`canonicalize` 在文件还不存在时（新建路径）会失败，
/// 这时只用字符串方式把路径收一遍。跨盘符和符号链接交给前面的 `canonicalize`。
fn normalize_lexically(path: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::process;

    fn git_in(dir: &std::path::Path, args: &[&str]) {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} 失败：{}", out.stderr);
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        std::fs::write(dir.path().join("a.txt"), "x\n").expect("write");
        git_in(dir.path(), &["add", "a.txt"]);
        git_in(
            dir.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "feat: 一",
            ],
        );
        dir
    }

    /// 追加而不是覆盖：用户已有内容不能被一段新生成的文件吃掉
    #[test]
    fn existing_content_is_kept_and_the_new_block_is_separated() {
        let dir = repo();
        let target = dir.path().join("CHANGELOG.md");
        std::fs::write(&target, "# Changelog\n\n## v0.0.1\n\n- 最早的改动\n").expect("write");
        // 已有 CHANGELOG 必须是干净的工作区状态：正被手改的文件一律不覆盖
        git_in(dir.path(), &["add", "CHANGELOG.md"]);
        git_in(
            dir.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "docs: 已有变更日志",
            ],
        );
        let digest = changelog::digest(&std::fs::read(&target).expect("read"));

        let db_dir = tempfile::tempdir().expect("db dir");
        let state = Arc::new(Db::open(db_dir.path()).expect("db"));

        let result = write_changelog(
            &state,
            1,
            dir.path(),
            &target,
            "## v0.1.0\n\n- 新的改动\n",
            &digest,
        )
        .expect("write");

        let content = std::fs::read_to_string(&target).expect("read");
        assert!(content.contains("## v0.0.1"), "旧内容必须还在");
        assert!(content.contains("## v0.1.0"), "新内容要追加在后面");
        assert!(
            content.contains("- 最早的改动\n\n## v0.1.0"),
            "两段之间要空一行：{content}"
        );
        assert!(
            result.undo_hint.contains("git checkout"),
            "{}",
            result.undo_hint
        );
    }

    /// 追加第二次时不能把 `# Changelog` 再写一遍：文件里只能有一个一级标题
    #[test]
    fn appending_keeps_a_single_h1_title() {
        let dir = repo();
        // 目标放到仓库外：仓库里的文件写完就是未跟踪改动，第二次会被"正被手改"拦下，
        // 这里要验的是标题去重，不是脏文件校验
        let out = tempfile::tempdir().expect("out dir");
        let target = out.path().join("CHANGELOG.md");
        let db_dir = tempfile::tempdir().expect("db dir");
        let state = Arc::new(Db::open(db_dir.path()).expect("db"));

        let first = "# Changelog\n\n## v0.1.0\n\n- 第一次\n";
        write_changelog(&state, 1, dir.path(), &target, first, &empty_digest()).expect("first");
        let digest = changelog::digest(&std::fs::read(&target).expect("read"));
        let second = "# Changelog\n\n## v0.2.0\n\n- 第二次\n";
        write_changelog(&state, 1, dir.path(), &target, second, &digest).expect("second");

        let content = std::fs::read_to_string(&target).expect("read");
        assert_eq!(
            content.matches("# Changelog").count(),
            1,
            "文件里只能有一个一级标题：{content}"
        );
        assert!(
            content.contains("## v0.1.0") && content.contains("## v0.2.0"),
            "{content}"
        );
        assert!(
            content.contains("- 第一次\n\n## v0.2.0"),
            "旧内容和新章节之间仍要空一行：{content}"
        );
    }

    /// 预览之后文件被别人改过 → 拒写。不能拿乐观并发那套"再让用户点一次"糊过去：
    /// 这里的冲突是"整份内容会变"，覆盖等于丢东西
    #[test]
    fn a_file_changed_after_the_preview_is_not_overwritten() {
        let dir = repo();
        let target = dir.path().join("CHANGELOG.md");
        std::fs::write(&target, "# Changelog\n").expect("write");
        let stale = changelog::digest(b"# Changelog\n");

        let db_dir = tempfile::tempdir().expect("db dir");
        let state = Arc::new(Db::open(db_dir.path()).expect("db"));
        // 预览之后有人改了文件
        std::fs::write(&target, "# Changelog\n\n别人写的\n").expect("write");

        let err = write_changelog(&state, 1, dir.path(), &target, "## 新\n", &stale)
            .expect_err("digest 对不上必须拒写");
        assert!(matches!(err, GitError::ConcurrentEdit { .. }), "{err:?}");
        assert!(std::fs::read_to_string(&target)
            .expect("read")
            .contains("别人写的"));
    }

    /// 工作区里正被手改的目标文件一律不覆盖
    #[test]
    fn a_dirty_target_file_is_refused() {
        let dir = repo();
        let target = dir.path().join("CHANGELOG.md");
        std::fs::write(&target, "# Changelog\n").expect("write");
        git_in(dir.path(), &["add", "CHANGELOG.md"]);
        // 工作区里已经有人手改过这个文件；预览拿到的就是这份内容
        std::fs::write(&target, "# Changelog\n\n未提交的改动\n").expect("write");
        let digest = changelog::digest(&std::fs::read(&target).expect("read"));

        let db_dir = tempfile::tempdir().expect("db dir");
        let state = Arc::new(Db::open(db_dir.path()).expect("db"));

        let err = write_changelog(&state, 1, dir.path(), &target, "## 新\n", &digest)
            .expect_err("正被手改的文件不能覆盖");
        assert!(matches!(err, GitError::NotClean { .. }), "{err:?}");
    }

    /// 写成功了要能在操作日志里查到——不然这次改动就凭空消失了
    #[test]
    fn a_successful_write_leaves_a_journal_entry() {
        let dir = repo();
        let target = dir.path().join("CHANGELOG.md");
        let db_dir = tempfile::tempdir().expect("db dir");
        let state = Arc::new(Db::open(db_dir.path()).expect("db"));

        let result = write_changelog(
            &state,
            1,
            dir.path(),
            &target,
            "# Changelog\n",
            &empty_digest(),
        )
        .expect("write");
        let conn = lock(&state.conn);
        let entry = journal::last(&conn, 1).expect("last").expect("有一条");
        assert_eq!(entry.action, "changelog_write");
        assert_eq!(entry.backup_ref, result.backup_ref);
        assert!(matches!(entry.status, journal::Status::Ok));
    }

    /// `.git` 内部路径一律拒写：写 `.git/hooks/pre-commit` 等于任意代码执行，
    /// 不能只靠前端一定走 dialog——纵深防御，挡在命令层
    #[test]
    fn a_git_internal_path_is_refused_for_write() {
        let dir = repo();
        let target = dir.path().join(".git").join("hooks").join("pre-commit");
        // 不需要真的写，校验在 write_changelog 之前
        assert!(
            is_git_internal_path(&target),
            "`.git/hooks/pre-commit` 必须被识别为 git 内部路径"
        );
        // 词法绕过：插一段 `.` 进去也得挡住
        let dotted = dir.path().join(".git").join(".").join("config");
        assert!(is_git_internal_path(&dotted), "`.` 绕过也得挡住");
    }

    /// 符号链接把外部目录指进 `.git` 子树时，canonicalize 之后仍要认出来
    #[cfg(unix)]
    #[test]
    fn a_symlink_pointing_into_git_is_caught() {
        let dir = repo();
        // 在仓库里建个链接，指向 .git/config；canonicalize 会把它解析到 .git 子树
        let link = dir.path().join("evil");
        let target = dir.path().join(".git").join("config");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(
            is_git_internal_path(&link),
            "符号链接解析后落在 .git 子树里也要挡住"
        );
    }

    /// 词法折叠兜底：目标文件还不存在时 canonicalize 会失败，此时仍要挡住 `..` 拼 `.git`
    #[test]
    fn a_nonexistent_path_with_dotdot_into_git_is_caught_lexically() {
        let dir = repo();
        // 不存在的路径，但词法上落在 .git 子树里
        let target = dir
            .path()
            .join("subdir")
            .join("..")
            .join(".git")
            .join("config");
        assert!(
            is_git_internal_path(&target),
            "canonicalize 失败时词法折叠也要识别出 .git 子树"
        );
    }
}
