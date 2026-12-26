use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::commit::{self, Draft};
use super::log::{self, Commit};
use super::refs::{self, Interrupt};
use super::status::{self, WorkingFile};
use super::{graph, process};
use crate::config::check;
use crate::config::spec::Spec;
use crate::error::GitError;

/// 未跟踪文件塞进提示词时的上限。AI 只需要看出"这是什么文件、大概做了什么"，
/// 一个 50MB 的日志文件不该把整次请求撑爆。
const UNTRACKED_MAX_BYTES: u64 = 64 * 1024;
const UNTRACKED_MAX_LINES: usize = 2000;

/// 拆分提交的原料：当前全部未提交改动。
///
/// `files` 是分组的唯一依据——AI 只能在这些路径里挑，多一个少一个都在动手前拒绝。
/// `diff` 把这些路径的改动尽量摊开：跟踪文件走 `git diff HEAD`，未跟踪文件由这里
/// 补一段伪 diff（git 本身不会把未跟踪文件放进 diff）。
#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    pub files: Vec<WorkingFile>,
    pub diff: String,
    pub head: Option<String>,
    /// 没能读进来的未跟踪文件（二进制、超大或读失败）。它们仍在 `files` 里，
    /// AI 只能按文件名分组，界面要把这件事说出来。
    pub omitted: Vec<String>,
}

/// 界面提交来的一组。`paths` 是新路径；重命名的旧路径由 Rust 侧从 status 里补上，
/// 不指望模型记住一对改名文件的两个名字。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub footer: String,
    pub paths: Vec<String>,
}

impl Group {
    fn draft(&self) -> Draft {
        Draft {
            subject: self.subject.clone(),
            body: self.body.clone(),
            footer: self.footer.clone(),
        }
    }
}

/// 读拆分所需上下文。只读，不进 write_guard。
pub fn context(repo: &Path) -> Result<Context, GitError> {
    let state = refs::interrupt(repo)?;
    if state.kind != Interrupt::None {
        return Err(GitError::OperationInProgress { state: state.kind });
    }

    let files = status::list(repo)?;
    if files.is_empty() {
        return Err(GitError::NothingToSplit);
    }
    if files.iter().any(|file| file.conflict) {
        return Err(GitError::BadSplit {
            detail: "有文件还处在冲突状态，先解决冲突再拆分提交".into(),
        });
    }
    ensure_unique_paths(&files)?;

    let head = graph::head_sha(repo)?;
    let mut diff = tracked_diff(repo, head.is_some())?;
    let mut omitted = Vec::new();
    for file in files.iter().filter(|file| file.untracked) {
        match untracked_diff(repo, &file.path) {
            Ok(text) => diff.push_str(&text),
            Err(_) => omitted.push(file.path.clone()),
        }
    }

    Ok(Context {
        files,
        diff,
        head,
        omitted,
    })
}

/// 跟踪文件的全部未提交改动：HEAD → 工作区。
///
/// 用 `HEAD` 而不是分开取 `--cached` 与工作区 diff，是因为提交要落到工作区内容上；
/// 两段拼起来在同一个文件同时有暂存与未暂存改动时会重复计算。
fn tracked_diff(repo: &Path, has_head: bool) -> Result<String, GitError> {
    let mut out = String::new();
    let common = [
        "--no-color",
        "--no-textconv",
        "--no-ext-diff",
        "--find-renames",
    ];
    if has_head {
        let mut args = vec!["diff", "HEAD"];
        args.extend(common);
        out.push_str(&process::run(Some(repo), &args)?.expect_success()?);
    } else {
        // 空仓库没有 HEAD：索引对空树 + 工作区对索引，两段才是全部内容
        let mut cached = vec!["diff", "--cached"];
        cached.extend(common);
        out.push_str(&process::run(Some(repo), &cached)?.expect_success()?);
        let mut worktree = vec!["diff"];
        worktree.extend(common);
        out.push_str(&process::run(Some(repo), &worktree)?.expect_success()?);
    }
    Ok(out)
}

