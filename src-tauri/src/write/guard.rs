use std::path::Path;
use std::sync::Arc;

use crate::error::GitError;
use crate::git::refs as refscan;
use crate::store::db::{lock, Db};
use crate::write::{backup, journal};

/// 一次写操作的描述。写命令把它交给 `run`，六步由 `run` 固定顺序执行（§4）。
///
/// 前端只传 id 和参数，路径由注册表解析——所以这个结构体里的 `path` 永远不是界面给的。
pub struct Request {
    pub repo_id: i64,
    pub path: std::path::PathBuf,
    /// 日志里的动作名。用命令名（如 `branch_delete`），界面上照它分组。
    pub action: &'static str,
    /// 界面加载时看到的 HEAD。给了就做乐观并发校验：IDE 可能正在同一个仓库里写。
    pub expected_head: Option<String>,
    /// 需要工作区干净（切换分支、reset --hard、改写类）。stash 与暂存类不要求。
    pub require_clean: bool,
    /// 改写类操作（reset / cherry-pick / revert / 改写）：执行后比对 tree 必须一致。
    pub verify_tree: bool,
    /// 受影响的区间，写进日志给界面显示。分支/tag 这类写作用起点。
    pub affected_from: Option<String>,
    pub affected_to: Option<String>,
    /// 这个写操作是不是在一次中断态里进行。
    pub scope: Scope,
}

/// 写操作所处的场合。六步里有两步要按场合调整，所以显式写出来而不是靠猜。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// 正常写操作：仓库必须不在中断态上，失败就回滚。
    Standalone,
    /// 冲突解决器里的写操作（§7.13）。
    ///
    /// 两处要变，都是同一件事的后果——用户已经在一个半完成的操作中间了：
    /// - 不校验中断态：`precheck` 会把任何中断态当错误拒掉，而解决器只能在中断态里干活；
    /// - 失败不回滚：回滚是 `reset --hard` 回 HEAD，会把用户已经解好的其他冲突一起抹掉。
    ///   停下来让人看见实际状态，比"假装什么都没发生"要有用。
    Conflict,
    /// 一次创建多条提交的批量操作（AI 拆分提交）。
    ///
    /// 失败时**不能**用 `reset --hard`：工作区里的改动正是这批提交的原料，hard 会连它们
    /// 一起抹掉。这里在动手前记下索引树，失败时 `reset --soft` 回 HEAD 再 `read-tree`
    /// 还原索引，工作区一动不动。成功时也把索引树记进日志，撤销才能连暂存态一起还原。
    CommitBatch,
}

impl Request {
    pub fn new(repo_id: i64, path: std::path::PathBuf, action: &'static str) -> Request {
        Request {
            repo_id,
            path,
            action,
            expected_head: None,
            require_clean: false,
            verify_tree: false,
            affected_from: None,
            affected_to: None,
            scope: Scope::Standalone,
        }
    }

    /// 标记为冲突解决器里的写操作。见 `Scope::Conflict` 里的两条理由。
    pub fn in_conflict_scope(mut self) -> Request {
        self.scope = Scope::Conflict;
        self
    }

    /// 标记为批量提交。见 `Scope::CommitBatch`：失败软回滚，成功留下索引树供撤销。
    pub fn in_commit_batch_scope(mut self) -> Request {
        self.scope = Scope::CommitBatch;
        self
    }

    pub fn expecting_head(mut self, head: Option<String>) -> Request {
        self.expected_head = head;
        self
    }

    pub fn clean(mut self) -> Request {
        self.require_clean = true;
        self
    }

    pub fn verifying_tree(mut self) -> Request {
        self.verify_tree = true;
        self
    }

    pub fn affecting(mut self, from: Option<String>, to: Option<String>) -> Request {
        self.affected_from = from;
        self.affected_to = to;
        self
    }
}

/// 写完之后的报量。命令层把它原样序列化给界面。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub action: String,
    /// 还原 ref。界面上要一直显示它：这是"怎么回去"的答案
    pub backup_ref: String,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    pub journal_id: i64,
}

/// 执行体。拿到还原 ref 之后才真正动手。
///
/// 约定：失败时**不要自己回滚**，把错误交回 `run`——回滚与日志只能有一个地方做，
/// 两处各做一次就会出现"日志说成功、仓库已回滚"这种最难查的状态。
pub type Body<'a> = &'a mut dyn FnMut() -> Result<(), GitError>;