/// 未跟踪文件的伪 diff。git 不会把它们算进 `git diff`，但模型必须看得见内容
/// 才可能把"新增测试"和"新增功能"分开。
fn untracked_diff(repo: &Path, path: &str) -> Result<String, GitError> {
    // 不跟随符号链接：链接目标可能在仓库外，把它的内容塞进 AI 请求是数据泄漏。
    // 这类文件退回 `omitted`，模型只按文件名分组。
    let meta = std::fs::symlink_metadata(repo.join(path))?;
    if !meta.file_type().is_file() {
        return Err(GitError::Internal(format!("{path} 不是普通文件")));
    }
    let mut file = std::fs::File::open(repo.join(path))?;
    let mut buf = Vec::new();
    file.by_ref()
        .take(UNTRACKED_MAX_BYTES + 1)
        .read_to_end(&mut buf)?;

    let header = format!("diff --git a/{path} b/{path}\nnew file mode 100644\n");
    let too_big = buf.len() as u64 > UNTRACKED_MAX_BYTES;
    let sample = &buf[..buf.len().min(UNTRACKED_MAX_BYTES as usize)];
    if sample.contains(&0) {
        return Ok(format!(
            "{header}Binary files /dev/null and b/{path} differ\n"
        ));
    }

    let text = String::from_utf8_lossy(sample);
    let total_lines = text.lines().count();
    let mut lines: Vec<&str> = text.lines().take(UNTRACKED_MAX_LINES).collect();
    let clipped = too_big || total_lines > UNTRACKED_MAX_LINES;
    if clipped {
        lines.push("…（未跟踪文件内容过长，以下省略）");
    }
    if lines.is_empty() {
        return Ok(format!("{header}--- /dev/null\n+++ b/{path}\n"));
    }

    let mut out = format!(
        "{header}--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for line in lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// 校验之后的一组：主题与正文是最终落盘文本。
///
/// `pathspecs` 只放本组自己的新路径；改名来源在 `removals` 里单独从临时索引删掉。
/// 不能把来源混进 `git add` 的 pathspec：来源路径若被重新创建（哪怕是忽略文件），
/// `git add -A` 会把它加回来，改名就变成了"新增一个文件"。
struct Plan {
    draft: Draft,
    subject: String,
    pathspecs: Vec<String>,
    removals: Vec<String>,
}

/// 逐组提交。调用方必须把它放在 `write_guard` 的 `CommitBatch` 作用域里：
/// 任何一组失败，guard 会软回退 HEAD 并还原索引树，工作区保持原样。
///
/// 只提交调用方传来的组：未选中的组、未分组的文件全部留在工作区与真实索引里。
///
/// 每组用**临时索引**提交，而不是直接 `git add` 到真实索引：
/// - `git commit <paths>` 会把指定路径的工作区内容直接提交，不受暂存区隔离，
///   还可能把用户在别处暂存的内容一起带走；
/// - 临时索引从 HEAD 起、只加本组路径，`git commit` 正常跑钩子，
///   真实索引在整个批次里一动不动，失败回滚没有中间态可残留。
///
/// 全部成功后把真实索引里**已提交路径**的条目对回新 HEAD：这些改动都已进提交，
/// 不该再留在索引里形成反向的幽灵暂存；未选中的路径保持用户原有的暂存状态不动。
pub fn commit_groups(repo: &Path, spec: &Spec, groups: &[Group]) -> Result<Vec<Commit>, GitError> {
    let files = status::list(repo)?;
    if files.is_empty() {
        return Err(GitError::NothingToSplit);
    }
    let plans = validate(repo, spec, groups, &files)?;

    let git_dir = repo.join(
        process::run(Some(repo), &["rev-parse", "--git-dir"])?
            .expect_success()?
            .trim(),
    );

    // 无损基准：只按本次提交的这些组算出「把这些改动一次提交」本该得到的树，
    // 不把未选中的改动算进去。全部组提交成功后，HEAD 的树必须与它一致；
    // 不一致说明期间工作区被改过、或钩子改写了提交内容，这时整批回退。
    let expected = expected_tree(repo, &git_dir, &plans)?;

    let mut commits = Vec::with_capacity(plans.len());
    for (position, plan) in plans.iter().enumerate() {
        let index = temp_index(&git_dir);
        let result = run_group(repo, plan, &index);
        let _ = std::fs::remove_file(&index);
        if let Err(err) = result {
            return Err(GitError::SplitFailed {
                group: position + 1,
                subject: plan.subject.clone(),
                detail: brief(err),
            });
        }

        let head = graph::head_sha(repo)?
            .ok_or_else(|| GitError::Internal("拆分提交后读不回 HEAD".into()))?;
        commits.push(log::show(repo, &head)?);
    }

    // 结果校验放在 reset --mixed 之前：不一致就直接返回错误，由 write_guard 的
    // CommitBatch 作用域把 HEAD 与索引一起还原（真实索引在整个批次里本来就没动过）。
    let head =
        graph::head_sha(repo)?.ok_or_else(|| GitError::Internal("拆分提交后读不回 HEAD".into()))?;
    let actual = commit_tree(repo, &head)?;
    if actual != expected {
        return Err(GitError::VerificationFailed {
            detail: format!(
                "拆分后的内容与拆分前工作区不一致（预期树 {expected}，实际树 {actual}）。\
                 拆分期间工作区可能被别的程序改过，或 pre-commit 等钩子改写了提交内容；\
                 已整批回退，工作区未动。"
            ),
        });
    }

    reset_committed_index(repo, &plans)?;
    Ok(commits)
}

/// 按本次提交的组算出一棵树（不碰真实索引）。
///
/// 同一套机制：临时索引从 HEAD 读起，再按组顺序重演每个组的「加本组路径、删改名来源」。
/// 这样既覆盖多组叠加，也覆盖「一组移走旧路径、另一组又把旧路径建回来」的顺序语义。
fn expected_tree(repo: &Path, git_dir: &Path, plans: &[Plan]) -> Result<String, GitError> {
    let index = temp_index(git_dir);
    let index_text = index.to_string_lossy().into_owned();
    let env = [("GIT_INDEX_FILE", index_text.as_str())];
    let result = expected_tree_with_env(repo, &env, plans);
    let _ = std::fs::remove_file(&index);
    result
}

fn expected_tree_with_env(
    repo: &Path,
    env: &[(&str, &str)],
    plans: &[Plan],
) -> Result<String, GitError> {
    if graph::head_sha(repo)?.is_some() {
        process::run_with_env(Some(repo), &["read-tree", "HEAD"], env)?.expect_success()?;
    }
    for plan in plans {
        let mut add = vec!["add", "-A", "--"];
        add.extend(plan.pathspecs.iter().map(String::as_str));
        process::run_with_env(Some(repo), &add, env)?.expect_success()?;
        if !plan.removals.is_empty() {
            let mut remove = vec!["update-index", "--force-remove", "--"];
            remove.extend(plan.removals.iter().map(String::as_str));
            process::run_with_env(Some(repo), &remove, env)?.expect_success()?;
        }
    }
    let tree = process::run_with_env(Some(repo), &["write-tree"], env)?
        .expect_success()?
        .trim()
        .to_string();
    Ok(tree)
}

/// 只把已提交路径的索引条目对回新 HEAD，未参与本次提交的文件一律不碰。
///
/// 不用整库 `reset --mixed HEAD`：部分提交时其余文件可能原本就暂存着，
/// 整库重置会把用户没打算动的暂存状态一起抹掉。改名来源路径也要带上，
/// 否则旧路径的索引条目会留在原地。
fn reset_committed_index(repo: &Path, plans: &[Plan]) -> Result<(), GitError> {
    let mut pathspecs: Vec<String> = Vec::new();
    for plan in plans {
        for spec in &plan.pathspecs {
            if !pathspecs.iter().any(|seen| seen == spec) {
                pathspecs.push(spec.clone());
            }
        }
        for old in &plan.removals {
            let spec = format!(":(literal){old}");
            if !pathspecs.iter().any(|seen| seen == &spec) {
                pathspecs.push(spec);
            }
        }
    }
    if pathspecs.is_empty() {
        return Ok(());
    }
    let mut args = vec!["reset", "-q", "--mixed", "HEAD", "--"];
    args.extend(pathspecs.iter().map(String::as_str));
    process::run(Some(repo), &args)?.expect_success()?;
    Ok(())
}

/// 某个提交对应的 tree sha。
fn commit_tree(repo: &Path, commit: &str) -> Result<String, GitError> {
    let spec = format!("{commit}^{{tree}}");
    Ok(process::run(Some(repo), &["rev-parse", &spec])?
        .expect_success()?
        .trim()
        .to_string())
}

/// 同一路径只能有一条状态。
///
/// `git rm --cached a.txt` 会同时给出「已暂存删除」和「未跟踪」两条记录：整文件提交
/// 只能二选一，`git add -A` 会把删除抵消掉。拆分不承诺处理这种双重意图，先拒绝。
fn ensure_unique_paths(files: &[WorkingFile]) -> Result<(), GitError> {
    let mut seen = HashSet::new();
    for file in files {
        if !seen.insert(file.path.as_str()) {
            return Err(GitError::BadSplit {
                detail: format!(
                    "{} 同时有多条状态（例如已暂存删除 + 未跟踪），整文件拆分无法同时表达；先把它处理成一种状态",
                    file.path
                ),
            });
        }
    }
    Ok(())
}

/// 动手前把整份分组校验一遍。任何一条不满足都拒绝，且仓库一动不动。
fn validate(
    repo: &Path,
    spec: &Spec,
    groups: &[Group],
    files: &[WorkingFile],
) -> Result<Vec<Plan>, GitError> {
    ensure_unique_paths(files)?;
    if groups.is_empty() {
        return Err(GitError::BadSplit {
            detail: "没有任何分组".into(),
        });
    }

    // 新路径与重命名来源都指向同一条状态记录；模型写哪个名字都认。
    let mut canonical: HashMap<&str, &str> = HashMap::new();
    for file in files {
        canonical.insert(file.path.as_str(), file.path.as_str());
    }
    for file in files {
        if let Some(from) = file.from_path.as_deref() {
            canonical.entry(from).or_insert(file.path.as_str());
        }
    }

    let mut assigned: HashSet<&str> = HashSet::new();
    let mut unknown: Vec<String> = Vec::new();
    let mut duplicate: Vec<String> = Vec::new();
    let mut plans = Vec::with_capacity(groups.len());

    for (position, group) in groups.iter().enumerate() {
        let draft = group.draft();
        let outcome = check::evaluate(spec, &draft.subject, &draft.searchable_body());
        if !outcome.conformant {
            let violations = outcome
                .violations
                .into_iter()
                .filter(|violation| violation.blocking)
                .collect();
            return Err(GitError::GroupNotConformant {
                index: position,
                subject: draft.subject.clone(),
                violations,
            });
        }

        let mut own: Vec<&str> = Vec::new();
        for raw in &group.paths {
            let key = raw.trim().trim_start_matches("./");
            let Some((canonical_path, _)) = canonical.get_key_value(key) else {
                if !unknown.iter().any(|seen| seen == key) {
                    unknown.push(key.to_string());
                }
                continue;
            };
            let canonical_path = *canonical_path;
            if own.contains(&canonical_path) {
                continue;
            }
            if assigned.contains(canonical_path) {
                if !duplicate.iter().any(|seen| seen == canonical_path) {
                    duplicate.push(canonical_path.to_string());
                }
                continue;
            }
            own.push(canonical_path);
        }
        if own.is_empty() {
            return Err(GitError::BadSplit {
                detail: format!("第 {} 组没有分配任何有效文件", position + 1),
            });
        }
        for path in &own {
            assigned.insert(*path);
        }

        // 重命名要在同一次提交里把来源从临时索引删掉，否则 HEAD 里的旧文件会留下，
        // 提交结果就成了"新增一个文件"而不是"改名"。
        //
        // 删除用 `update-index --force-remove` 而不是把来源塞进 `git add`：
        // - 来源可能被重新创建（新文件、甚至被忽略的文件），`git add` 会把它加回来；
        // - 复制（C）根本没有删除语义，来源必须留给它自己那一组。
        let own_set: HashSet<&str> = own.iter().copied().collect();
        let mut pathspecs: Vec<String> = Vec::new();
        let mut removals: Vec<String> = Vec::new();
        for path in &own {
            let entry = files
                .iter()
                .find(|file| file.path == *path)
                .expect("own 里的路径都来自 status");
            let specifier = format!(":(literal){}", entry.path);
            if !pathspecs.contains(&specifier) {
                pathspecs.push(specifier);
            }
            if entry.index_status == "R" || entry.worktree_status == "R" {
                if let Some(from) = entry.from_path.as_deref() {
                    // 旧路径也在本组：工作区里那个新文件要一起提交，不能删
                    if !own_set.contains(from) {
                        // `git update-index` 只收原始路径，不认 `:(literal)` 前缀
                        if !removals.iter().any(|seen| seen == from) {
                            removals.push(from.to_string());
                        }
                    }
                }
            }
        }

        plans.push(Plan {
            draft,
            subject: group.subject.clone(),
            pathspecs,
            removals,
        });
    }

    if !unknown.is_empty() {
        return Err(GitError::BadSplit {
            detail: format!("这些路径不在当前改动里：{}", list_names(&unknown)),
        });
    }
    if !duplicate.is_empty() {
        return Err(GitError::BadSplit {
            detail: format!("这些文件被分到了不止一组：{}", list_names(&duplicate)),
        });
    }

    // 未分到任何组的文件不阻止提交：支持只提交所选组，剩下留在工作区。
    // 这里只保证「传进来的组」本身无未知路径、无重复归属、不空组且符合规范。

    // 已暂存、但工作区内容与 HEAD 相同的文件（MM 又改回去了、AD 又把新文件删了……）：
    // 按工作区整文件提交会把索引里那部分改动悄无声息地丢掉，直接拒绝。
    // 只看本次所选组里的文件：没选中的文件原样留着，不该挡住别的组提交。
    //
    // 一次问完所有已暂存路径，而不是逐个文件起 git：暂存几百个文件时那会是几百个进程。
    // `--no-renames` 是为了让改名的两端各算一条，新路径一定会出现在输出里，
    // 否则只按改名展示目的地、或只展示来源，都会把合法状态误判成"索引独有"。
    if graph::head_sha(repo)?.is_some() {
        let staged: Vec<&WorkingFile> = files
            .iter()
            .filter(|file| file.staged && assigned.contains(file.path.as_str()))
            .collect();
        if !staged.is_empty() {
            let mut args = vec!["diff", "--name-only", "-z", "--no-renames", "HEAD", "--"];
            let specs: Vec<String> = staged
                .iter()
                .map(|file| format!(":(literal){}", file.path))
                .collect();
            args.extend(specs.iter().map(String::as_str));
            let out = process::run(Some(repo), &args)?.expect_success()?;
            let changed: HashSet<&str> = out.split('\0').filter(|name| !name.is_empty()).collect();
            if let Some(file) = staged
                .iter()
                .find(|file| !changed.contains(file.path.as_str()))
            {
                return Err(GitError::BadSplit {
                    detail: format!(
                        "{} 的改动只留在暂存区（工作区内容与 HEAD 相同），按文件拆分提交会丢掉它；先把工作区恢复成想要的改动",
                        file.path
                    ),
                });
            }
        }
    }

    Ok(plans)
}

/// 用临时索引提交一组。真实索引完全不动。
fn run_group(repo: &Path, plan: &Plan, index: &Path) -> Result<(), GitError> {
    // 上一次同名的残留（进程号复用等）必须先清掉，空仓库尤其需要一份空索引
    let _ = std::fs::remove_file(index);
    let index_text = index.to_string_lossy().into_owned();
    let env = [("GIT_INDEX_FILE", index_text.as_str())];

    if graph::head_sha(repo)?.is_some() {
        process::run_with_env(Some(repo), &["read-tree", "HEAD"], &env)?.expect_success()?;
    }

    let mut add = vec!["add", "-A", "--"];
    add.extend(plan.pathspecs.iter().map(String::as_str));
    process::run_with_env(Some(repo), &add, &env)?.expect_success()?;

    // 改名来源即使在工作区被重建，也只从索引里删：本组提交的是"改名"，
    // 重建出来的内容属于它自己那一组（或保持未跟踪）。
    if !plan.removals.is_empty() {
        let mut remove = vec!["update-index", "--force-remove", "--"];
        remove.extend(plan.removals.iter().map(String::as_str));
        process::run_with_env(Some(repo), &remove, &env)?.expect_success()?;
    }

    let message = commit::temp_message(repo, &plan.draft)?;
    let committed = process::run_with_env(Some(repo), &["commit", "-F", &message], &env);
    let _ = std::fs::remove_file(&message);
    committed?.expect_success()?;
    Ok(())
}

static INDEX_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_index(git_dir: &Path) -> PathBuf {
    let seq = INDEX_SEQ.fetch_add(1, Ordering::Relaxed);
    git_dir.join(format!("git-tidy-split-index-{}-{seq}", std::process::id()))
}

fn brief(err: GitError) -> String {
    match err {
        GitError::GitFailed { stderr } => stderr
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("git 执行失败")
            .to_string(),
        other => format!("{other:?}"),
    }
}

fn list_names(names: &[String]) -> String {
    const SHOWN: usize = 6;
    let mut text = names
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join("、");
    if names.len() > SHOWN {
        text.push_str(&format!(" 等 {} 个", names.len()));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} 失败：{}", out.stderr);
        out.stdout.trim().to_string()
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-q", "-b", "main", "."]);
        git(dir.path(), &["config", "user.name", "t"]);
        git(dir.path(), &["config", "user.email", "t@example.com"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        dir
    }

    fn repo_with_base() -> tempfile::TempDir {
        let dir = init_repo();
        fs::write(dir.path().join("a.txt"), "base\n").expect("write");
        fs::write(dir.path().join("b.txt"), "base b\n").expect("write");
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "chore: 基线"]);
        dir
    }

    fn group(subject: &str, paths: &[&str]) -> Group {
        Group {
            subject: subject.into(),
            body: String::new(),
            footer: String::new(),
            paths: paths.iter().map(|path| path.to_string()).collect(),
        }
    }

    fn head_count(dir: &Path) -> usize {
        git(dir, &["rev-list", "--count", "HEAD"])
            .parse()
            .expect("count")
    }

    #[test]
    fn context_carries_tracked_changes_and_untracked_bodies() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "changed\n").expect("write");
        fs::write(dir.path().join("new.txt"), "全新的内容\n").expect("write");

        let context = context(dir.path()).expect("context");
        assert_eq!(context.files.len(), 2);
        assert!(context.head.is_some());
        assert!(context.diff.contains("a.txt"), "{}", context.diff);
        assert!(
            context.diff.contains("+全新的内容"),
            "未跟踪文件的内容要进上下文：{}",
            context.diff
        );
        assert!(context.omitted.is_empty());
    }

    #[test]
    fn groups_are_committed_in_order_and_only_touch_their_own_files() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "功能改动\n").expect("write");
        fs::write(dir.path().join("b.txt"), "修复改动\n").expect("write");

        let commits = commit_groups(
            dir.path(),
            &Spec::default(),
            &[
                group("feat: 新功能", &["a.txt"]),
                group("fix: 修问题", &["b.txt"]),
            ],
        )
        .expect("拆分提交");

        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].subject, "feat: 新功能");
        assert_eq!(commits[1].subject, "fix: 修问题");
        assert_eq!(head_count(dir.path()), 3);

        // 第一组只能改 a，第二组只能改 b
        let first = git(
            dir.path(),
            &["show", "--pretty=format:", "--name-only", "HEAD~1"],
        );
        assert_eq!(first, "a.txt");
        let second = git(
            dir.path(),
            &["show", "--pretty=format:", "--name-only", "HEAD"],
        );
        assert_eq!(second, "b.txt");
        assert!(
            status::list(dir.path()).expect("status").is_empty(),
            "全部提交完之后工作区与索引都该干净"
        );
    }

    /// 拆完之后 HEAD 的树必须等于「全部改动一次性提交」的树：拆分不丢、不改任何内容。
    #[test]
    fn split_history_tree_equals_the_pre_split_worktree() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "改动 a\n").expect("write");
        fs::remove_file(dir.path().join("b.txt")).expect("remove");
        fs::write(dir.path().join("new.txt"), "新文件\n").expect("write");

        // 用真实索引算一次「全部改动一次提交」的树，再恢复索引，作为无损基准
        let expected = {
            git(dir.path(), &["add", "-A"]);
            let tree = git(dir.path(), &["write-tree"]);
            git(dir.path(), &["reset", "-q"]);
            tree
        };

        commit_groups(
            dir.path(),
            &Spec::default(),
            &[
                group("feat: 改 a 并新增 new", &["a.txt", "new.txt"]),
                group("fix: 删掉 b", &["b.txt"]),
            ],
        )
        .expect("拆分提交");

        assert_eq!(
            git(dir.path(), &["rev-parse", "HEAD^{tree}"]),
            expected,
            "拆分后的树应与拆分前工作区快照一致"
        );
        assert!(status::list(dir.path()).expect("status").is_empty());
    }

    /// 执行前已经暂存的文件不能被别的组顺手带走：临时索引从 HEAD 起，只加本组路径。
    #[test]
    fn a_pre_staged_file_is_not_swept_into_another_group() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "a 的改动\n").expect("write");
        fs::write(dir.path().join("b.txt"), "b 的暂存改动\n").expect("write");
        git(dir.path(), &["add", "b.txt"]);

        commit_groups(
            dir.path(),
            &Spec::default(),
            &[
                group("feat: 只提交 a", &["a.txt"]),
                group("fix: 再提交 b", &["b.txt"]),
            ],
        )
        .expect("拆分提交");

        let first = git(
            dir.path(),
            &["show", "--pretty=format:", "--name-only", "HEAD~1"],
        );
        assert_eq!(first, "a.txt", "第一组不该带上已暂存的 b.txt");
    }

    #[test]
    fn unknown_and_duplicate_paths_are_refused_before_any_commit() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "改\n").expect("write");
        fs::write(dir.path().join("b.txt"), "改\n").expect("write");
        let before = head_count(dir.path());

        let cases = [
            vec![
                group("feat: 假路径", &["nope.txt"]),
                group("fix: 补上", &["a.txt", "b.txt"]),
            ],
            vec![
                group("feat: 重复", &["a.txt"]),
                group("fix: 也拿 a", &["a.txt", "b.txt"]),
            ],
        ];
        for groups in cases {
            let err = commit_groups(dir.path(), &Spec::default(), &groups)
                .expect_err("不合法的分组必须被拒");
            assert!(matches!(err, GitError::BadSplit { .. }), "{err:?}");
            assert_eq!(head_count(dir.path()), before, "被拒时不能留下提交");
        }
    }

    /// 只提交所选组：没选中的组和未分组文件都留在工作区，下一批再提交。
    #[test]
    fn a_selected_subset_of_groups_can_be_committed_first() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "改 a\n").expect("write");
        fs::write(dir.path().join("b.txt"), "改 b\n").expect("write");
        fs::write(dir.path().join("new.txt"), "新文件\n").expect("write");

        let commits = commit_groups(
            dir.path(),
            &Spec::default(),
            &[group("feat: 只提交 a", &["a.txt"])],
        )
        .expect("部分提交");
        assert_eq!(commits.len(), 1);
        assert_eq!(head_count(dir.path()), 2);
        assert_eq!(
            git(
                dir.path(),
                &["show", "--pretty=format:", "--name-only", "HEAD"]
            ),
            "a.txt",
            "只该落下所选组"
        );
        let left: Vec<String> = status::list(dir.path())
            .expect("status")
            .into_iter()
            .map(|file| file.path)
            .collect();
        assert_eq!(left, vec!["b.txt".to_string(), "new.txt".to_string()]);
        assert_eq!(
            fs::read_to_string(dir.path().join("b.txt")).expect("read"),
            "改 b\n"
        );

        let commits = commit_groups(
            dir.path(),
            &Spec::default(),
            &[group("fix: 再提交 b 与 new", &["b.txt", "new.txt"])],
        )
        .expect("提交剩余改动");
        assert_eq!(commits.len(), 1);
        assert_eq!(head_count(dir.path()), 3);
        assert!(status::list(dir.path()).expect("status").is_empty());
    }

    /// 没选中的已暂存文件不能被重置索引，也不能因为「改动只留在暂存区」挡住所选组提交。
    #[test]
    fn a_partial_commit_keeps_unselected_staged_files_intact() {
        let dir = repo_with_base();
        // a：改动只留在暂存区（工作区还原成 HEAD）
        fs::write(dir.path().join("a.txt"), "只暂存\n").expect("write");
        git(dir.path(), &["add", "a.txt"]);
        fs::write(dir.path().join("a.txt"), "base\n").expect("write");
        // b：完整暂存
        fs::write(dir.path().join("b.txt"), "改 b\n").expect("write");
        git(dir.path(), &["add", "b.txt"]);

        commit_groups(
            dir.path(),
            &Spec::default(),
            &[group("feat: 只提交 b", &["b.txt"])],
        )
        .expect("未选中的 staged-only 文件不该挡提交");

        assert_eq!(git(dir.path(), &["show", "HEAD:b.txt"]).trim_end(), "改 b");
        let left = status::list(dir.path()).expect("status");
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(left[0].path, "a.txt");
        assert!(left[0].staged, "a 的暂存状态要保留");
        assert_eq!(
            git(dir.path(), &["show", ":a.txt"]).trim_end(),
            "只暂存",
            "a 在暂存区里的内容不能被重置"
        );
    }

    #[test]
    fn a_nonconformant_group_blocks_the_whole_batch() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "改\n").expect("write");
        let before = head_count(dir.path());

        let err = commit_groups(dir.path(), &Spec::default(), &[group("wip", &["a.txt"])])
            .expect_err("不合规的组不能提交");
        assert!(
            matches!(err, GitError::GroupNotConformant { index: 0, .. }),
            "{err:?}"
        );
        assert_eq!(head_count(dir.path()), before);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "改\n",
            "被拒时工作区不能被碰"
        );
    }

    /// 重命名必须带上来源路径，否则临时索引还留着 HEAD 里的旧文件，提交会变成"新增"。
    #[test]
    fn a_rename_is_committed_with_its_source_path() {
        let dir = repo_with_base();
        git(dir.path(), &["mv", "a.txt", "renamed.txt"]);
        fs::write(dir.path().join("renamed.txt"), "base\nmore\n").expect("write");

        commit_groups(
            dir.path(),
            &Spec::default(),
            &[group("refactor: 改名", &["renamed.txt"])],
        )
        .expect("提交重命名");

        let tree = git(dir.path(), &["ls-tree", "--name-only", "HEAD"]);
        assert!(
            !tree.lines().any(|name| name == "a.txt"),
            "旧路径要消失：{tree}"
        );
        assert!(tree.lines().any(|name| name == "renamed.txt"), "{tree}");
        let renamed = process::run(
            Some(dir.path()),
            &["show", "--pretty=format:", "--name-status", "HEAD"],
        )
        .expect("show");
        assert!(
            renamed.stdout.lines().any(|line| line.starts_with('R')),
            "要记成重命名而不是新增：{}",
            renamed.stdout
        );
    }

    /// 改名之后旧路径又被重新创建：改名组只删索引里的旧条目，重建的文件归它自己那一组。
    /// 否则 `git add` 会把重建内容加回来，改名悄悄变成"新增 + 保留旧文件"。
    #[test]
    fn a_recreated_rename_source_is_not_swept_back_in() {
        let dir = repo_with_base();
        git(dir.path(), &["mv", "a.txt", "renamed.txt"]);
        fs::write(dir.path().join("a.txt"), "旧路径重新出现\n").expect("write");

        commit_groups(
            dir.path(),
            &Spec::default(),
            &[
                group("refactor: 改名", &["renamed.txt"]),
                group("feat: 重新使用旧路径", &["a.txt"]),
            ],
        )
        .expect("两条路径各自成组");

        let first = git(
            dir.path(),
            &["show", "--pretty=format:", "--name-status", "HEAD~1"],
        );
        assert!(
            first.lines().any(|line| line.starts_with('R')),
            "第一条要是改名：{first}"
        );
        let second = git(
            dir.path(),
            &["show", "--pretty=format:", "--name-status", "HEAD"],
        );
        assert!(
            second
                .lines()
                .any(|line| line.starts_with('A') && line.ends_with("a.txt")),
            "第二条才把重建的旧路径加回来：{second}"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "旧路径重新出现\n"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("renamed.txt")).expect("read"),
            "base\n"
        );
        assert!(status::list(dir.path()).expect("status").is_empty());
    }

    #[test]
    fn an_initial_commit_can_be_split() {
        let dir = init_repo();
        fs::write(dir.path().join("a.txt"), "一\n").expect("write");
        fs::write(dir.path().join("b.txt"), "二\n").expect("write");

        let commits = commit_groups(
            dir.path(),
            &Spec::default(),
            &[
                group("feat: 先放 a", &["a.txt"]),
                group("fix: 再放 b", &["b.txt"]),
            ],
        )
        .expect("空仓库也能拆");

        assert_eq!(commits.len(), 2);
        assert_eq!(head_count(dir.path()), 2);
        assert!(status::list(dir.path()).expect("status").is_empty());
    }

    /// `git rm --cached` 会让同一路径同时出现「已暂存删除」与「未跟踪」两条状态。
    /// 整文件提交只能表达其中一种，必须拒绝而不是悄悄把删除抵消掉。
    #[test]
    fn a_path_with_two_status_records_is_refused() {
        let dir = repo_with_base();
        git(dir.path(), &["rm", "-q", "--cached", "a.txt"]);

        let err = context(dir.path()).expect_err("双重状态的路径不能在猜测下拆分");
        assert!(matches!(err, GitError::BadSplit { .. }), "{err:?}");

        let err = commit_groups(
            dir.path(),
            &Spec::default(),
            &[group("feat: 想提交", &["a.txt", "b.txt"])],
        )
        .expect_err("直接调用也不能绕过");
        assert!(matches!(err, GitError::BadSplit { .. }), "{err:?}");
    }

    /// 工作区已经还原、改动只留在索引里的文件：整文件提交会把它丢掉，必须在动手前拒绝。
    #[test]
    fn a_change_that_lives_only_in_the_index_is_refused() {
        let dir = repo_with_base();
        fs::write(dir.path().join("a.txt"), "暂存后又改回去\n").expect("write");
        git(dir.path(), &["add", "a.txt"]);
        fs::write(dir.path().join("a.txt"), "base\n").expect("write");

        let err = commit_groups(
            dir.path(),
            &Spec::default(),
            &[group("feat: 想提交", &["a.txt"])],
        )
        .expect_err("索引独有的改动不能被工作区内容覆盖");
        assert!(matches!(err, GitError::BadSplit { .. }), "{err:?}");
        assert!(
            format!("{err:?}").contains("只留在暂存区"),
            "文案要说清原因：{err:?}"
        );
    }

    /// 暂存新增后又在工作区删掉：工作区与 HEAD 对这个路径都没有内容，索引里却有一条新增。
    /// 整文件提交同样会把这条新增丢掉，不能只看 MM。
    #[test]
    fn an_index_only_addition_is_refused_too() {
        let dir = repo_with_base();
        fs::write(dir.path().join("new.txt"), "新文件\n").expect("write");
        git(dir.path(), &["add", "new.txt"]);
        fs::remove_file(dir.path().join("new.txt")).expect("remove");

        let err = commit_groups(
            dir.path(),
            &Spec::default(),
            &[group("feat: 想提交", &["new.txt"])],
        )
        .expect_err("索引独有的新增不能被静默丢掉");
        assert!(matches!(err, GitError::BadSplit { .. }), "{err:?}");
        assert!(format!("{err:?}").contains("只留在暂存区"), "{err:?}");
    }
}