/// 所有写命令的唯一入口。六步固定顺序，缺任一步即拒绝（§4）。
///
/// 1. **前置校验**：工作区状态、非中断态、HEAD 与界面加载时一致、ref 是否已被远程包含（由调用方按需加）。
/// 2. **还原点** + 落一条日志。
/// 3. **执行**：调用方的命令体。
/// 4. **结果校验**：改写类比对 `oldHead^{tree}` 与新 HEAD 的 tree。
/// 5. **失败回滚**：HEAD 回到 `head_before`，日志记 `rolled_back`。
/// 6. **审计**：成功也记。
pub fn run(db: &Arc<Db>, request: Request, body: Body<'_>) -> Result<Outcome, GitError> {
    let path = request.path.clone();
    precheck(&request)?;

    let head_before = head_sha(&path)?;
    let branch = current_branch(&path)?;
    // 批量提交：先把索引快照下来。失败时靠它还原暂存区，成功时靠它支持软撤销。
    // `write-tree` 只写对象库、不动引用，放在还原点与日志之前，失败就什么都不留。
    let batch_index = if request.scope == Scope::CommitBatch {
        Some(write_tree(&path)?)
    } else {
        None
    };
    let head_before_tree = if request.verify_tree {
        tree_of(&path, head_before.as_deref())?
    } else {
        None
    };

    // 步骤 2：还原点 + 日志。空仓库没有 HEAD 可指，还原点就退化成"这个仓库还没有提交"
    let backup_ref = backup::create(&path, head_before.as_deref().unwrap_or(ZERO_OID))?;

    // TOCTOU 收口：precheck 读 HEAD 之后、到这里之间，另一个进程（IDE / 终端 / 第二个实例）
    // 仍可能挪动 HEAD。还原点是按 head_before 建的，要是此刻 HEAD 已经不是它，body 一跑
    // 日志里的 head_before 就过期、还原点也指不对地方。这里再读一次比对，不一致就删掉刚建
    // 的还原点、像 precheck 一样拒掉，不留任何痕迹（与 a_moved_head_is_refused 测试的语义一致）。
    let head_now = head_sha(&path)?;
    if head_now != head_before {
        let _ = backup::drop(&path, &backup_ref);
        return Err(GitError::HeadMoved {
            expected: head_before.unwrap_or_else(|| "<空仓库>".into()),
            actual: head_now.unwrap_or_default(),
        });
    }
    // 索引同样可能被别的进程改过。批量提交拿旧快照回滚会覆盖别人刚暂存的内容，
    // 所以动手前再算一次树；不一致就删掉还原点、什么都不做。
    if let Some(tree) = batch_index.as_deref() {
        let tree_now = write_tree(&path)?;
        if tree_now != tree {
            let _ = backup::drop(&path, &backup_ref);
            return Err(GitError::ConcurrentEdit {
                detail: "暂存区在准备提交时被别处改过，已中止".into(),
            });
        }
    }

    let journal_id = {
        let conn = lock(&db.conn);
        journal::start(
            &conn,
            request.repo_id,
            request.action,
            request.affected_from.as_deref(),
            request.affected_to.as_deref(),
            &backup_ref,
            head_before.as_deref(),
        )?
    };

    let result = body();
    let head_after = head_sha(&path)?;

    match result {
        Ok(()) => {
            // 步骤 4：改写类的 tree 校验。这一步失败与命令本身失败同权——不回滚就是"改了但说不清"
            if let Some(before) = head_before_tree.as_deref() {
                let after = tree_of(&path, head_after.as_deref())?;
                if after.as_deref() != Some(before) {
                    let detail = format!(
                        "tree 校验失败：{} ≠ {}",
                        before,
                        after.as_deref().unwrap_or("空")
                    );
                    rollback(&path, head_before.as_deref(), branch.as_deref())?;
                    let conn = lock(&db.conn);
                    journal::finish(
                        &conn,
                        journal_id,
                        journal::Status::RolledBack,
                        head_after.as_deref(),
                        Some(&detail),
                    )?;
                    return Err(GitError::VerificationFailed { detail });
                }
            }

            // 步骤 6：成功也要记。批量提交额外记下执行前的索引树，撤销时据此还原暂存态。
            let success_detail = batch_index
                .as_deref()
                .map(|tree| format!("index-tree:{tree}"));
            let conn = lock(&db.conn);
            journal::finish(
                &conn,
                journal_id,
                journal::Status::Ok,
                head_after.as_deref(),
                success_detail.as_deref(),
            )?;
            Ok(Outcome {
                action: request.action.to_string(),
                backup_ref,
                head_before,
                head_after,
                journal_id,
            })
        }
        Err(err) => {
            // 步骤 5：失败回滚。冲突这类"半完成序列"不回滚——它停在中断态上，
            // 回滚反而会把用户已经解好的冲突抹掉；这种情况留给 M3 的解决器续跑。
            // 解决器自己的写操作同样不回滚，见 `Scope::Conflict`。
            // 批量提交是事务性的：即便体里冒出中断态，也要把已建的提交退干净，
            // 否则用户会看到"一半提交 + 一个中断态"，比整体回退更难收拾。
            let stays_put = request.scope == Scope::Conflict
                || (request.scope != Scope::CommitBatch
                    && matches!(&err, GitError::OperationInProgress { .. }));
            let status = if stays_put {
                journal::Status::Interrupted
            } else {
                match request.scope {
                    // 批量提交：HEAD 软回退 + 索引树还原，工作区一动不动
                    Scope::CommitBatch => rollback_batch(
                        &path,
                        head_before.as_deref(),
                        batch_index.as_deref().expect("CommitBatch 一定抓过索引树"),
                    )?,
                    _ => rollback(&path, head_before.as_deref(), branch.as_deref())?,
                }
                journal::Status::RolledBack
            };
            let head_now = head_sha(&path)?;
            let conn = lock(&db.conn);
            journal::finish(
                &conn,
                journal_id,
                status,
                head_now.as_deref(),
                Some(&format!("{err:?}")),
            )?;
            Err(err)
        }
    }
}

/// 撤销上一步（§7.17）。
///
/// 判据是**当前 HEAD 必须等于日志里的 `head_after`**：不等说明中间有人动过
/// （终端里手动提交、IDE 提交、另一个实例），这时自动撤销会把别人的操作一起抹掉，
/// 所以改成把还原命令给用户，让他自己判断。
pub fn undo_last(
    db: &Arc<Db>,
    repo_id: i64,
    path: std::path::PathBuf,
    current_head: String,
) -> Result<UndoReport, GitError> {
    let conn = lock(&db.conn);
    let Some(entry) = journal::last(&conn, repo_id)? else {
        return Err(GitError::NothingToUndo);
    };
    drop(conn);

    if entry.status != journal::Status::Ok {
        return Err(GitError::NothingToUndo);
    }
    let Some(head_after) = entry.head_after.as_deref() else {
        // 记录里没有执行后 HEAD（clone/fetch 这类不改 HEAD 的写操作）无从判据，直接拒
        return Err(GitError::NothingToUndo);
    };
    if head_after != current_head {
        return Err(GitError::HeadMoved {
            expected: head_after.to_string(),
            actual: current_head,
        });
    }
    let Some(head_before) = entry.head_before.as_deref() else {
        return Err(GitError::NothingToUndo);
    };
    // 工作区不干净时移动 HEAD 会丢改动：宁可不动
    if !crate::git::status::list(&path)?.is_empty() {
        return Err(GitError::NotClean {
            detail: "工作区还有未提交改动，撤销会覆盖它们".into(),
        });
    }

    let report = UndoReport {
        action: entry.action.clone(),
        backup_ref: entry.backup_ref.clone(),
        head_before: head_before.to_string(),
        head_after: head_after.to_string(),
    };

    // 批量提交在成功日志里留了执行前的索引树。撤销它不能用 reset --hard——那会把
    // 用户刚被提交的工作区内容一起抹掉；软回退 HEAD 再读回索引，文件与暂存态都回来。
    if let Some(tree) = entry
        .detail
        .as_deref()
        .and_then(|detail| detail.strip_prefix("index-tree:"))
    {
        crate::git::process::run(Some(&path), &["reset", "--soft", head_before])?
            .expect_success()?;
        crate::git::process::run(Some(&path), &["read-tree", tree])?.expect_success()?;
        let _ = backup::drop(&path, &entry.backup_ref);
        let conn = lock(&db.conn);
        journal::finish(
            &conn,
            entry.id,
            journal::Status::RolledBack,
            Some(head_before),
            Some("已撤销批量提交，暂存状态已还原"),
        )?;
        return Ok(report);
    }

    crate::git::process::run(Some(&path), &["reset", "--hard", head_before])?.expect_success()?;

    // 还原点完成使命后删掉；但先复制一份到报告里，用户还能从日志里读到它
    let _ = backup::drop(&path, &entry.backup_ref);
    let conn = lock(&db.conn);
    journal::finish(
        &conn,
        entry.id,
        journal::Status::RolledBack,
        Some(head_before),
        Some("已按用户请求撤销"),
    )?;
    Ok(report)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoReport {
    pub action: String,
    pub backup_ref: String,
    pub head_before: String,
    pub head_after: String,
}

/// 步骤 1 的前置校验。三件事都在这里挡掉：中断态、脏工作区、HEAD 被别人挪了。
fn precheck(request: &Request) -> Result<(), GitError> {
    // 中断态在 Conflict 下正是我们要工作的地方；其余场合（含批量提交）都不能开始
    if request.scope != Scope::Conflict {
        let state = refscan::interrupt(&request.path)?;
        if state.kind != refscan::Interrupt::None {
            return Err(GitError::OperationInProgress { state: state.kind });
        }
    }
    if request.require_clean {
        let dirty = crate::git::status::list(&request.path)?;
        if !dirty.is_empty() {
            return Err(GitError::NotClean {
                detail: format!("工作区还有 {} 处未提交改动", dirty.len()),
            });
        }
    }
    if let Some(expected) = request.expected_head.as_deref() {
        let actual = head_sha(&request.path)?.unwrap_or_default();
        if actual != expected {
            return Err(GitError::HeadMoved {
                expected: expected.to_string(),
                actual,
            });
        }
    }
    Ok(())
}

/// 失败回滚：把当前分支指回 `head_before`，并把工作区与索引一起复位。
///
/// 只在 HEAD 真的动了的时候才动手：暂存、stash 这类不改 HEAD 的写操作回滚等于白做一遍，
/// 而且会把用户在这期间做的新改动一起清掉。
///
/// 分支也要切回去：cherry-pick / revert 一类命令可能停在另一个分支上，只挪分支指针
/// 的话用户会发现自己还站在一个半路上（而且那个分支上留着这次操作的痕迹）。
fn rollback(path: &Path, head_before: Option<&str>, branch: Option<&str>) -> Result<(), GitError> {
    let Some(head_before) = head_before else {
        // 空仓库上的写操作：没有提交可退，退回"清掉索引"就够了
        crate::git::process::run(Some(path), &["reset", "-q"])?;
        return Ok(());
    };
    let now = head_sha(path)?;
    if now.as_deref() == Some(head_before) && current_branch(path)?.as_deref() == branch {
        return Ok(());
    }
    match branch {
        Some(branch) => {
            // 先把原分支的指针挪回去，再强制切回去：顺序反了会 checkout 到一个已被改动的分支上
            let _ = crate::git::process::run(
                Some(path),
                &["update-ref", &format!("refs/heads/{branch}"), head_before],
            );
            crate::git::process::run(Some(path), &["checkout", "--force", "-q", branch])?
                .expect_success()?;
            crate::git::process::run(Some(path), &["reset", "--hard", head_before])?
                .expect_success()?;
            Ok(())
        }
        // 游离 HEAD：没有分支可挪，只能挪 HEAD 本身
        None => {
            crate::git::process::run(Some(path), &["reset", "--hard", head_before])?
                .expect_success()?;
            Ok(())
        }
    }
}

/// 批量提交失败时的回滚：只把 HEAD 与索引退回去，**工作区一律不动**。
///
/// 工作区里的改动就是这批提交的原料，`reset --hard` 会把它们连同已提交的部分一起抹掉。
/// `reset --soft` 只挪 HEAD（及当前分支），`read-tree` 只换索引，两者都不碰文件。
///
/// 空仓库要单独处理：`reset --soft` 需要目标提交，而执行前根本没有 HEAD。这时把执行中
/// 建出来的分支引用删掉，HEAD 的符号引用仍在，仓库回到"未出生"状态。
fn rollback_batch(
    path: &Path,
    head_before: Option<&str>,
    index_tree: &str,
) -> Result<(), GitError> {
    match head_before {
        Some(sha) => {
            crate::git::process::run(Some(path), &["reset", "--soft", sha])?.expect_success()?;
        }
        None => {
            let branch = current_branch(path)?
                .ok_or_else(|| GitError::Internal("空仓库的批量提交回滚时找不到当前分支".into()))?;
            // 执行体可能一条提交都没建成；`update-ref -d` 对不存在的 ref 是空操作
            crate::git::process::run(
                Some(path),
                &["update-ref", "-d", &format!("refs/heads/{branch}")],
            )?
            .expect_success()?;
        }
    }
    // 不带 -u 的 read-tree 只重建索引，工作区保持原样
    crate::git::process::run(Some(path), &["read-tree", index_tree])?.expect_success()?;
    Ok(())
}

/// 当前索引对应的 tree 对象。批量提交在动手前拍一张，失败/撤销时用来还原暂存区。
/// 索引里有未合并条目时 git 会直接拒绝——那种仓库本来就不该走提交路径。
fn write_tree(path: &Path) -> Result<String, GitError> {
    let out = crate::git::process::run(Some(path), &["write-tree"])?.expect_success()?;
    Ok(out.trim().to_string())
}

const ZERO_OID: &str = "0000000000000000000000000000000000000000";

pub fn head_sha(path: &Path) -> Result<Option<String>, GitError> {
    crate::git::graph::head_sha(path)
}

pub fn tree_of(path: &Path, head: Option<&str>) -> Result<Option<String>, GitError> {
    let Some(head) = head else {
        return Ok(None);
    };
    let out = crate::git::process::run(
        Some(path),
        &["rev-parse", "-q", "--verify", &format!("{head}^{{tree}}")],
    )?;
    if !out.success {
        return Ok(None);
    }
    Ok(Some(out.stdout.trim().to_string()))
}

/// 当前分支。游离 HEAD 时是 None——回滚那时只能挪 HEAD 本身。
pub fn current_branch(path: &Path) -> Result<Option<String>, GitError> {
    let out = crate::git::process::run(Some(path), &["symbolic-ref", "-q", "--short", "HEAD"])?;
    if !out.success {
        return Ok(None);
    }
    let branch = out.stdout.trim();
    Ok((!branch.is_empty()).then(|| branch.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::process;
    use crate::store::db::Db;

    fn git_in(dir: &Path, args: &[&str]) {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} 失败：{}", out.stderr);
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        git_in(dir.path(), &["config", "user.name", "t"]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        git_in(dir.path(), &["config", "core.autocrlf", "false"]);
        std::fs::write(dir.path().join("a.txt"), "1\n").expect("write");
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-q", "-m", "feat: a"]);
        dir
    }

    fn db() -> (tempfile::TempDir, Arc<Db>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(Db::open(dir.path()).expect("db"));
        (dir, db)
    }

    fn request(dir: &tempfile::TempDir, action: &'static str) -> Request {
        Request::new(1, dir.path().to_path_buf(), action)
    }

    /// 改一行再提交：`-am` 前提是工作区真有改动，否则 git 直接拒绝
    fn commit_touching_a(dir: &Path, content: &str, message: &str) {
        std::fs::write(dir.join("a.txt"), content).expect("write");
        git_in(dir, &["commit", "-qam", message]);
    }

    /// 六步的主路径：成功要留下还原点与一条 ok 日志
    #[test]
    fn a_successful_write_leaves_a_backup_and_an_audit_row() {
        let dir = repo();
        let (_tmp, db) = db();

        let outcome = {
            let mut body = || {
                commit_touching_a(dir.path(), "2\n", "feat: 第二次");
                Ok(())
            };
            run(&db, request(&dir, "commit"), &mut body).expect("写操作")
        };

        assert_ne!(outcome.head_before, outcome.head_after);
        assert_eq!(
            backup::target(dir.path(), &outcome.backup_ref).expect("target"),
            outcome.head_before,
            "还原点必须指回执行前的 HEAD"
        );
        let entry = journal::last(&lock(&db.conn), 1)
            .expect("last")
            .expect("有一条");
        assert_eq!(entry.status, journal::Status::Ok);
        assert_eq!(entry.backup_ref, outcome.backup_ref);
    }

    /// 步骤 5：命令失败要把 HEAD 拉回去，并如实记 rolled_back
    #[test]
    fn a_failing_write_rolls_the_head_back() {
        let dir = repo();
        let (_tmp, db) = db();
        let before = head_sha(dir.path()).expect("head").expect("有提交");

        let result = {
            let mut body = || {
                git_in(dir.path(), &["checkout", "-q", "-b", "side"]);
                commit_touching_a(dir.path(), "3\n", "feat: 写了又失败");
                Err(GitError::GitFailed {
                    stderr: "故意失败".into(),
                })
            };
            run(&db, request(&dir, "branch_delete"), &mut body)
        };

        assert!(result.is_err());
        assert_eq!(
            head_sha(dir.path()).expect("head").as_deref(),
            Some(before.as_str())
        );
        let current = current_branch(dir.path())
            .expect("branch")
            .expect("在某个分支上");
        assert_eq!(
            current, "main",
            "回滚要回到执行前的分支，不是留在新建的那个上"
        );
        let entry = journal::last(&lock(&db.conn), 1)
            .expect("last")
            .expect("有一条");
        assert_eq!(entry.status, journal::Status::RolledBack);
        assert!(entry.detail.unwrap().contains("故意失败"));
    }

    /// 步骤 4：tree 校验不过就是"改了但说不清"，与命令失败同权
    #[test]
    fn a_rewrite_that_changes_the_tree_is_rejected() {
        let dir = repo();
        let (_tmp, db) = db();
        let before = head_sha(dir.path()).expect("head").expect("有提交");

        let result = {
            let mut body = || {
                // 换掉文件内容：提交历史变了，但 tree 也变了——改写类操作不允许
                commit_touching_a(dir.path(), "2\n", "feat: 偷改内容");
                Ok(())
            };
            run(&db, request(&dir, "reset").verifying_tree(), &mut body)
        };

        let err = result.expect_err("tree 变了就该被拒");
        assert!(
            matches!(err, GitError::VerificationFailed { .. }),
            "{err:?}"
        );
        assert_eq!(
            head_sha(dir.path()).expect("head").as_deref(),
            Some(before.as_str()),
            "被拒之后必须回到原状态"
        );
    }

    /// tree 一致的改写（改的是提交信息）就该放行
    #[test]
    fn a_rewrite_that_keeps_the_tree_goes_through() {
        let dir = repo();
        let (_tmp, db) = db();

        let outcome = {
            let mut body = || {
                git_in(
                    dir.path(),
                    &["commit", "-q", "--amend", "-m", "refactor: 改个标题"],
                );
                Ok(())
            };
            run(&db, request(&dir, "reword").verifying_tree(), &mut body).expect("tree 一致就该过")
        };
        assert_ne!(outcome.head_before, outcome.head_after);
    }

    /// 步骤 1：HEAD 与界面加载时不一致就拒（乐观并发，IDE 可能正在写）
    #[test]
    fn a_moved_head_is_refused_before_anything_happens() {
        let dir = repo();
        let (_tmp, db) = db();
        let stale = "0".repeat(40);

        let mut body = || Ok(());
        let err = run(
            &db,
            request(&dir, "reset").expecting_head(Some(stale.clone())),
            &mut body,
        )
        .expect_err("HEAD 不一致就该拒");

        assert!(matches!(err, GitError::HeadMoved { .. }), "{err:?}");
        assert!(
            journal::last(&lock(&db.conn), 1).expect("last").is_none(),
            "被前置校验挡下的写操作不该留还原点或日志"
        );
    }

    /// 步骤 1：脏工作区时要求干净的操作要被拒
    #[test]
    fn a_dirty_worktree_blocks_the_operations_that_need_it() {
        let dir = repo();
        let (_tmp, db) = db();
        std::fs::write(dir.path().join("a.txt"), "还没提交\n").expect("write");

        let mut body = || Ok(());
        let err = run(&db, request(&dir, "branch_checkout").clean(), &mut body)
            .expect_err("工作区脏就该拒");
        assert!(matches!(err, GitError::NotClean { .. }), "{err:?}");
    }

    /// 暂存类操作不要求工作区干净——工作区脏正是它存在的理由
    #[test]
    fn staging_operations_do_not_require_a_clean_worktree() {
        let dir = repo();
        let (_tmp, db) = db();
        std::fs::write(dir.path().join("a.txt"), "改了\n").expect("write");

        let outcome = {
            let mut body = || {
                git_in(dir.path(), &["add", "-A"]);
                Ok(())
            };
            run(&db, request(&dir, "files_stage"), &mut body).expect("暂存不该被脏工作区挡住")
        };
        assert_eq!(
            outcome.head_before, outcome.head_after,
            "暂存不动 HEAD，日志里也要如实记成没动"
        );
    }

    /// 撤销的判据：HEAD 不等于日志里的 head_after 就拒绝自动撤销
    #[test]
    fn undo_needs_the_head_to_be_where_the_log_says() {
        let dir = repo();
        let (_tmp, db) = db();

        let outcome = {
            let mut body = || {
                commit_touching_a(dir.path(), "2\n", "feat: 第二次");
                std::fs::write(dir.path().join("a.txt"), "3\n").expect("write");
                commit_touching_a(dir.path(), "3\n", "feat: 第三次");
                Ok(())
            };
            run(&db, request(&dir, "commit"), &mut body).expect("写操作")
        };

        // 中间有人（终端/IDE）又提交了一次
        commit_touching_a(dir.path(), "别人改的\n", "feat: 别人提交的");
        let now = head_sha(dir.path()).expect("head").expect("有提交");

        let err =
            undo_last(&db, 1, dir.path().to_path_buf(), now.clone()).expect_err("HEAD 变了就该拒");
        assert!(matches!(err, GitError::HeadMoved { .. }), "{err:?}");
        assert_eq!(
            head_sha(dir.path()).expect("head").as_deref(),
            Some(now.as_str()),
            "拒绝之后仓库要一动不动"
        );
        let _ = outcome;
    }

    #[test]
    fn undo_moves_the_head_back_and_drops_the_backup_ref() {
        let dir = repo();
        let (_tmp, db) = db();
        let before = head_sha(dir.path()).expect("head").expect("有提交");

        let outcome = {
            let mut body = || {
                commit_touching_a(dir.path(), "2\n", "feat: 第二次");
                Ok(())
            };
            run(&db, request(&dir, "commit"), &mut body).expect("写操作")
        };

        let report = undo_last(
            &db,
            1,
            dir.path().to_path_buf(),
            outcome.head_after.clone().expect("有执行后 HEAD"),
        )
        .expect("撤销");

        assert_eq!(report.head_before, before);
        assert_eq!(
            head_sha(dir.path()).expect("head").as_deref(),
            Some(before.as_str()),
            "撤销后 HEAD 要回到执行前"
        );
        assert!(
            backup::list(dir.path()).expect("list").is_empty(),
            "撤销完就把还原点清掉，否则 refs/git-tidy/ 会越积越多"
        );
    }

    #[test]
    fn undo_refuses_a_dirty_worktree_instead_of_discarding_changes() {
        let dir = repo();
        let (_tmp, db) = db();

        let outcome = {
            let mut body = || {
                commit_touching_a(dir.path(), "2\n", "feat: 第二次");
                Ok(())
            };
            run(&db, request(&dir, "commit"), &mut body).expect("写操作")
        };
        std::fs::write(dir.path().join("a.txt"), "还没提交\n").expect("write");

        let err = undo_last(
            &db,
            1,
            dir.path().to_path_buf(),
            outcome.head_after.clone().expect("有执行后 HEAD"),
        )
        .expect_err("工作区脏就该拒");
        assert!(matches!(err, GitError::NotClean { .. }), "{err:?}");
    }

    #[test]
    fn nothing_to_undo_is_its_own_answer_not_an_error_crash() {
        let dir = repo();
        let (_tmp, db) = db();
        let head = head_sha(dir.path()).expect("head").expect("有提交");
        let err = undo_last(&db, 42, dir.path().to_path_buf(), head).expect_err("没有可撤销的");
        assert!(matches!(err, GitError::NothingToUndo), "{err:?}");
    }

    /// 批量提交失败时**绝不能** `reset --hard`：工作区里那些改动正是这批提交的原料。
    /// HEAD 与索引要回到执行前，文件一个字节都不能动。
    #[test]
    fn a_failing_batch_restores_head_and_index_but_keeps_the_worktree() {
        let dir = repo();
        let (_tmp, db) = db();
        let head_before = head_sha(dir.path()).expect("head").expect("有提交");

        std::fs::write(dir.path().join("a.txt"), "批次原料\n").expect("write");
        std::fs::write(dir.path().join("b.txt"), "已暂存\n").expect("write");
        git_in(dir.path(), &["add", "b.txt"]);
        let index_before = write_tree(dir.path()).expect("write-tree");

        let result = {
            let mut body = || {
                // 模拟第一组：正常提交会连暂存区里的 b.txt 一起带走
                git_in(dir.path(), &["add", "-A"]);
                git_in(dir.path(), &["commit", "-q", "-m", "feat: 半批"]);
                Err(GitError::GitFailed {
                    stderr: "第二组故意失败".into(),
                })
            };
            run(
                &db,
                request(&dir, "commit_split").in_commit_batch_scope(),
                &mut body,
            )
        };

        let err = result.expect_err("第二组失败，整批必须失败");
        assert!(format!("{err:?}").contains("第二组故意失败"), "{err:?}");
        assert_eq!(
            head_sha(dir.path()).expect("head").as_deref(),
            Some(head_before.as_str()),
            "HEAD 要退回批次开始前"
        );
        assert_eq!(
            write_tree(dir.path()).expect("write-tree"),
            index_before,
            "索引要还原成批次开始前的树"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "批次原料\n",
            "工作区里的原材料不能被回滚抹掉"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).expect("read"),
            "已暂存\n"
        );
        let entry = journal::last(&lock(&db.conn), 1)
            .expect("last")
            .expect("有一条");
        assert_eq!(entry.status, journal::Status::RolledBack);
    }

    /// 批量提交成功时日志要留下执行前的索引树；撤销据此软回退，
    /// 既退掉提交，又让用户原来的暂存/未暂存状态原样回来。
    #[test]
    fn a_successful_batch_records_the_index_tree_and_undo_restores_it() {
        let dir = repo();
        let (_tmp, db) = db();
        let head_before = head_sha(dir.path()).expect("head").expect("有提交");

        std::fs::write(dir.path().join("a.txt"), "a 的批次改动\n").expect("write");
        git_in(dir.path(), &["add", "a.txt"]);
        std::fs::write(dir.path().join("b.txt"), "b 还没暂存\n").expect("write");
        let index_before = write_tree(dir.path()).expect("write-tree");

        let outcome = {
            let mut body = || {
                git_in(dir.path(), &["add", "-A"]);
                git_in(dir.path(), &["commit", "-q", "-m", "feat: 整批"]);
                Ok(())
            };
            run(
                &db,
                request(&dir, "commit_split").in_commit_batch_scope(),
                &mut body,
            )
            .expect("批量提交")
        };

        let entry = journal::last(&lock(&db.conn), 1)
            .expect("last")
            .expect("有一条");
        assert_eq!(entry.status, journal::Status::Ok);
        let expected_detail = format!("index-tree:{index_before}");
        assert_eq!(
            entry.detail.as_deref(),
            Some(expected_detail.as_str()),
            "成功日志要带上执行前的索引树"
        );

        undo_last(
            &db,
            1,
            dir.path().to_path_buf(),
            outcome.head_after.clone().expect("有执行后 HEAD"),
        )
        .expect("撤销批量提交");

        assert_eq!(
            head_sha(dir.path()).expect("head").as_deref(),
            Some(head_before.as_str())
        );
        assert_eq!(
            write_tree(dir.path()).expect("write-tree"),
            index_before,
            "撤销后暂存状态要回到批次开始前"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "a 的批次改动\n",
            "撤销不能把已提交的内容从工作区删掉"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).expect("read"),
            "b 还没暂存\n"
        );
        assert!(
            backup::list(dir.path()).expect("list").is_empty(),
            "撤销完要清掉还原点"
        );
    }

    /// 空仓库上的批次失败：没有 HEAD 可退，分支引用要删掉，仓库回到未出生状态。
    #[test]
    fn a_failing_batch_in_an_unborn_repo_leaves_it_unborn() {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        git_in(dir.path(), &["config", "user.name", "t"]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        let (_tmp, db) = db();

        std::fs::write(dir.path().join("a.txt"), "第一版\n").expect("write");
        std::fs::write(dir.path().join("b.txt"), "第二版\n").expect("write");

        let result = {
            let mut body = || {
                git_in(dir.path(), &["add", "-A"]);
                git_in(dir.path(), &["commit", "-q", "-m", "feat: 第一组"]);
                Err(GitError::GitFailed {
                    stderr: "第二组故意失败".into(),
                })
            };
            run(
                &db,
                request(&dir, "commit_split").in_commit_batch_scope(),
                &mut body,
            )
        };

        assert!(result.is_err());
        assert_eq!(
            head_sha(dir.path()).expect("head"),
            None,
            "失败后仓库要回到还没有提交的状态"
        );
        let files = crate::git::status::list(dir.path()).expect("status");
        assert!(
            files.iter().all(|file| file.untracked),
            "索引要清空，文件回到未跟踪：{:?}",
            files
                .iter()
                .map(|file| file.path.clone())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "第一版\n",
            "工作区不能被回滚动到"
        );
        let entry = journal::last(&lock(&db.conn), 1)
            .expect("last")
            .expect("有一条");
        assert_eq!(entry.status, journal::Status::RolledBack);
    }
}
