//! 合并冲突解决器（§7.13）。
//!
//! 状态来源是索引里的三个 stage，不是工作区文件：
//! - stage 1 = 共同祖先（base）
//! - stage 2 = 我方（ours，HEAD）
//! - stage 3 = 对方（theirs）
//!
//! 工作区里那个带 `<<<<<<<` 标记的文件只是"某一方留下的草稿"，不是解法。
//! 界面上的三方视图一律从 `git show :N:<path>` 取，读到的一定是入库时的原始内容。
//!
//! 全部标记完成之后才 `git add`，续跑按中断态分派（§7.13「收尾」）：
//! merge 用 `-c core.editor=true git commit`，rebase/cherry-pick 用 `--continue`。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::process;
use super::refs::Interrupt;
use crate::error::GitError;

/// 单个 stage 的正文。二进制只给大小，不给正文（界面也不该给编辑框）。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct StageContent {
    pub text: Option<String>,
    pub size: u64,
    pub binary: bool,
}

/// 冲突文件的三方内容。
///
/// 三栏都可能是 `None`，各对应一种冲突：
/// 没有 base = 改删/删改/两边新增；没有 ours 或没有 theirs = 有一方把这个文件删了。
/// 界面按 `ConflictKind` 决定画几栏，不要假设一定有三栏。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Sides {
    /// 共同祖先（stage 1）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<StageContent>,
    /// 我方（stage 2）。我方删了这个文件时是 None
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ours: Option<StageContent>,
    /// 对方（stage 3）。对方删了这个文件时是 None
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theirs: Option<StageContent>,
    /// 在场的那几栏里只要有一个是二进制就是 true：界面不给这类文件开逐块合并
    pub binary: bool,
}

/// 一个未合并条目。界面上一个卡片对应一个。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub path: String,
    /// porcelain v1 的两位状态，如 `UU` / `DU` / `AA`
    pub status: String,
    pub kind: ConflictKind,
    /// `kind` 的中文说法。中文字由 Rust 侧一并给出，界面各处不自己拼
    pub label: &'static str,
    /// 能不能逐块合并。
    ///
    /// **界面直接用这一个值，不要自己从 `sides` 反推**：这里是看过索引里三个 stage
    /// 之后得出的结论，界面拿 `sides` 猜则会在改删、子模块这些三栏不全的情形下猜错，
    /// 然后给用户开一个拼不出正确结果的合并区。
    pub three_way: bool,
    /// 只能选一边（与 `three_way` 互为反面，一起给是为了界面不必自己取反）
    pub pick_side_only: bool,
    /// 双改名时对端的路径。同一个卡片里有两个文件名，界面要按对端路径配对展示
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_path: Option<String>,
    /// 双改名时的原路径（stage 1 只挂在这个路径上）。用来在选中一边时把两侧的改名一起收尾
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rename_from: Option<String>,
    /// 工作区里那份带冲突标记的草稿。存疑时用户想看的就是它
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_text: Option<String>,
    pub sides: Sides,
}

/// 冲突类型。六类穷举在 §7.13 的验收里，每一类界面上要说清"为什么只能这么解"。
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum ConflictKind {
    /// 内容冲突：两边都改了同一段，三方都在
    Content,
    /// 我方改了、对方删了（`DU`）
    ModifyDelete,
    /// 我方删了、对方改了（`UD`）
    DeleteModify,
    /// 两边都新增（`AA`）
    BothAdded,
    /// 双改名（`AA` 且两侧都有来源路径）：按对端路径配对展示
    RenameRename,
    /// 二进制：只给"选一边"
    Binary,
    /// 子模块指针（mode 160000）。那一端的提交号在本仓库里查不到，别假装能合并
    Submodule,
}

impl ConflictKind {
    /// 给用户看的一句话，决定界面上给哪些按钮（§7.13 的降级穷举）
    pub fn label(self) -> &'static str {
        match self {
            Self::Content => "内容冲突：两边改了同一段，可以逐块取舍",
            Self::ModifyDelete => "改删冲突：我方改了、对方删了这个文件",
            Self::DeleteModify => "删改冲突：我方删了这个文件、对方改了它",
            Self::BothAdded => "两边都新增了同一个文件",
            Self::RenameRename => "双改名：两边把同一个文件改成了两个名字",
            Self::Binary => "二进制冲突：只能选一边，没有逐块取舍的余地",
            Self::Submodule => "子模块冲突：选一边提交号，没有正文可合并",
        }
    }

    /// 能不能逐块合并。只有三方都在且都是文本才行。
    pub fn three_way(self) -> bool {
        matches!(self, Self::Content)
    }

    /// 能不能只靠"选一边"解决。改删、删改、二进制、子模块、双改名都只能这样。
    pub fn pick_side_only(self) -> bool {
        !self.three_way()
    }
}

/// 索引里的一条未合并记录（`git ls-files -u` 的一行）。
#[derive(Clone, Debug)]
struct StageEntry {
    /// 按路径归组用它。双改名会出现两条 path 不同、oid 相同的记录
    path: String,
    mode: String,
    oid: String,
    stage: u8,
}

/// 列出当前仓库全部未合并条目。
///
/// 走 `ls-files -u -z` 而不是从 `status` 的 `UU` 推：只有索引里有 stage 才叫冲突，
/// 界面上的卡片必须与 `git add` 之后消失的东西一一对应。
pub fn list(repo: &Path) -> Result<Vec<Conflict>, GitError> {
    let raw = process::run(Some(repo), &["ls-files", "-u", "-z"])?.expect_success()?;
    let entries = parse_unmerged(&raw)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    let mut cards: Vec<Conflict> = Vec::new();
    let mut singles: Vec<StageEntry> = Vec::new();
    for (path, group) in group_by_path(entries) {
        if group.len() == 1 {
            // 双改名时 git 把三个 stage 拆挂到三个路径上：原路径只有 stage1，两个新名字
            // 分别只有 stage2 / stage3。单条记录不能走 build（会嫌 stage 不足），先攒着配对
            if let Some(entry) = group.into_iter().next() {
                singles.push(entry);
            }
            continue;
        }
        cards.push(build(repo, path, group)?);
    }
    if !singles.is_empty() {
        cards.extend(build_singles(repo, singles)?);
    }
    // 界面按路径排序，"第一个没解决的"才稳定。git 自己的顺序是索引序，不保证可读
    cards.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(cards)
}

/// 把散落的单 stage 记录还原成卡片。
///
/// 双改名的典型形态：`DD a.txt`（只有 stage1）、`AU b.txt`（只有 stage2）、
/// `UA c.txt`（只有 stage3）。三个一组配成一张 `RenameRename` 卡片；配不齐的
/// （例如多组改名混在一起、配对失败）逐条给孤儿卡片，每条仍能用「选一边 / 接受删除」
/// 单独解决，不会因为一条记录坏了整页读不出来。
fn build_singles(repo: &Path, singles: Vec<StageEntry>) -> Result<Vec<Conflict>, GitError> {
    let mut sources: Vec<StageEntry> = Vec::new();
    let mut ours_list: Vec<StageEntry> = Vec::new();
    let mut theirs_list: Vec<StageEntry> = Vec::new();
    let mut unknown: Vec<StageEntry> = Vec::new();
    for entry in singles {
        match entry.stage {
            1 => sources.push(entry),
            2 => ours_list.push(entry),
            3 => theirs_list.push(entry),
            _ => unknown.push(entry),
        }
    }

    if !sources.is_empty()
        && sources.len() == ours_list.len()
        && sources.len() == theirs_list.len()
        && unknown.is_empty()
    {
        if let (Some(ours_match), Some(theirs_match)) = (
            best_assignment(repo, &sources, &ours_list),
            best_assignment(repo, &sources, &theirs_list),
        ) {
            let mut cards = Vec::with_capacity(sources.len());
            for (i, source) in sources.iter().enumerate() {
                let ours = &ours_list[ours_match[i]];
                let theirs = &theirs_list[theirs_match[i]];
                cards.push(build_rename(repo, source, ours, theirs)?);
            }
            return Ok(cards);
        }
    }

    // 配对失败：全部退回孤儿卡片，至少在界面上看得见、能一条条处理
    let mut all = sources;
    all.extend(ours_list);
    all.extend(theirs_list);
    all.extend(unknown);
    all.sort_by(|a, b| a.path.cmp(&b.path));
    all.iter().map(|entry| build_orphan(repo, entry)).collect()
}

/// 按内容相似度把 sources 一一配给 targets。返回 `sources[i] -> targets[?]` 的下标。
///
/// 单组时不需要算；多组时同 oid 直接满分，否则比共有行占比。配对只影响"三路径算不算一组"，
/// 名字不是靠猜路径前缀，而是靠 git 里同一份内容改名而来。
fn best_assignment(
    repo: &Path,
    sources: &[StageEntry],
    targets: &[StageEntry],
) -> Option<Vec<usize>> {
    let n = sources.len();
    if n == 0 || n != targets.len() {
        return None;
    }
    if n == 1 {
        return Some(vec![0]);
    }
    let mut scored: Vec<(f64, usize, usize)> = Vec::with_capacity(n * n);
    for (i, source) in sources.iter().enumerate() {
        for (j, target) in targets.iter().enumerate() {
            let score = similarity(repo, source, target);
            scored.push((score, i, j));
        }
    }
    // f64 没有 Ord：按分数降序手写比较；分数相同时按下标稳定排序
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
    });
    let mut assigned: Vec<Option<usize>> = vec![None; n];
    let mut used_target = vec![false; n];
    for (_, i, j) in scored {
        if assigned[i].is_some() || used_target[j] {
            continue;
        }
        assigned[i] = Some(j);
        used_target[j] = true;
    }
    assigned.into_iter().collect()
}

/// 两份 stage 内容的相似度：同 oid 是 2，否则取"共有非空行数 / 较多一侧的行数"。
fn similarity(repo: &Path, a: &StageEntry, b: &StageEntry) -> f64 {
    if a.oid == b.oid {
        return 2.0;
    }
    let lines = |entry: &StageEntry| -> Vec<String> {
        let Ok(out) = process::run_bytes(Some(repo), &["cat-file", "blob", &entry.oid], &[]) else {
            return Vec::new();
        };
        let Ok(bytes) = out.expect_success() else {
            return Vec::new();
        };
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| line.trim_end().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    };
    let (la, lb) = (lines(a), lines(b));
    if la.is_empty() && lb.is_empty() {
        return 0.0;
    }
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in &la {
        *counts.entry(line.as_str()).or_insert(0) += 1;
    }
    let mut common = 0usize;
    for line in &lb {
        if let Some(left) = counts.get_mut(line.as_str()) {
            if *left > 0 {
                *left -= 1;
                common += 1;
            }
        }
    }
    common as f64 / la.len().max(lb.len()).max(1) as f64
}

/// 一张双改名卡片：原路径（stage1）、我方新路径（stage2）、对方新路径（stage3）。
fn build_rename(
    repo: &Path,
    source: &StageEntry,
    ours: &StageEntry,
    theirs: &StageEntry,
) -> Result<Conflict, GitError> {
    let base = content_of(repo, &source.oid, &source.mode)?;
    let ours_content = content_of(repo, &ours.oid, &ours.mode)?;
    let theirs_content = content_of(repo, &theirs.oid, &theirs.mode)?;
    let binary = base.binary || ours_content.binary || theirs_content.binary;
    Ok(Conflict {
        worktree_text: worktree_text(repo, &ours.path)?,
        sides: Sides {
            base: Some(base),
            ours: Some(ours_content),
            theirs: Some(theirs_content),
            binary,
        },
        path: ours.path.clone(),
        label: ConflictKind::RenameRename.label(),
        three_way: false,
        pick_side_only: true,
        // 两个改名目标都是"新增"，界面的状态列照 AA 显示
        status: "AA".to_string(),
        kind: ConflictKind::RenameRename,
        other_path: Some(theirs.path.clone()),
        rename_from: Some(source.path.clone()),
    })
}

/// 配不上组的单 stage 记录：仍按双改名展示，但只有手里这一版可用。
fn build_orphan(repo: &Path, entry: &StageEntry) -> Result<Conflict, GitError> {
    let content = content_of(repo, &entry.oid, &entry.mode)?;
    let (status, base, ours, theirs) = match entry.stage {
        1 => ("DD", Some(content), None, None),
        2 => ("AU", None, Some(content), None),
        3 => ("UA", None, None, Some(content)),
        _ => {
            return Err(GitError::ParseFailure {
                snippet: process::snippet(&entry.path),
            })
        }
    };
    let binary = base
        .as_ref()
        .into_iter()
        .chain(ours.as_ref())
        .chain(theirs.as_ref())
        .any(|side| side.binary);
    Ok(Conflict {
        worktree_text: worktree_text(repo, &entry.path)?,
        sides: Sides {
            base,
            ours,
            theirs,
            binary,
        },
        path: entry.path.clone(),
        label: ConflictKind::RenameRename.label(),
        three_way: false,
        pick_side_only: true,
        status: status.to_string(),
        kind: ConflictKind::RenameRename,
        other_path: None,
        rename_from: None,
    })
}

/// 还没解决完时返回 `NotClean`——界面据此禁用"提交/摘取"按钮，而不是让 git 报错。
pub fn ensure_all_resolved(repo: &Path) -> Result<(), GitError> {
    let left = list(repo)?;
    if left.is_empty() {
        return Ok(());
    }
    Err(GitError::NotClean {
        detail: format!("还有 {} 个文件没有解决冲突", left.len()),
    })
}

/// 解决方式：直接用某一边的内容，或者用户手改的正文。
#[derive(Debug)]
pub enum Resolution {
    /// 取我方（stage 2）
    Ours,
    /// 取对方（stage 3）
    Theirs,
    /// 手改。正文就是用户看到的，写回去的就是它——不做任何再加工
    Text(String),
}

/// 把一个冲突文件标记成已解决：写正文 → `git add`。
///
/// 走 `git add` 而不是 `update-index --cacheinfo`：用户可能是在编辑区里逐块拼的，
/// 让 git 自己去读工作区那份才是他真正看过的内容。
pub fn resolve(repo: &Path, path: &str, how: Resolution) -> Result<(), GitError> {
    // 路径先校验再碰 git。git 自己也会拒越界路径（报错难看且版本相关），
    // 但不能把防线交给对端：前端的路径原样传过来，校验必须在我们这边先做完。
    let target = absolute(repo, path)?;
    // 双改名是"一张卡片对应三个路径"：选一边意味着留下一个名字、删掉另一个名字，
    // 只按 `path` 写一份正文加 `git add -- path` 清不掉另外两条 unmerged 记录
    if let Some(card) = list(repo)?.into_iter().find(|card| {
        card.path == path && card.kind == ConflictKind::RenameRename && card.rename_from.is_some()
    }) {
        return resolve_rename_rename(repo, &card, how);
    }
    // 先把未合并条目留一份快照：`git add` 之后索引里就没有 stage 了，
    // 想在操作收尾前退回未解决只能靠它
    remember_unmerged(repo, path);
    // 子模块指针不能走"写文件 + add"：它在工作区里是个目录（或根本不存在），
    // `:3:sub` 这种取法对 gitlink 也不成立。只能直接改索引里的那一条。
    if let Some(resolved) = resolve_gitlink(repo, path, &how)? {
        return Ok(resolved);
    }
    match how {
        Resolution::Ours => write_worktree(&target, &stage_bytes(repo, path, 2)?)?,
        Resolution::Theirs => write_worktree(&target, &stage_bytes(repo, path, 3)?)?,
        Resolution::Text(text) => write_worktree(&target, text.as_bytes())?,
    }
    // 空正文也要 add：解成"两边都删掉"是一个正当的答案
    process::run(Some(repo), &["add", "-A", "--", path])?.expect_success()?;
    Ok(())
}

/// 双改名的收尾：留下选中一侧的新路径（写入那一版正文），删掉另一侧的新路径与
/// 原来的老路径，最后对三个路径一起 `git add -A`，把三条 unmerged 记录一次清干净。
fn resolve_rename_rename(repo: &Path, card: &Conflict, how: Resolution) -> Result<(), GitError> {
    let other = card
        .other_path
        .as_deref()
        .ok_or_else(|| GitError::NotClean {
            detail: "这张双改名卡片缺少对端路径，无法自动收尾".into(),
        })?;
    let from = card
        .rename_from
        .as_deref()
        .ok_or_else(|| GitError::NotClean {
            detail: "这张双改名卡片缺少原路径，无法自动收尾".into(),
        })?;
    let (keep, keep_stage, drop) = match how {
        Resolution::Ours => (card.path.as_str(), 2u8, other),
        Resolution::Theirs => (other, 3u8, card.path.as_str()),
        Resolution::Text(_) => {
            return Err(GitError::NotClean {
                detail: "双改名只能整份选一边，不能直接写正文".into(),
            })
        }
    };
    // 三个路径都先校验，避免改到一半才发现越界
    let keep_path = absolute(repo, keep)?;
    let drop_path = absolute(repo, drop)?;
    let from_path = absolute(repo, from)?;
    let bytes = stage_bytes(repo, keep, keep_stage)?;
    write_worktree(&keep_path, &bytes)?;
    remove_if_exists(&drop_path, drop)?;
    if from != keep && from != drop {
        remove_if_exists(&from_path, from)?;
    }
    process::run(Some(repo), &["add", "-A", "--", from, drop, keep])?.expect_success()?;
    Ok(())
}

/// 删掉工作区里的一个路径（不存在就跳过）。Windows 上文件可能被占着，报错要说清楚。
fn remove_if_exists(target: &Path, path: &str) -> Result<(), GitError> {
    if target.exists() {
        std::fs::remove_file(target)
            .map_err(|err| GitError::Internal(format!("无法删除 {path}：{err}")))?;
    }
    Ok(())
}

/// 子模块冲突的解法：把选中的那个 gitlink 提交号写回索引。
///
/// 返回 `None` 表示"这个路径不是子模块冲突"，走普通的写文件那一条。
fn resolve_gitlink(repo: &Path, path: &str, how: &Resolution) -> Result<Option<()>, GitError> {
    let raw = process::run(Some(repo), &["ls-files", "-u", "-z", "--", path])?.expect_success()?;
    let entries = parse_unmerged(&raw)?;
    if !entries.iter().any(|entry| entry.mode == SUBMODULE_MODE) {
        return Ok(None);
    }

    let chosen = match how {
        Resolution::Ours => 2,
        Resolution::Theirs => 3,
        // 手改子模块就是选一个提交号。界面给的是选中那栏的 oid，不给输入框——
        // 让用户手输 40 位十六进制只会输错
        Resolution::Text(_) => {
            return Err(GitError::NotClean {
                detail: "子模块冲突只能选一边（选一边的提交号），不能手改正文".into(),
            })
        }
    };
    let Some(entry) = entries.iter().find(|entry| entry.stage == chosen) else {
        return Err(GitError::NotClean {
            detail: format!("{path} 没有第 {chosen} 版可选"),
        });
    };
    process::run(
        Some(repo),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            SUBMODULE_MODE,
            &entry.oid,
            path,
        ],
    )?
    .expect_success()?;
    Ok(Some(()))
}

/// 改删/删改这类"一方没了"的文件：删掉工作区里的它并 `git add -A`。
///
/// 界面上的"接受删除"就是这一条。走工作区删除而不是索引技巧，
/// 这样解决完之后 `status` 与手搓 git 的结果完全一致。
pub fn accept_deletion(repo: &Path, path: &str) -> Result<(), GitError> {
    let target = absolute(repo, path)?;
    remember_unmerged(repo, path);
    // Windows 上文件可能被别的进程占着，删不掉就说清楚，别把索引先改了留下不一致
    if target.exists() {
        std::fs::remove_file(&target)
            .map_err(|err| GitError::Internal(format!("无法删除 {path}：{err}")))?;
    }
    process::run(Some(repo), &["add", "-A", "--", path])?.expect_success()?;
    Ok(())
}

/// 全部标记完之后续跑。
///
/// 按中断态分派（§7.13「收尾」）：
/// - merge：`-c core.editor=true git commit`（`--continue` 在 merge 上不存在）
/// - rebase / cherry-pick / revert：`<cmd> --continue`
///
/// 一律注入 `core.editor=true`：git 要开编辑器的地方会立刻拿到一个空编辑器返回，
/// 于是它沿用我们已经在暂存区里放好的提交信息。**绝不让编辑器弹到界面上**，
/// 那会让用户在 Tauri 窗口后面找 git 的编辑器窗口。
pub fn continue_operation(
    repo: &Path,
    kind: Interrupt,
    message: Option<&str>,
) -> Result<(), GitError> {
    if kind == Interrupt::None {
        return Err(GitError::NotClean {
            detail: "现在没有进行中的操作，没有东西可以续跑".into(),
        });
    }
    // 续跑之前必须先确认没有遗留冲突，否则 --continue 会中途再停一次
    ensure_all_resolved(repo)?;

    let args: Vec<&str> = match kind {
        Interrupt::Merge => {
            let mut args = vec!["-c", "core.editor=true"];
            if let Some(message) = message {
                args.push("commit");
                args.push("-m");
                args.push(message);
            } else {
                // 没给信息就沿用 MERGE_MSG，`core.editor=true` 让 git 立刻接受它
                args.push("commit");
                args.push("--no-edit");
            }
            args
        }
        Interrupt::Rebase => vec!["rebase", "--continue"],
        Interrupt::CherryPick => vec!["cherry-pick", "--continue"],
        Interrupt::Revert => vec!["revert", "--continue"],
        Interrupt::None => unreachable!("上面已经拒了"),
    };
    process::run_with_env(Some(repo), &args, &[("GIT_EDITOR", "true")])?.expect_success()?;
    Ok(())
}

// ---------------------------------------------------------------- 组装

fn build(repo: &Path, path: String, group: Vec<StageEntry>) -> Result<Conflict, GitError> {
    let stage = |n: u8| group.iter().find(|e| e.stage == n).cloned();
    let (base_entry, ours_entry, theirs_entry) = (stage(1), stage(2), stage(3));

    // 一个冲突条目至少要有两个 stage：一个 stage 是普通待提交文件，不是冲突。
    // 少于两个说明索引被外部改过（另一个进程、坏了的 rebase），报出来而不是画一张空卡片
    if [
        base_entry.is_some(),
        ours_entry.is_some(),
        theirs_entry.is_some(),
    ]
    .iter()
    .filter(|present| **present)
    .count()
        < 2
    {
        return Err(GitError::ParseFailure {
            snippet: process::snippet(&format!("{path} 的未合并记录不足两个 stage")),
        });
    }

    // 缺 stage 就是"有一方把它删了"：改删/删改两类冲突的真实形态，不做降级
    let content = |entry: Option<&StageEntry>| -> Result<Option<StageContent>, GitError> {
        entry.map(|e| content_of(repo, &e.oid, &e.mode)).transpose()
    };
    let (base, ours, theirs) = (
        content(base_entry.as_ref())?,
        content(ours_entry.as_ref())?,
        content(theirs_entry.as_ref())?,
    );

    let status = unmerged_status(base.is_some(), ours.is_some(), theirs.is_some());
    let other_path = other_path_of(repo, &path, &ours_entry, &theirs_entry)?;
    // 任一在场的是二进制或子模块指针，就不是能逐块合并的文本冲突
    let any_binary = [&base, &ours, &theirs]
        .into_iter()
        .flatten()
        .any(|c| c.binary);
    let submodule = [base_entry, ours_entry, theirs_entry]
        .into_iter()
        .flatten()
        .any(|e| e.mode == SUBMODULE_MODE);
    let kind = classify(&status, submodule, any_binary, other_path.is_some());

    Ok(Conflict {
        worktree_text: worktree_text(repo, &path)?,
        sides: Sides {
            base,
            ours,
            theirs,
            binary: any_binary,
        },
        path,
        label: kind.label(),
        three_way: kind.three_way(),
        pick_side_only: kind.pick_side_only(),
        status,
        kind,
        other_path,
        rename_from: None,
    })
}

/// 冲突类型判定。判据是 §7.13 穷举的六类。
///
/// 顺序即优先级：子模块先于一切（它压根没有正文），然后按 stage 的组合，
/// 最后才是"有祖先的三方都在"里的文本 / 二进制之分。
fn classify(status: &str, submodule: bool, binary: bool, rename_rename: bool) -> ConflictKind {
    if submodule {
        return ConflictKind::Submodule;
    }
    // git 的 ours = HEAD = 当前分支，theirs = 被合进来的那个分支，
    // 所以 UD（deleted by them）与 DU（deleted by us）不能弄反
    match status {
        // UD = deleted by them：我方改了、对方删了
        "UD" => ConflictKind::ModifyDelete,
        // DU = deleted by us：我方删了、对方改了
        "DU" => ConflictKind::DeleteModify,
        "AA" => {
            if rename_rename {
                ConflictKind::RenameRename
            } else {
                ConflictKind::BothAdded
            }
        }
        // UU：三方都在且都是文本才谈得上逐块合并
        _ if binary => ConflictKind::Binary,
        _ => ConflictKind::Content,
    }
}

/// 从三个 stage 的存在性反推出 porcelain 的两位状态。
///
/// `git ls-files -u` 只说"有哪些 stage"，不说两位状态；两位状态是 status 的语义。
/// 但两者一一对应，所以按 stage 的组合重建即可，不必再跑一次 status：
/// 1+2+3 = `UU`，1+2 = 对方删了（`UD`），1+3 = 我方删了（`DU`），2+3 = 两边都新增（`AA`）。
fn unmerged_status(has_base: bool, has_ours: bool, has_theirs: bool) -> String {
    match (has_base, has_ours, has_theirs) {
        (true, true, true) => "UU",
        (true, true, false) => "UD",
        (true, false, true) => "DU",
        (false, true, true) => "AA",
        // 只有两个 stage 的组合在这里不会出现（那样就不是冲突了），落到 UU 是最接近的读法
        _ => "UU",
    }
    .to_string()
}

/// 双改名时找对端路径。两边都新增（AA）且两个路径指向同一个 blob，就是双改名。
fn other_path_of(
    repo: &Path,
    path: &str,
    ours: &Option<StageEntry>,
    theirs: &Option<StageEntry>,
) -> Result<Option<String>, GitError> {
    let same_blob = ours
        .as_ref()
        .zip(theirs.as_ref())
        .is_some_and(|(ours, theirs)| ours.oid == theirs.oid);
    if !same_blob {
        return Ok(None);
    }
    let raw = process::run(Some(repo), &["ls-files", "-u", "-z", "--", path])?.expect_success()?;
    let entries = parse_unmerged(&raw)?;
    let same_blob = entries
        .iter()
        .find(|e| e.stage == 2)
        .zip(entries.iter().find(|e| e.stage == 3))
        .is_some_and(|(ours, theirs)| ours.oid == theirs.oid);
    if !same_blob {
        return Ok(None);
    }
    // 同一个 blob 挂在两个路径上就是双改名，把不是自己的那个路径作为"对端"
    Ok(entries_paths(repo, path).into_iter().find(|p| p != path))
}

/// 同一个冲突涉及的其它路径。双改名时那就是对端那个路径。
fn entries_paths(repo: &Path, path: &str) -> Vec<String> {
    match process::run(Some(repo), &["ls-files", "-u", "-z", "--", path]) {
        Ok(out) => match out.expect_success() {
            Ok(raw) => parse_unmerged(&raw)
                .unwrap_or_default()
                .into_iter()
                .map(|e| e.path)
                .collect(),
            Err(_) => Vec::new(),
        },
        Err(_) => Vec::new(),
    }
}

/// 读一个 stage 的内容。
///
/// 子模块指针（mode 160000）必须**先**短路：它在库里是一个 gitlink，本仓库里查不到
/// 那个 commit 对象，`cat-file -s` 会直接 fatal。所以大小报 0（“不知道”）而不是报错——
/// 界面只需要知道它没有正文。
fn content_of(repo: &Path, oid: &str, mode: &str) -> Result<StageContent, GitError> {
    if mode == SUBMODULE_MODE {
        return Ok(StageContent {
            text: None,
            size: 0,
            binary: true,
        });
    }

    let size = process::run(Some(repo), &["cat-file", "-s", oid])?.expect_success()?;
    let size = size
        .trim()
        .parse::<u64>()
        .map_err(|_| GitError::ParseFailure {
            snippet: process::snippet(&format!("{oid} 的大小读不出来")),
        })?;

    let bytes =
        process::run_bytes(Some(repo), &["cat-file", "blob", oid], &[])?.expect_success()?;
    // 文本判定：前 8 KB 找 NUL（二进制）；再校验整份是否合法 UTF-8。
    // 非 UTF-8 文本（GBK、Latin-1 等）同样按"不能逐块合并"处理：合并工具会把正文
    // 经 JS 字符串回传再按 UTF-8 写回，先做 lossy 解码等于把原字节替换成 U+FFFD，
    // 写回去会毁文件。这类冲突只能整份选边（那条路按原始字节落盘）。
    let binary =
        bytes[..bytes.len().min(8192)].contains(&0) || std::str::from_utf8(&bytes).is_err();
    Ok(StageContent {
        text: (!binary).then(|| String::from_utf8_lossy(&bytes).into_owned()),
        size,
        binary,
    })
}

/// stage 的原始字节。取"我方/对方"时按字节原样落盘，不经任何解码——
/// 走一次 UTF-8 往返就把二进制文件写坏了。
fn stage_bytes(repo: &Path, path: &str, stage: u8) -> Result<Vec<u8>, GitError> {
    let spec = format!(":{stage}:{path}");
    // 该 stage 不存在就是"这一方把这个文件删了"，取它的界面按钮本来就不该亮。
    // 走到这里说明是绕过界面直接调命令，报出来而不是当成空文件写回去。
    let out = process::run(Some(repo), &["cat-file", "-e", &spec])?;
    if !out.success {
        return Err(GitError::NotClean {
            detail: format!(
                "{path} 没有第 {stage} 版（{}），要接受删除请用「接受删除」",
                if stage == 2 {
                    "我方把它删了"
                } else {
                    "对方把它删了"
                }
            ),
        });
    }
    process::run_bytes(Some(repo), &["cat-file", "blob", &spec], &[])?.expect_success()
}

/// 工作区里那份带 `<<<<<<<` 标记的草稿。不存在或读不出（子模块目录、二进制）时是 None。
fn worktree_text(repo: &Path, path: &str) -> Result<Option<String>, GitError> {
    let target = absolute(repo, path)?;
    let Ok(bytes) = std::fs::read(&target) else {
        return Ok(None);
    };
    if bytes.len() > MAX_WORKTREE_BYTES || bytes[..bytes.len().min(8192)].contains(&0) {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// 工作区草稿最多读这么多字节。冲突文件基本都是文本，超过这个量级的多半是生成物。
const MAX_WORKTREE_BYTES: usize = 1024 * 1024;

/// FNV-1a 64 位内容哈希。只用来判断工作区文件在面板打开后有没有被外部改过，不用于安全场景。
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 工作区里这个文件当前内容的哈希。文件不存在（被外部删了）返回 None，同样算「变过」。
pub fn worktree_hash(repo: &Path, path: &str) -> Result<Option<String>, GitError> {
    let target = absolute(repo, path)?;
    match std::fs::read(&target) {
        Ok(bytes) => Ok(Some(format!("{:016x}", fnv1a64(&bytes)))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(GitError::Internal(format!(
            "无法读取 {}：{err}",
            target.display()
        ))),
    }
}

/// 把工作区当前的草稿读给界面（「读取外部内容」时用）。非 UTF-8 / 二进制 / 过大返回 None。
///
/// 与 `worktree_text` 的区别是不做 lossy 解码：读进编辑器后还会写回去，替换字符会毁文件。
pub fn worktree_content(repo: &Path, path: &str) -> Result<Option<String>, GitError> {
    let target = absolute(repo, path)?;
    let Ok(bytes) = std::fs::read(&target) else {
        return Ok(None);
    };
    if bytes.len() > MAX_WORKTREE_BYTES || bytes[..bytes.len().min(8192)].contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}
const SUBMODULE_MODE: &str = "160000";

/// 仓库路径 → 绝对路径，并且**拒绝越出仓库根**的路径。
///
/// 路径是从界面传进来的：`.git` 之类的前缀一旦拼出来就是任意文件写。
/// 界面给的路径本来也只可能是索引里那些，但校验放在 Rust 侧才有效。
fn absolute(repo: &Path, path: &str) -> Result<std::path::PathBuf, GitError> {
    if path.is_empty() || path.contains('\0') {
        return Err(GitError::ParseFailure {
            snippet: process::snippet(path),
        });
    }
    // `.git` 内部路径一律拒绝：写到 `.git/config` 或 `.git/hooks/post-checkout`
    // 等同于任意代码执行。界面给的路径只可能是索引里那些工作区文件，
    // 但校验放在 Rust 侧才有效——前端可以被绕过。
    if is_git_internal(path) {
        return Err(GitError::ParseFailure {
            snippet: process::snippet(path),
        });
    }
    let root = repo.canonicalize().map_err(|_| GitError::NotARepo)?;
    let joined = root.join(path);
    let normalized = normalize(&joined);
    if !normalized.starts_with(&root) {
        return Err(GitError::ParseFailure {
            snippet: process::snippet(path),
        });
    }
    // 规范化后再查一次：`foo/../.git/config` 之类在词法折叠后才暴露 `.git` 段
    if let Ok(relative) = normalized.strip_prefix(&root) {
        if is_git_internal_path(relative) {
            return Err(GitError::ParseFailure {
                snippet: process::snippet(path),
            });
        }
    }
    // 符号链接 / NTFS junction 可能让一条看起来在仓库内的路径指向仓库外。
    // 对已存在的文件 canonicalize 一次，验证真实物理位置仍在 root 内。
    // 不存在的文件（"接受删除"那条路）检查最近的已存在父目录。
    let probe = if normalized.exists() {
        normalized.clone()
    } else {
        normalized
            .parent()
            .filter(|p| p.starts_with(&root) && p.exists())
            .map(|p| p.to_path_buf())
            .unwrap_or(normalized.clone())
    };
    if let Ok(canonical) = probe.canonicalize() {
        if !canonical.starts_with(&root) {
            return Err(GitError::ParseFailure {
                snippet: process::snippet(path),
            });
        }
    }
    Ok(normalized)
}

/// 判断用户给的路径串是否指向 `.git` 内部。只做词法检查，用于 join 之前的早期拦截。
fn is_git_internal(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    normalized == ".git"
        || normalized.starts_with(".git/")
        || normalized.split('/').any(|seg| seg == ".git")
}

/// 判断一条相对于仓库根的 `Path` 是否落在 `.git` 子树内。
fn is_git_internal_path(relative: &std::path::Path) -> bool {
    relative.components().any(|comp| comp.as_os_str() == ".git")
}

/// 手写一遍 `.` / `..` 的折叠。`canonicalize` 在文件还不存在时（"接受删除"那条路）
/// 会对不上，所以这里只用纯词法的方式，跨盘符和符号链接交回给操作系统。
fn normalize(path: &Path) -> std::path::PathBuf {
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

/// 写工作区文件。父目录先建出来：双改名时目标路径所在目录可能还没建。
fn write_worktree(target: &Path, bytes: &[u8]) -> Result<(), GitError> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| GitError::Internal(format!("无法创建 {}：{err}", parent.display())))?;
    }
    std::fs::write(target, bytes).map_err(|err| GitError::Internal(format!("无法写入文件：{err}")))
}

// ---------------------------------------------------------------- 三方合并块（合并工具）

/// 一个合并块的类型。
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum BlockKind {
    /// 三方一致
    Unchanged,
    /// 只有我方改了（对方与基准一致）
    Ours,
    /// 只有对方改了（我方与基准一致）
    Theirs,
    /// 两边改成了同样的内容
    Both,
    /// 两边改得不一样：必须由人选
    Conflict,
}

/// 三方合并里的一个块。合并工具（Yours / Result / Theirs）靠它画高亮、逐块取舍。
///
/// 正文直接给在块里：界面拼「结果」就是按块选 ours / theirs 再接起来，
/// 不必再回头去切全文。行号是 0 基半开区间，用来把各栏滚到同一块。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MergeBlock {
    pub id: usize,
    pub kind: BlockKind,
    /// 我方（stage 2）在这一块里的正文
    pub ours: String,
    /// 对方（stage 3）在这一块里的正文
    pub theirs: String,
    pub ours_start: usize,
    pub ours_end: usize,
    pub theirs_start: usize,
    pub theirs_end: usize,
    pub base_start: usize,
    pub base_end: usize,
}

/// 一个文件的逐块合并数据。只对 `three_way` 的冲突有意义（三方都在且都是文本）。
///
/// 算法：`git diff --no-index -U0` 分别求 base→ours、base→theirs 的改动区间，
/// 再按「基准坐标上的区间是否重叠」把两边的改动归簇；同簇两边都有改动就是冲突块。
/// 自己手写 LCS 容易在空文件、末尾无换行这些边界上出错，交给 git 的 diff 更稳。
/// `ignore_whitespace` 为真时，diff 会忽略空白差异（`git diff -w`）：
/// 只改缩进 / 空格的改动不再单独成块，也不会被算成冲突。
pub fn blocks(
    repo: &Path,
    path: &str,
    ignore_whitespace: bool,
) -> Result<Vec<MergeBlock>, GitError> {
    let base = stage_text(repo, path, 1)?;
    let ours = stage_text(repo, path, 2)?;
    let theirs = stage_text(repo, path, 3)?;
    merge_blocks_with(&base, &ours, &theirs, ignore_whitespace)
}

/// 只把合并结果写回工作区，不 `git add`。对应「保存草稿」：文件仍然算未解决。
pub fn save_draft(repo: &Path, path: &str, text: &str) -> Result<(), GitError> {
    let target = absolute(repo, path)?;
    write_worktree(&target, text.as_bytes())
}

/// 只把文件标成已解决（`git add -A -- path`），不改正文。
///
/// 用户在外部编辑器里改完草稿回来走这条：正文已经在磁盘上，再经一次
/// JS 字符串回传反而有换行符被规整掉的风险。
pub fn mark_resolved(repo: &Path, path: &str) -> Result<(), GitError> {
    absolute(repo, path)?;
    remember_unmerged(repo, path);
    process::run(Some(repo), &["add", "-A", "--", path])?.expect_success()?;
    Ok(())
}

// ---------------------------------------------------------------- 撤销已解决的冲突

/// 解决前索引里的未合并条目。`git add` 之后它们就从索引里消失了，
/// 想在操作还没收尾前把文件退回"未解决"，只能靠当时留下的这份快照。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SnapshotEntry {
    mode: String,
    oid: String,
    stage: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ConflictSnapshot {
    entries: Vec<SnapshotEntry>,
}

/// 快照放在 git 目录下：跟着仓库走、不污染工作区，也不进版本库。
const SNAPSHOT_FILE: &str = "git-tidy/conflict-snapshots.json";

fn snapshot_path(repo: &Path) -> Result<std::path::PathBuf, GitError> {
    let out = process::run(Some(repo), &["rev-parse", "--absolute-git-dir"])?.expect_success()?;
    Ok(Path::new(out.trim()).join(SNAPSHOT_FILE))
}

fn read_snapshots(repo: &Path) -> BTreeMap<String, ConflictSnapshot> {
    snapshot_path(repo)
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_snapshots(repo: &Path, map: &BTreeMap<String, ConflictSnapshot>) -> Result<(), GitError> {
    let path = snapshot_path(repo)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(GitError::internal)?;
    }
    let body = serde_json::to_string(map).map_err(GitError::internal)?;
    std::fs::write(&path, body).map_err(GitError::internal)
}

/// 操作收尾或中止后清掉全部快照：它们只对当次中断有效，
/// 留着会在下一次合并里被当成可撤销的记录误用。
pub fn clear_snapshots(repo: &Path) {
    if let Ok(path) = snapshot_path(repo) {
        let _ = std::fs::remove_file(path);
    }
}

/// 在 `git add` 之前记下这个路径的未合并条目。快照只是撤销用的辅助信息，
/// 写不进去不该挡住解决本身，所以这里不返回错误。
fn remember_unmerged(repo: &Path, path: &str) {
    let Ok(out) = process::run(Some(repo), &["ls-files", "-u", "-z", "--", path]) else {
        return;
    };
    if !out.success {
        return;
    }
    let Ok(entries) = parse_unmerged(&out.stdout) else {
        return;
    };
    if entries.is_empty() {
        return;
    }
    let snapshot = ConflictSnapshot {
        entries: entries
            .into_iter()
            .map(|entry| SnapshotEntry {
                mode: entry.mode,
                oid: entry.oid,
                stage: entry.stage,
            })
            .collect(),
    };
    let mut map = read_snapshots(repo);
    map.insert(path.to_string(), snapshot);
    let _ = write_snapshots(repo, &map);
}

/// 把一个已经解决（`git add` 过）的文件退回未解决状态：写回索引里的 stage 条目，
/// 再按三方内容重建工作区里的冲突草稿。
///
/// 只在中断态还在时可用——操作收尾后再把文件拉回未合并，仓库会停在一个 git 自己不认的状态。
/// 双改名（一张卡片三个路径）解决前没留快照，这里会明确拒绝而不是恢复一半。
pub fn undo_resolved(repo: &Path, path: &str) -> Result<(), GitError> {
    absolute(repo, path)?;
    let mut map = read_snapshots(repo);
    let Some(snapshot) = map.get(path).cloned() else {
        return Err(GitError::NotClean {
            detail: format!("{path} 没有可撤销的解决记录（可能已经撤销，或是在别处解决的）"),
        });
    };
    if super::refs::interrupt(repo)?.kind == Interrupt::None {
        return Err(GitError::NotClean {
            detail: "当前没有进行中的合并 / 变基操作，不能再把文件退回未解决状态".into(),
        });
    }
    let current =
        process::run(Some(repo), &["ls-files", "-u", "-z", "--", path])?.expect_success()?;
    if !parse_unmerged(&current)?.is_empty() {
        return Err(GitError::NotClean {
            detail: format!("{path} 目前已经是未解决状态，不需要恢复"),
        });
    }

    let zero = "0".repeat(40);
    let mut input = format!("0 {zero}\t{path}\n");
    for entry in &snapshot.entries {
        input.push_str(&format!(
            "{} {} {}\t{path}\n",
            entry.mode, entry.oid, entry.stage
        ));
    }
    process::run_bytes(
        Some(repo),
        &["update-index", "--index-info"],
        input.as_bytes(),
    )?
    .expect_success()?;
    // 子模块是 gitlink（工作区里是目录），没有可重写的冲突草稿
    let gitlink = snapshot
        .entries
        .iter()
        .any(|entry| entry.mode == SUBMODULE_MODE);
    if !gitlink {
        process::run(Some(repo), &["checkout", "-m", "--", path])?.expect_success()?;
    }
    map.remove(path);
    let _ = write_snapshots(repo, &map);
    Ok(())
}

/// 还原冲突解决：按索引里的三个 stage 重写工作区草稿与冲突态（`git checkout -m -- path`）。
pub fn reset_conflict(repo: &Path, path: &str) -> Result<(), GitError> {
    absolute(repo, path)?;
    process::run(Some(repo), &["checkout", "-m", "--", path])?.expect_success()?;
    Ok(())
}

/// 读某一方的全文。缺 stage 或二进制都拒绝：只有 `three_way` 的文本冲突才谈得上逐块合并。
fn stage_text(repo: &Path, path: &str, stage: u8) -> Result<String, GitError> {
    let spec = format!(":{stage}:{path}");
    let probe = process::run(Some(repo), &["cat-file", "-e", &spec])?;
    if !probe.success {
        return Err(GitError::NotClean {
            detail: format!("{path} 缺少第 {stage} 版，不能逐块合并"),
        });
    }
    let bytes =
        process::run_bytes(Some(repo), &["cat-file", "blob", &spec], &[])?.expect_success()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(GitError::NotClean {
            detail: format!("{path} 的某一方是二进制，只能整份选一边"),
        });
    }
    // 不做 lossy 解码：拼好的结果会按 UTF-8 写回，替换字符会把原文件写坏
    String::from_utf8(bytes).map_err(|_| GitError::NotClean {
        detail: format!("{path} 的某一方不是 UTF-8 文本，只能整份选一边"),
    })
}

/// 一侧相对基准的改动区间。`b_*` 是基准行号，`s_*` 是这一侧的行号，均为 0 基半开。
#[derive(Clone, Copy, Debug)]
struct Change {
    b_start: usize,
    b_end: usize,
    s_start: usize,
    s_end: usize,
}

/// 按行切并保留行尾换行，保证 `concat()` 能逐字拼回原文。
fn split_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// 不忽略空白的默认三分合并；只给单测用（生产路径都显式传 `ignore_whitespace`）。
#[cfg(test)]
fn merge_blocks(base: &str, ours: &str, theirs: &str) -> Result<Vec<MergeBlock>, GitError> {
    merge_blocks_with(base, ours, theirs, false)
}

fn merge_blocks_with(
    base: &str,
    ours: &str,
    theirs: &str,
    ignore_whitespace: bool,
) -> Result<Vec<MergeBlock>, GitError> {
    let base_lines = split_lines(base);
    let ours_lines = split_lines(ours);
    let theirs_lines = split_lines(theirs);

    let a = diff_changes(base, ours, ignore_whitespace)?;
    let t = diff_changes(base, theirs, ignore_whitespace)?;

    let mut out: Vec<MergeBlock> = Vec::new();
    let (mut ia, mut it) = (0usize, 0usize);
    let (mut b_pos, mut o_pos, mut t_pos) = (0usize, 0usize, 0usize);

    while ia < a.len() || it < t.len() {
        let next_a = a.get(ia).map(|change| change.b_start);
        let next_t = t.get(it).map(|change| change.b_start);
        let next = match (next_a, next_t) {
            (Some(x), Some(y)) => x.min(y),
            (Some(x), None) => x,
            (None, Some(y)) => y,
            (None, None) => break,
        };

        if b_pos < next {
            let span = next - b_pos;
            out.push(MergeBlock {
                id: out.len(),
                kind: BlockKind::Unchanged,
                ours: ours_lines[o_pos..o_pos + span].concat(),
                theirs: theirs_lines[t_pos..t_pos + span].concat(),
                ours_start: o_pos,
                ours_end: o_pos + span,
                theirs_start: t_pos,
                theirs_end: t_pos + span,
                base_start: b_pos,
                base_end: next,
            });
            o_pos += span;
            t_pos += span;
        }

        // 归簇：先吃掉起点正好在 next 的改动（两边可能都有），再吸收落在簇内的改动
        let start = next;
        let mut end = next;
        let mut a_cluster: Vec<Change> = Vec::new();
        let mut t_cluster: Vec<Change> = Vec::new();
        while ia < a.len() && a[ia].b_start == start {
            let change = a[ia];
            ia += 1;
            end = end.max(change.b_end);
            a_cluster.push(change);
        }
        while it < t.len() && t[it].b_start == start {
            let change = t[it];
            it += 1;
            end = end.max(change.b_end);
            t_cluster.push(change);
        }
        loop {
            let mut grew = false;
            while ia < a.len() && overlaps(&a[ia], start, end) {
                let change = a[ia];
                ia += 1;
                end = end.max(change.b_end);
                a_cluster.push(change);
                grew = true;
            }
            while it < t.len() && overlaps(&t[it], start, end) {
                let change = t[it];
                it += 1;
                end = end.max(change.b_end);
                t_cluster.push(change);
                grew = true;
            }
            if !grew {
                break;
            }
        }

        let (ours_text, ours_count) =
            apply_changes(&base_lines, &ours_lines, start, end, &a_cluster);
        let (theirs_text, theirs_count) =
            apply_changes(&base_lines, &theirs_lines, start, end, &t_cluster);

        let kind = if a_cluster.is_empty() && !t_cluster.is_empty() {
            BlockKind::Theirs
        } else if !a_cluster.is_empty() && t_cluster.is_empty() {
            BlockKind::Ours
        } else if ours_text == theirs_text {
            BlockKind::Both
        } else {
            BlockKind::Conflict
        };

        if kind == BlockKind::Conflict {
            // 冲突块再按行细分：两边相同的行拆成 Unchanged 块，只留真正不同的行当冲突块
            push_refined_conflict(
                &mut out,
                &ours_lines,
                &theirs_lines,
                start,
                end,
                o_pos,
                t_pos,
                ours_count,
                theirs_count,
                &a_cluster,
                ignore_whitespace,
            )?;
        } else {
            out.push(MergeBlock {
                id: out.len(),
                kind,
                ours: ours_text,
                theirs: theirs_text,
                ours_start: o_pos,
                ours_end: o_pos + ours_count,
                theirs_start: t_pos,
                theirs_end: t_pos + theirs_count,
                base_start: start,
                base_end: end,
            });
        }
        b_pos = end;
        o_pos += ours_count;
        t_pos += theirs_count;
    }

    // 尾巴：任何一侧还剩下没走完的行都归到最后一个块里
    if b_pos < base_lines.len() || o_pos < ours_lines.len() || t_pos < theirs_lines.len() {
        let ours_rest = ours_lines[o_pos..].concat();
        let theirs_rest = theirs_lines[t_pos..].concat();
        // 理论上一侧没改动时两边尾巴应当一样；不一样说明 diff 切得比预期碎，按冲突处理更安全
        let kind = if ours_rest == theirs_rest {
            BlockKind::Unchanged
        } else {
            BlockKind::Conflict
        };
        out.push(MergeBlock {
            id: out.len(),
            kind,
            ours: ours_rest,
            theirs: theirs_rest,
            ours_start: o_pos,
            ours_end: ours_lines.len(),
            theirs_start: t_pos,
            theirs_end: theirs_lines.len(),
            base_start: b_pos,
            base_end: base_lines.len(),
        });
    }

    Ok(out)
}

/// 冲突块再按行细化：在冲突区间里对比 ours / theirs，把两边相同的行拆成 Unchanged 小块，
/// 只把真正不同的行留成 Conflict 小块，取舍粒度因此从「整段」变成「连续不同行」。
///
/// 基准区间：两边共享的行如果对应基准里的原行，就落到那一行；两边同样插入的新行基准里没有，
/// 给零宽区间；冲突小块拿前后共同小块之间剩余的基准行，保证整个簇的基准行不重不漏。
#[allow(clippy::too_many_arguments)]
fn push_refined_conflict(
    out: &mut Vec<MergeBlock>,
    ours_lines: &[&str],
    theirs_lines: &[&str],
    base_start: usize,
    base_end: usize,
    o_pos: usize,
    t_pos: usize,
    ours_count: usize,
    theirs_count: usize,
    a_cluster: &[Change],
    ignore_whitespace: bool,
) -> Result<(), GitError> {
    let o_slice = &ours_lines[o_pos..o_pos + ours_count];
    let t_slice = &theirs_lines[t_pos..t_pos + theirs_count];
    let ours_text = o_slice.concat();
    let theirs_text = t_slice.concat();
    let hunks = diff_changes(&ours_text, &theirs_text, ignore_whitespace)?;

    if hunks.is_empty() {
        // 忽略空白后两边其实一样：不再算冲突，整块按「两边同样内容」处理
        out.push(MergeBlock {
            id: out.len(),
            kind: BlockKind::Both,
            ours: ours_text,
            theirs: theirs_text,
            ours_start: o_pos,
            ours_end: o_pos + ours_count,
            theirs_start: t_pos,
            theirs_end: t_pos + theirs_count,
            base_start,
            base_end,
        });
        return Ok(());
    }

    struct Piece {
        kind: BlockKind,
        ours_from: usize,
        ours_to: usize,
        theirs_from: usize,
        theirs_to: usize,
        /// 按基准映射算出来的原始锚点（只对共同小块有意义）
        raw_base: (usize, usize),
        base: (usize, usize),
    }

    let mut pieces: Vec<Piece> = Vec::new();
    let (mut co, mut ct) = (0usize, 0usize);
    for hunk in &hunks {
        let common = hunk
            .b_start
            .saturating_sub(co)
            .min(hunk.s_start.saturating_sub(ct));
        if common > 0 {
            pieces.push(Piece {
                kind: BlockKind::Unchanged,
                ours_from: co,
                ours_to: co + common,
                theirs_from: ct,
                theirs_to: ct + common,
                raw_base: (0, 0),
                base: (0, 0),
            });
        }
        pieces.push(Piece {
            kind: BlockKind::Conflict,
            ours_from: hunk.b_start,
            ours_to: hunk.b_end,
            theirs_from: hunk.s_start,
            theirs_to: hunk.s_end,
            raw_base: (0, 0),
            base: (0, 0),
        });
        co = co.max(hunk.b_end);
        ct = ct.max(hunk.s_end);
    }
    // 尾巴：diff 保证两边剩余行数一致；真不一致时整段按冲突处理，免得正文丢失
    let o_rest = ours_count.saturating_sub(co);
    let t_rest = theirs_count.saturating_sub(ct);
    if o_rest > 0 || t_rest > 0 {
        if o_rest == t_rest {
            pieces.push(Piece {
                kind: BlockKind::Unchanged,
                ours_from: co,
                ours_to: ours_count,
                theirs_from: ct,
                theirs_to: theirs_count,
                raw_base: (0, 0),
                base: (0, 0),
            });
        } else {
            pieces.push(Piece {
                kind: BlockKind::Conflict,
                ours_from: co,
                ours_to: ours_count,
                theirs_from: ct,
                theirs_to: theirs_count,
                raw_base: (0, 0),
                base: (0, 0),
            });
        }
    }

    // 这一侧每一行在基准里的位置
    let ours_map = side_base_map(a_cluster, o_pos, o_pos + ours_count, base_start);
    for piece in &mut pieces {
        if piece.kind == BlockKind::Unchanged {
            piece.raw_base =
                common_base_range(&ours_map, piece.ours_from, piece.ours_to, base_start);
        }
    }

    // 把基准区间从左到右分下去：共同小块用映射锚点，冲突小块吃掉到下一个共同小块之前的剩余
    let mut cursor = base_start;
    for i in 0..pieces.len() {
        if pieces[i].kind == BlockKind::Unchanged {
            let (raw_s, raw_e) = pieces[i].raw_base;
            let s = raw_s.clamp(cursor, base_end);
            let e = raw_e.clamp(s, base_end);
            pieces[i].base = (s, e);
            cursor = e;
        } else {
            let next_raw = (i + 1..pieces.len())
                .find(|&j| pieces[j].kind == BlockKind::Unchanged)
                .map(|j| pieces[j].raw_base.0)
                .unwrap_or(base_end);
            let s = cursor;
            let e = next_raw.clamp(s, base_end);
            pieces[i].base = (s, e);
            cursor = e;
        }
    }

    for piece in pieces {
        out.push(MergeBlock {
            id: out.len(),
            kind: piece.kind,
            ours: o_slice[piece.ours_from..piece.ours_to].concat(),
            theirs: t_slice[piece.theirs_from..piece.theirs_to].concat(),
            ours_start: o_pos + piece.ours_from,
            ours_end: o_pos + piece.ours_to,
            theirs_start: t_pos + piece.theirs_from,
            theirs_end: t_pos + piece.theirs_to,
            base_start: piece.base.0,
            base_end: piece.base.1,
        });
    }
    Ok(())
}

/// 某一侧在簇里每一行对应基准的位置
#[derive(Clone, Copy, Debug)]
enum BaseAnchor {
    /// 对应基准里真实的一行
    Line(usize),
    /// 这一侧插入的新行：落在基准第 b 行之前，基准里没有对应行
    Gap(usize),
}

impl BaseAnchor {
    fn pos(self) -> usize {
        match self {
            BaseAnchor::Line(line) | BaseAnchor::Gap(line) => line,
        }
    }
}

/// 把这一侧在 `[side_start, side_end)` 的每一行映射到基准位置。
///
/// 改动区间之间没动过的行与基准一一对应；改动区间里新增的行记为 `Gap(改动起点)`。
fn side_base_map(
    changes: &[Change],
    side_start: usize,
    side_end: usize,
    base_start: usize,
) -> Vec<BaseAnchor> {
    let mut map = Vec::with_capacity(side_end.saturating_sub(side_start));
    let mut b_cur = base_start;
    let mut s_cur = side_start;
    for change in changes {
        while s_cur < change.s_start && s_cur < side_end {
            map.push(BaseAnchor::Line(b_cur));
            s_cur += 1;
            b_cur += 1;
        }
        let inserted_end = change.s_end.min(side_end).max(s_cur);
        while s_cur < inserted_end {
            map.push(BaseAnchor::Gap(change.b_start));
            s_cur += 1;
        }
        b_cur = b_cur.max(change.b_end);
        s_cur = s_cur.max(change.s_end.min(side_end));
    }
    while s_cur < side_end {
        map.push(BaseAnchor::Line(b_cur));
        s_cur += 1;
        b_cur += 1;
    }
    map
}

/// 共同小块（本地行区间 `[from, to)`）对应的基准区间
fn common_base_range(
    map: &[BaseAnchor],
    from: usize,
    to: usize,
    fallback: usize,
) -> (usize, usize) {
    let end_idx = to.min(map.len());
    if from >= end_idx {
        let pos = map
            .get(from.min(map.len().saturating_sub(1)))
            .map(|anchor| anchor.pos())
            .unwrap_or(fallback);
        return (pos, pos);
    }
    let start = map[from].pos();
    let end = match map[end_idx - 1] {
        BaseAnchor::Line(line) => line + 1,
        BaseAnchor::Gap(line) => line,
    };
    (start, end.max(start))
}

/// 这个改动是否落在簇 `[start, end)` 里（重叠，或纯插入点落在簇内/簇本身也是插入）。
fn overlaps(change: &Change, start: usize, end: usize) -> bool {
    if change.b_start == change.b_end {
        if start == end {
            change.b_start == start
        } else {
            change.b_start > start && change.b_start < end
        }
    } else if start == end {
        change.b_start <= start && start < change.b_end
    } else {
        change.b_start < end && change.b_end > start
    }
}

/// 把这一侧的改动套到基准的 `[start, end)` 上，返回拼出的正文与它占这一侧多少行。
fn apply_changes(
    base_lines: &[&str],
    side_lines: &[&str],
    start: usize,
    end: usize,
    changes: &[Change],
) -> (String, usize) {
    let mut text = String::new();
    let mut cursor = start;
    for change in changes {
        if change.b_start > cursor {
            text.push_str(&base_lines[cursor..change.b_start].concat());
        }
        text.push_str(&side_lines[change.s_start..change.s_end].concat());
        cursor = change.b_end;
    }
    if cursor < end {
        text.push_str(&base_lines[cursor..end].concat());
    }
    let removed: usize = changes.iter().map(|c| c.b_end - c.b_start).sum();
    let added: usize = changes.iter().map(|c| c.s_end - c.s_start).sum();
    (text, (end - start - removed) + added)
}

/// 跑一次 `git diff --no-index -U0` 求基准到这一侧的改动区间。
fn diff_changes(base: &str, side: &str, ignore_whitespace: bool) -> Result<Vec<Change>, GitError> {
    if base == side {
        return Ok(Vec::new());
    }
    let dir = tempfile::tempdir()
        .map_err(|err| GitError::Internal(format!("无法创建临时目录：{err}")))?;
    let base_file = dir.path().join("base");
    let side_file = dir.path().join("side");
    std::fs::write(&base_file, base)
        .map_err(|err| GitError::Internal(format!("无法写临时文件：{err}")))?;
    std::fs::write(&side_file, side)
        .map_err(|err| GitError::Internal(format!("无法写临时文件：{err}")))?;
    let base_arg = base_file.to_string_lossy().into_owned();
    let side_arg = side_file.to_string_lossy().into_owned();
    let mut args: Vec<&str> = vec![
        "diff",
        "--no-index",
        "--unified=0",
        "--no-color",
        "--no-ext-diff",
        "--text",
    ];
    if ignore_whitespace {
        // -w：忽略行内全部空白差异，只改缩进/空格时不再产生 hunk
        args.push("--ignore-all-space");
    }
    args.push("--");
    args.push(&base_arg);
    args.push(&side_arg);
    let out = process::run(Some(dir.path()), &args)?;
    // 有差异时退出码是 1 且 stdout 有内容；只有 stdout 也为空才是真的失败
    if !out.success && out.stdout.is_empty() {
        return Err(GitError::GitFailed { stderr: out.stderr });
    }
    Ok(parse_hunks(&out.stdout))
}

/// 只取 `@@ -a,b +c,d @@` 头，正文行一概不看（中文路径 / 非 UTF-8 内容都不影响）。
fn parse_hunks(raw: &str) -> Vec<Change> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let Some(rest) = line.strip_prefix("@@ ") else {
            continue;
        };
        let Some(end) = rest.find(" @@") else {
            continue;
        };
        let mut fields = rest[..end].split_whitespace();
        let (Some(old), Some(new)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Some((old_start, old_count)) = parse_range(old.strip_prefix('-')) else {
            continue;
        };
        let Some((new_start, new_count)) = parse_range(new.strip_prefix('+')) else {
            continue;
        };
        let (b_start, b_end) = hunk_range(old_start, old_count);
        let (s_start, s_end) = hunk_range(new_start, new_count);
        out.push(Change {
            b_start,
            b_end,
            s_start,
            s_end,
        });
    }
    out
}

/// `a,b` / `a`（省略计数时是 1）
fn parse_range(field: Option<&str>) -> Option<(usize, usize)> {
    let field = field?;
    match field.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((field.parse().ok()?, 1)),
    }
}

/// unified diff 头里 count 为 0 时 start 是"前一行"（从 1 数，可为 0），不是行号本身
fn hunk_range(start: usize, count: usize) -> (usize, usize) {
    if count == 0 {
        (start, start)
    } else {
        (start - 1, start - 1 + count)
    }
}

// ---------------------------------------------------------------- 解析

/// `git ls-files -u -z` 的记录：`<mode> SP <oid> SP <stage> TAB <path>`，一条一个 NUL。
///
/// 路径那一段按第一个 TAB 原样取：git 的路径里允许有空格和换行，用空白切会把它切碎。
fn parse_unmerged(raw: &str) -> Result<Vec<StageEntry>, GitError> {
    let mut entries = Vec::new();
    for record in raw.split('\0').filter(|record| !record.is_empty()) {
        let Some((head, path)) = record.split_once('\t') else {
            return Err(GitError::ParseFailure {
                snippet: process::snippet(record),
            });
        };
        let fields: Vec<&str> = head.split_whitespace().collect();
        if fields.len() != 3 || path.is_empty() {
            return Err(GitError::ParseFailure {
                snippet: process::snippet(record),
            });
        }
        let stage = fields[2]
            .parse::<u8>()
            .map_err(|_| GitError::ParseFailure {
                snippet: process::snippet(record),
            })?;
        entries.push(StageEntry {
            path: path.to_string(),
            mode: fields[0].to_string(),
            oid: fields[1].to_string(),
            stage,
        });
    }
    Ok(entries)
}

/// 按路径把 stage 归组。一个路径只会有一次；双改名是两条不同 path 的记录，
/// 各自成组，再由 `other_path_of` 把它们配成一对。
fn group_by_path(entries: Vec<StageEntry>) -> Vec<(String, Vec<StageEntry>)> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<StageEntry>> =
        std::collections::HashMap::new();
    for entry in entries {
        let bucket = groups.entry(entry.path.clone()).or_insert_with(|| {
            order.push(entry.path.clone());
            Vec::new()
        });
        bucket.push(entry);
    }
    order
        .into_iter()
        .filter_map(|path| groups.get(&path).map(|group| (path, group.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::refs;

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(out.success, "git {args:?} 失败：{}", out.stderr);
        out.stdout.trim_end().to_string()
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main", "."]);
        git_in(dir.path(), &["config", "user.name", "测试者"]);
        git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        git_in(dir.path(), &["config", "core.autocrlf", "false"]);
        dir
    }

    fn commit(dir: &Path, message: &str) {
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "-q", "-m", message]);
    }

    /// 只提交当前索引，不 `add -A`。
    ///
    /// 子模块用例里外层仓库的 `child/` 是个真目录，`add -A` 会把它当普通文件收进去，
    /// 那个冲突就把测试自己的脚手架给盖住了。外层只改索引里的 gitlink，不能 `add -A`。
    fn commit_index(dir: &Path, message: &str) {
        git_in(dir, &["commit", "-q", "-m", message]);
    }

    /// 跑一条**预期会失败**的 git 命令（造冲突的那些）。退出码非 0 才是对的：
    /// 合并成功了就说明这个用例根本没造出冲突，得当场报错而不是继续断言。
    fn git_conflicting(dir: &Path, args: &[&str]) {
        let out = process::run(Some(dir), args).expect("spawn git");
        assert!(!out.success, "git {args:?} 居然成功了，没造出冲突");
    }

    fn write(dir: &Path, name: &str, content: &str) {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, content).expect("write");
    }

    /// 造一个内容冲突：基线之后两条分支各改同一段。
    /// main 是 HEAD，所以它的内容是 ours，`side` 的内容是 theirs。
    fn content_conflict() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = repo();
        let path = dir.path().to_path_buf();
        write(&path, "a.txt", "第一行\n第二行\n第三行\n");
        commit(&path, "feat: 基线");

        git_in(&path, &["checkout", "-q", "-b", "side"]);
        write(&path, "a.txt", "第一行\n并入\n第三行\n");
        commit(&path, "feat: 并入方");

        git_in(&path, &["checkout", "-q", "main"]);
        write(&path, "a.txt", "第一行\n主线\n第三行\n");
        commit(&path, "feat: 主线");

        git_conflicting(&path, &["merge", "side"]);
        (dir, path)
    }

    #[test]
    fn a_content_conflict_carries_three_sides() {
        let (_dir, path) = content_conflict();

        let cards = list(&path).expect("读冲突列表");
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(card.path, "a.txt");
        assert_eq!(card.status, "UU");
        assert_eq!(card.kind, ConflictKind::Content);
        assert!(card.kind.three_way(), "内容冲突要能逐块合并");

        let sides = &card.sides;
        assert_eq!(
            sides.base.as_ref().unwrap().text.as_deref(),
            Some("第一行\n第二行\n第三行\n")
        );
        assert_eq!(
            sides.ours.as_ref().unwrap().text.as_deref(),
            Some("第一行\n主线\n第三行\n"),
            "ours 是 HEAD，也就是 main"
        );
        assert_eq!(
            sides.theirs.as_ref().unwrap().text.as_deref(),
            Some("第一行\n并入\n第三行\n"),
            "theirs 是被合进来的 side"
        );
        assert!(!sides.binary);

        // 三方视图必须来自 stage，不能是工作区那份带标记的草稿
        let draft = card.worktree_text.as_deref().expect("有草稿");
        assert!(draft.contains("<<<<<<<"), "工作区里留的应该是带标记的版本");
        assert!(!sides
            .ours
            .as_ref()
            .unwrap()
            .text
            .as_deref()
            .unwrap()
            .contains("<<<<<<<"));
    }

    #[test]
    fn taking_one_side_marks_the_file_resolved() {
        let (_dir, path) = content_conflict();

        resolve(&path, "a.txt", Resolution::Theirs).expect("取对方");

        assert!(
            list(&path).expect("列表").is_empty(),
            "解决之后索引里不该再有 stage"
        );
        assert_eq!(
            std::fs::read_to_string(path.join("a.txt")).expect("读回"),
            "第一行\n并入\n第三行\n",
            "工作区要落成 stage 3 的原样内容，不能还带着标记"
        );
        // 与手搓 git 等价：索引里正好一条已暂存的修改
        let staged = git_in(&path, &["diff", "--cached", "--name-only"]);
        assert_eq!(staged, "a.txt");
    }

    #[test]
    fn a_hand_edited_result_is_written_back_verbatim() {
        let (_dir, path) = content_conflict();

        resolve(
            &path,
            "a.txt",
            Resolution::Text("第一行\n拼好的\n第三行\n".into()),
        )
        .expect("手改结果");

        assert!(list(&path).expect("列表").is_empty());
        assert_eq!(
            std::fs::read_to_string(path.join("a.txt")).expect("读回"),
            "第一行\n拼好的\n第三行\n",
            "写回的就是用户看到的那份，不做二次加工"
        );
    }

    #[test]
    fn a_modify_delete_conflict_only_offers_the_two_sides() {
        // side 删了它、main 改了它，合进来时是"对方删了这个文件"
        let dir = repo();
        let path = dir.path().to_path_buf();
        write(&path, "gone.txt", "内容\n");
        commit(&path, "feat: 基线");

        git_in(&path, &["checkout", "-q", "-b", "side"]);
        std::fs::remove_file(path.join("gone.txt")).expect("删");
        commit(&path, "feat: 我方删了");

        git_in(&path, &["checkout", "-q", "main"]);
        write(&path, "gone.txt", "对方改的内容\n");
        commit(&path, "feat: 对方改了");

        git_conflicting(&path, &["merge", "side"]);

        let card = &list(&path).expect("列表")[0];
        assert_eq!(card.kind, ConflictKind::ModifyDelete);
        assert!(card.kind.pick_side_only(), "改删只能选一边");
        assert!(!card.kind.three_way(), "没有祖先可当基准，不能逐块合并");
        assert!(
            card.sides.base.is_some(),
            "改删仍然有共同祖先，三方里只剩两方"
        );
        assert!(card.sides.theirs.is_none(), "对方删了这个文件，没有第三版");
        assert!(
            card.sides.ours.is_some(),
            "主线改过它，我方那一份还在，取我方是正当的解法"
        );

        accept_deletion(&path, "gone.txt").expect("接受删除");
        assert!(list(&path).expect("列表").is_empty());
        assert!(
            !path.join("gone.txt").exists(),
            "接受删除要把工作区里的它也删掉"
        );
    }

    #[test]
    fn a_delete_modify_conflict_can_be_resolved_by_taking_their_side() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        write(&path, "gone.txt", "内容\n");
        commit(&path, "feat: 基线");

        git_in(&path, &["checkout", "-q", "-b", "side"]);
        write(&path, "gone.txt", "对方改的内容\n");
        commit(&path, "feat: 对方改了");

        git_in(&path, &["checkout", "-q", "main"]);
        std::fs::remove_file(path.join("gone.txt")).expect("删");
        commit(&path, "feat: 我方删了");

        git_conflicting(&path, &["merge", "side"]);

        let card = &list(&path).expect("列表")[0];
        assert_eq!(card.kind, ConflictKind::DeleteModify);

        resolve(&path, "gone.txt", Resolution::Theirs).expect("取对方");
        assert!(list(&path).expect("列表").is_empty());
        assert!(path.join("gone.txt").exists(), "取对方要把文件写回来");
    }

    #[test]
    fn a_binary_conflict_only_offers_a_side() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("a.bin"), [0u8, 1, 2]).expect("write");
        commit(&path, "feat: 基线");

        git_in(&path, &["checkout", "-q", "-b", "side"]);
        std::fs::write(path.join("a.bin"), [0u8, 9, 9, 9]).expect("write");
        commit(&path, "feat: 并入方");

        git_in(&path, &["checkout", "-q", "main"]);
        std::fs::write(path.join("a.bin"), [0u8, 8, 8, 8, 8]).expect("write");
        commit(&path, "feat: 主线");

        git_conflicting(&path, &["merge", "side"]);

        let card = &list(&path).expect("列表")[0];
        assert_eq!(card.kind, ConflictKind::Binary);
        assert!(card.sides.binary);
        assert!(
            card.sides.ours.as_ref().unwrap().text.is_none(),
            "二进制不给正文"
        );
        assert!(card.worktree_text.is_none(), "二进制草稿也不给");

        // 取一边必须按字节原样落盘：走一次 UTF-8 往返就把文件写坏了。theirs 是 side 那份
        resolve(&path, "a.bin", Resolution::Theirs).expect("取对方");
        assert_eq!(
            std::fs::read(path.join("a.bin")).expect("读回"),
            vec![0u8, 9, 9, 9]
        );
    }

    #[test]
    fn a_submodule_conflict_is_its_own_kind_with_no_text() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        let child = path.join("child");
        std::fs::create_dir_all(&child).expect("mkdir");
        git_in(&child, &["init", "-q", "-b", "main", "."]);
        git_in(&child, &["config", "user.name", "测试者"]);
        git_in(&child, &["config", "user.email", "t@example.com"]);
        write(&child, "b.txt", "2\n");
        commit(&child, "feat: 子仓库基线");
        let child_base = git_in(&child, &["rev-parse", "HEAD"]);
        git_in(
            &path,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &child_base,
                "sub",
            ],
        );
        commit_index(&path, "feat: 加子模块");

        // 外层仓库：main 上立基线，分出 side 推一版 gitlink，回到 main 再推一版。
        // 两次 update-index 都要 --add：mode 相同但 oid 变了，git 也不认作已存在的条目
        git_in(&path, &["checkout", "-q", "-b", "side"]);
        git_in(&child, &["checkout", "-q", "-b", "side"]);
        write(&child, "b.txt", "并入\n");
        commit(&child, "feat: 并入方推了");
        git_in(
            &path,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &git_in(&child, &["rev-parse", "HEAD"]),
                "sub",
            ],
        );
        commit_index(&path, "feat: 并入方推了");

        git_in(&child, &["checkout", "-q", "main"]);
        write(&child, "b.txt", "主线\n");
        commit(&child, "feat: 主线推了");
        git_in(&path, &["checkout", "-q", "main"]);
        git_in(
            &path,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &git_in(&child, &["rev-parse", "HEAD"]),
                "sub",
            ],
        );
        commit_index(&path, "feat: 主线推了");
        git_conflicting(&path, &["merge", "side"]);

        let cards = list(&path).expect("读冲突列表");
        assert_eq!(cards.len(), 1, "只该有子模块这一个冲突：{cards:?}");
        let card = &cards[0];
        assert_eq!(card.path, "sub");
        assert_eq!(card.kind, ConflictKind::Submodule);
        assert!(
            card.sides.ours.as_ref().unwrap().text.is_none(),
            "子模块指针没有正文"
        );
        assert!(card.sides.theirs.as_ref().unwrap().text.is_none());
        assert!(card.kind.pick_side_only());

        // 选一边就是选一个 gitlink 提交号，不需要正文
        resolve(&path, "sub", Resolution::Theirs).expect("取对方");
        assert!(list(&path).expect("列表").is_empty());
    }

    #[test]
    fn the_merger_flags_agree_with_the_kind_they_come_from() {
        // 这两个标志是给界面的：它靠它们决定开不开逐块合并。自己从 `sides` 反推会在
        // 改删、子模块这类三栏不全的情形下猜错，然后开出一个拼不出正确结果的合并区。
        // 所以标志与 `kind` 的关系在这里钉住，不靠调用方自觉。
        for kind in [
            ConflictKind::Content,
            ConflictKind::ModifyDelete,
            ConflictKind::DeleteModify,
            ConflictKind::BothAdded,
            ConflictKind::RenameRename,
            ConflictKind::Binary,
            ConflictKind::Submodule,
        ] {
            assert!(
                kind.three_way() != kind.pick_side_only(),
                "{kind:?}: 两个标志必须互为反面"
            );
            assert!(!kind.label().is_empty(), "{kind:?}: 每一种都要有中文说法");
        }
        // 只有内容冲突才谈得上逐块合并，这是 §7.13 降级穷举的核心一条
        assert!(ConflictKind::Content.three_way());
        for kind in [
            ConflictKind::ModifyDelete,
            ConflictKind::DeleteModify,
            ConflictKind::BothAdded,
            ConflictKind::RenameRename,
            ConflictKind::Binary,
            ConflictKind::Submodule,
        ] {
            assert!(kind.pick_side_only(), "{kind:?} 只能选一边");
        }
    }

    #[test]
    fn an_untouched_repository_has_no_conflicts() {
        let dir = repo();
        write(dir.path(), "a.txt", "1\n");
        commit(dir.path(), "feat: 基线");

        assert!(list(dir.path()).expect("列表").is_empty());
        assert!(ensure_all_resolved(dir.path()).is_ok());
    }

    #[test]
    fn unresolved_files_block_the_continuation() {
        let (_dir, path) = content_conflict();

        let kind = refs::interrupt(&path).expect("中断态").kind;
        assert_eq!(kind, Interrupt::Merge);

        let err = continue_operation(&path, kind, None).expect_err("没解决完不许续跑");
        assert!(matches!(err, GitError::NotClean { .. }), "{err:?}");
        assert_eq!(
            refs::interrupt(&path).expect("中断态").kind,
            Interrupt::Merge,
            "失败的续跑不能把中断态吃掉"
        );
    }

    #[test]
    fn resolving_everything_lets_the_merge_finish() {
        let (_dir, path) = content_conflict();
        let before = git_in(&path, &["rev-parse", "HEAD"]);

        resolve(&path, "a.txt", Resolution::Ours).expect("取我方");
        continue_operation(&path, Interrupt::Merge, None).expect("续跑");

        assert_eq!(
            refs::interrupt(&path).expect("中断态").kind,
            Interrupt::None,
            "merge 应该收尾了"
        );
        let parents = git_in(&path, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "结果要是一个两父的合并提交：{parents}"
        );
        assert_ne!(git_in(&path, &["rev-parse", "HEAD"]), before);
        assert_eq!(
            std::fs::read_to_string(path.join("a.txt")).expect("读回"),
            "第一行\n主线\n第三行\n",
            "续跑之后工作区要停在合并结果上"
        );
    }

    #[test]
    fn a_continuation_never_opens_an_editor() {
        // `core.editor=true` 与 GIT_EDITOR 一起注入，merge 的续跑不该等着人来敲键
        let (_dir, path) = content_conflict();
        std::fs::write(path.join(".git").join("MERGE_MSG"), "feat: 合起来\n")
            .expect("写 MERGE_MSG");

        resolve(&path, "a.txt", Resolution::Ours).expect("取我方");
        // 不给超时：编辑器真弹出来的话这个用例会挂住，而不是安静地失败
        continue_operation(&path, Interrupt::Merge, None).expect("续跑");
        assert!(git_in(&path, &["log", "-1", "--pretty=%s"]).contains("合起来"));
    }

    #[test]
    fn a_cherry_pick_continuation_keeps_its_own_command() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        write(&path, "a.txt", "第一行\n第二行\n");
        commit(&path, "feat: 基线");
        git_in(&path, &["checkout", "-q", "-b", "side"]);
        write(&path, "a.txt", "第一行\n被摘的\n第二行\n");
        commit(&path, "feat: 被摘的提交");
        let picked = git_in(&path, &["rev-parse", "HEAD"]);

        git_in(&path, &["checkout", "-q", "main"]);
        write(&path, "a.txt", "第一行\n主线的\n第二行\n");
        commit(&path, "feat: 主线的提交");

        let out = process::run(Some(&path), &["cherry-pick", &picked]).expect("spawn");
        assert!(!out.success, "这里本来就要冲突");
        assert_eq!(
            refs::interrupt(&path).expect("中断态").kind,
            Interrupt::CherryPick
        );

        // 取 theirs（被摘的那个提交的内容）。取 ours 会让这次摘取变成空提交，
        // --continue 会报 "now empty" —— 那不是解决器的 bug，是真的没东西可摘
        resolve(&path, "a.txt", Resolution::Theirs).expect("解决");
        assert_eq!(
            std::fs::read_to_string(path.join("a.txt")).expect("读回"),
            "第一行\n被摘的\n第二行\n"
        );
        continue_operation(&path, Interrupt::CherryPick, None).expect("续跑");
        assert_eq!(
            refs::interrupt(&path).expect("中断态").kind,
            Interrupt::None
        );
        assert_eq!(
            git_in(&path, &["log", "-1", "--pretty=%s"]),
            "feat: 被摘的提交"
        );
    }

    #[test]
    fn a_path_escaping_the_repository_is_refused() {
        let dir = repo();
        write(dir.path(), "a.txt", "1\n");
        commit(dir.path(), "feat: 基线");

        for evil in ["../outside.txt", "a/../../outside.txt", "", "a\0b"] {
            let err = resolve(dir.path(), evil, Resolution::Ours).expect_err("越界的路径必须被拒");
            assert!(
                matches!(err, GitError::ParseFailure { .. }),
                "{evil:?} 不该被放行：{err:?}"
            );
        }
        assert!(!dir.path().parent().unwrap().join("outside.txt").exists());
    }

    #[test]
    fn a_malformed_unmerged_record_is_a_parse_failure() {
        assert!(matches!(
            parse_unmerged("这不是记录").expect_err("坏记录"),
            GitError::ParseFailure { .. }
        ));
        assert!(matches!(
            parse_unmerged("100644 abc 1 没有制表符\0").expect_err("没有 TAB"),
            GitError::ParseFailure { .. }
        ));
        assert!(matches!(
            parse_unmerged("100644 abc x\t文件.txt\0").expect_err("stage 不是数字"),
            GitError::ParseFailure { .. }
        ));
    }

    #[test]
    fn a_path_with_spaces_survives_the_round_trip() {
        let (_dir, path) = {
            let dir = repo();
            let path = dir.path().to_path_buf();
            write(&path, "有 空格.txt", "第一行\n第二行\n");
            commit(&path, "feat: 基线");
            git_in(&path, &["checkout", "-q", "-b", "side"]);
            write(&path, "有 空格.txt", "第一行\n并入\n");
            commit(&path, "feat: 并入方");
            git_in(&path, &["checkout", "-q", "main"]);
            write(&path, "有 空格.txt", "第一行\n主线\n");
            commit(&path, "feat: 主线");
            git_conflicting(&path, &["merge", "side"]);
            (dir, path)
        };

        let card = &list(&path).expect("列表")[0];
        assert_eq!(
            card.path, "有 空格.txt",
            "路径按第一个 TAB 原样取，不被空格切碎"
        );
        resolve(&path, "有 空格.txt", Resolution::Theirs).expect("解决");
        assert!(list(&path).expect("列表").is_empty());
    }

    #[test]
    fn a_content_conflict_becomes_one_conflict_block() {
        let (_dir, path) = content_conflict();
        let blocks = blocks(&path, "a.txt", false).expect("合并块");
        let kinds: Vec<BlockKind> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(
            kinds,
            vec![
                BlockKind::Unchanged,
                BlockKind::Conflict,
                BlockKind::Unchanged
            ]
        );
        let conflict = &blocks[1];
        assert_eq!(conflict.ours, "主线\n");
        assert_eq!(conflict.theirs, "并入\n");
        assert_eq!((conflict.ours_start, conflict.ours_end), (1, 2));
        assert_eq!((conflict.theirs_start, conflict.theirs_end), (1, 2));
        assert_eq!((conflict.base_start, conflict.base_end), (1, 2));
        // 每份块拼回去要逐字等于对应侧的原文
        assert_eq!(
            blocks.iter().map(|b| b.ours.as_str()).collect::<String>(),
            "第一行\n主线\n第三行\n"
        );
        assert_eq!(
            blocks.iter().map(|b| b.theirs.as_str()).collect::<String>(),
            "第一行\n并入\n第三行\n"
        );
    }

    #[test]
    fn non_overlapping_changes_from_both_sides_stay_separate() {
        let blocks = merge_blocks("a\nb\nc\nd\n", "a\nB\nc\nd\n", "a\nb\nc\nD\n").expect("合并块");
        let kinds: Vec<BlockKind> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(
            kinds,
            vec![
                BlockKind::Unchanged,
                BlockKind::Ours,
                BlockKind::Unchanged,
                BlockKind::Theirs
            ]
        );
        assert_eq!(blocks[1].ours, "B\n");
        assert_eq!(blocks[1].theirs, "b\n");
        assert_eq!(blocks[3].theirs, "D\n");
    }

    #[test]
    fn the_same_edit_on_both_sides_is_both_not_conflict() {
        let blocks = merge_blocks("a\nb\n", "a\nB\n", "a\nB\n").expect("合并块");
        assert!(blocks.iter().any(|b| b.kind == BlockKind::Both));
        assert!(blocks.iter().all(|b| b.kind != BlockKind::Conflict));
    }

    #[test]
    fn inserting_at_the_same_point_conflicts() {
        let blocks = merge_blocks("a\nb\n", "a\nX\nb\n", "a\nY\nb\n").expect("合并块");
        let conflict = blocks
            .iter()
            .find(|b| b.kind == BlockKind::Conflict)
            .expect("同点插入要算冲突");
        assert_eq!(conflict.ours, "X\n");
        assert_eq!(conflict.theirs, "Y\n");
    }

    #[test]
    fn a_side_that_did_not_touch_the_block_keeps_base_lines() {
        let blocks = merge_blocks("a\nb\nc\n", "a\nb\nc\n", "a\nX\nc\n").expect("合并块");
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[1].kind, BlockKind::Theirs);
        assert_eq!(blocks[1].ours, "b\n", "这侧没改，块里仍是基准那一行");
        assert_eq!(blocks[1].theirs, "X\n");
        assert_eq!((blocks[1].ours_start, blocks[1].ours_end), (1, 2));
    }

    #[test]
    fn whitespace_only_edits_can_be_ignored() {
        // 我方只改了空格，对方改了同一行的文字：不开忽略空白时是冲突，
        // 开了之后我方的空白改动不算改动，只剩下对方一侧的 Theirs 块
        let strict = merge_blocks("one two\n", "one  two\n", "one three\n").expect("合并块");
        assert!(
            strict.iter().any(|b| b.kind == BlockKind::Conflict),
            "不开忽略空白时应当是冲突：{strict:?}"
        );

        let loose =
            merge_blocks_with("one two\n", "one  two\n", "one three\n", true).expect("合并块");
        let changed: Vec<&MergeBlock> = loose
            .iter()
            .filter(|b| b.kind != BlockKind::Unchanged)
            .collect();
        assert_eq!(changed.len(), 1, "空白改动被忽略后只剩一个块：{loose:?}");
        assert_eq!(changed[0].kind, BlockKind::Theirs);
        assert_eq!(changed[0].theirs, "one three\n");
        assert_eq!(changed[0].ours, "one two\n", "被忽略的空白差异保留基准文本");
    }

    #[test]
    fn overlapping_rewrites_split_on_shared_lines() {
        // 两边把同一行改写成多行，中间夹着同样的一行：冲突块拆成 冲突 / 共同 / 冲突
        let base = "a\nb\nc\n";
        let ours = "a\nX\nS\nY\nc\n";
        let theirs = "a\nP\nS\nQ\nc\n";
        let blocks = merge_blocks(base, ours, theirs).expect("合并块");
        let kinds: Vec<BlockKind> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(
            kinds,
            vec![
                BlockKind::Unchanged,
                BlockKind::Conflict,
                BlockKind::Unchanged,
                BlockKind::Conflict,
                BlockKind::Unchanged,
            ],
            "两边相同的 S 不该留在冲突块里：{blocks:?}"
        );
        assert_eq!(blocks[1].ours, "X\n");
        assert_eq!(blocks[1].theirs, "P\n");
        assert_eq!(blocks[2].ours, "S\n");
        assert_eq!(blocks[2].theirs, "S\n");
        assert_eq!(blocks[3].ours, "Y\n");
        assert_eq!(blocks[3].theirs, "Q\n");
        // 逐块拼回去要逐字等于原文
        assert_eq!(
            blocks.iter().map(|b| b.ours.as_str()).collect::<String>(),
            ours
        );
        assert_eq!(
            blocks.iter().map(|b| b.theirs.as_str()).collect::<String>(),
            theirs
        );
        // 行号连续
        let (mut o, mut t) = (0usize, 0usize);
        for b in &blocks {
            assert_eq!(
                (b.ours_start, b.ours_end),
                (o, b.ours_end),
                "我方行号要连续：{b:?}"
            );
            assert_eq!(
                (b.theirs_start, b.theirs_end),
                (t, b.theirs_end),
                "对方行号要连续：{b:?}"
            );
            o = b.ours_end;
            t = b.theirs_end;
        }
        assert_eq!((o, t), (5, 5));
        // 基准区间单调不重叠，合起来正好是原基准
        let mut cursor = 0usize;
        for b in &blocks {
            assert!(
                b.base_start >= cursor && b.base_end >= b.base_start,
                "基准区间要单调：{b:?}"
            );
            cursor = b.base_end;
        }
        assert_eq!(cursor, 3);
    }

    #[test]
    fn whitespace_only_conflict_collapses_when_ignored() {
        let base = "a\nb\n";
        let ours = "S1\nnew\n";
        let theirs = "S1\nnew \n";
        let strict = merge_blocks(base, ours, theirs).expect("合并块");
        assert!(strict.iter().any(|b| b.kind == BlockKind::Conflict));

        let loose = merge_blocks_with(base, ours, theirs, true).expect("合并块");
        assert!(
            loose.iter().all(|b| b.kind != BlockKind::Conflict),
            "忽略空白后不该留着冲突：{loose:?}"
        );
        assert_eq!(
            loose.iter().map(|b| b.ours.as_str()).collect::<String>(),
            ours
        );
        assert_eq!(
            loose.iter().map(|b| b.theirs.as_str()).collect::<String>(),
            theirs
        );
    }

    #[test]
    fn draft_mark_resolved_and_reset() {
        let (_dir, path) = content_conflict();

        save_draft(&path, "a.txt", "第一行\n拼好的\n第三行\n").expect("保存草稿");
        assert_eq!(
            std::fs::read_to_string(path.join("a.txt")).expect("读回"),
            "第一行\n拼好的\n第三行\n"
        );
        assert_eq!(
            list(&path).expect("列表").len(),
            1,
            "存草稿不标已解决，文件仍在冲突列表里"
        );

        reset_conflict(&path, "a.txt").expect("还原冲突");
        let draft = std::fs::read_to_string(path.join("a.txt")).expect("读回");
        assert!(draft.contains("<<<<<<<"), "还原后工作区应重新有冲突标记");
        assert_eq!(list(&path).expect("列表").len(), 1);

        save_draft(&path, "a.txt", "第一行\n收尾\n第三行\n").expect("写草稿");
        mark_resolved(&path, "a.txt").expect("标记已解决");
        assert!(list(&path).expect("列表").is_empty());
        assert_eq!(
            std::fs::read_to_string(path.join("a.txt")).expect("读回"),
            "第一行\n收尾\n第三行\n",
            "标记已解决不改写正文"
        );
    }

    #[test]
    fn undo_resolved_restores_index_stages_and_conflict_draft() {
        let (_dir, path) = content_conflict();
        let before = list(&path).expect("列表");
        let ours = before[0]
            .sides
            .ours
            .as_ref()
            .and_then(|s| s.text.clone())
            .expect("ours");
        let theirs = before[0]
            .sides
            .theirs
            .as_ref()
            .and_then(|s| s.text.clone())
            .expect("theirs");

        resolve(&path, "a.txt", Resolution::Ours).expect("采用我方");
        assert!(
            list(&path).expect("列表").is_empty(),
            "解决后不再有未合并条目"
        );
        assert_eq!(
            std::fs::read_to_string(path.join("a.txt")).expect("读回"),
            ours
        );

        undo_resolved(&path, "a.txt").expect("撤销解决");
        let cards = list(&path).expect("列表");
        assert_eq!(cards.len(), 1, "文件应回到未解决状态");
        assert_eq!(cards[0].path, "a.txt");
        assert_eq!(cards[0].kind, ConflictKind::Content);
        assert_eq!(
            cards[0]
                .sides
                .ours
                .as_ref()
                .and_then(|s| s.text.clone())
                .expect("ours"),
            ours,
            "三个 stage 都要原样恢复"
        );
        assert_eq!(
            cards[0]
                .sides
                .theirs
                .as_ref()
                .and_then(|s| s.text.clone())
                .expect("theirs"),
            theirs
        );
        let draft = std::fs::read_to_string(path.join("a.txt")).expect("读回");
        assert!(draft.contains("<<<<<<<"), "工作区应重新有冲突标记：{draft}");

        assert!(
            undo_resolved(&path, "a.txt").is_err(),
            "重复撤销要报错而不是弄乱索引"
        );
    }

    #[test]
    fn undo_resolved_works_for_mark_resolved_and_rejects_unknown_paths() {
        let (_dir, path) = content_conflict();
        save_draft(&path, "a.txt", "第一行\n手改\n第三行\n").expect("写草稿");
        mark_resolved(&path, "a.txt").expect("标记已解决");
        assert!(list(&path).expect("列表").is_empty());

        undo_resolved(&path, "a.txt").expect("撤销标记");
        assert_eq!(list(&path).expect("列表").len(), 1);
        let draft = std::fs::read_to_string(path.join("a.txt")).expect("读回");
        assert!(draft.contains("<<<<<<<"), "撤销后恢复冲突草稿：{draft}");

        let err = undo_resolved(&path, "never-resolved.txt").expect_err("没有快照要报错");
        assert!(format!("{err:?}").contains("没有可撤销"), "{err:?}");
    }

    fn rename_rename_conflict() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = repo();
        let path = dir.path().to_path_buf();
        write(&path, "a.txt", "one\ntwo\nthree\n");
        commit(&path, "feat: 基线");

        git_in(&path, &["checkout", "-q", "-b", "side"]);
        git_in(&path, &["mv", "a.txt", "c.txt"]);
        commit(&path, "feat: 并入方改名");

        git_in(&path, &["checkout", "-q", "main"]);
        git_in(&path, &["mv", "a.txt", "b.txt"]);
        commit(&path, "feat: 主线改名");

        git_conflicting(&path, &["merge", "side"]);
        (dir, path)
    }

    #[test]
    fn rename_rename_is_one_card_with_three_paths() {
        let (_dir, path) = rename_rename_conflict();

        let cards = list(&path).expect("双改名不应让列表整体失败");
        assert_eq!(cards.len(), 1, "三个散落的 stage 应合成一张卡片：{cards:?}");
        let card = &cards[0];
        assert_eq!(card.kind, ConflictKind::RenameRename);
        assert_eq!(card.path, "b.txt");
        assert_eq!(card.other_path.as_deref(), Some("c.txt"));
        assert_eq!(card.rename_from.as_deref(), Some("a.txt"));
        assert_eq!(card.status, "AA");
        assert!(card.sides.base.is_some());
        assert!(card.sides.ours.is_some());
        assert!(card.sides.theirs.is_some());
        assert!(card.pick_side_only);
        assert!(!card.three_way);
    }

    #[test]
    fn rename_rename_keeps_the_chosen_name_and_clears_the_others() {
        for keep_ours in [true, false] {
            let (_dir, path) = rename_rename_conflict();
            let cards = list(&path).expect("列表");
            assert_eq!(cards.len(), 1);
            resolve(
                &path,
                &cards[0].path,
                if keep_ours {
                    Resolution::Ours
                } else {
                    Resolution::Theirs
                },
            )
            .expect("选一边");

            assert!(
                list(&path).expect("列表").is_empty(),
                "三条 unmerged 记录都要一次清掉"
            );
            assert_eq!(
                (
                    path.join("b.txt").exists(),
                    path.join("c.txt").exists(),
                    path.join("a.txt").exists()
                ),
                if keep_ours {
                    (true, false, false)
                } else {
                    (false, true, false)
                }
            );
            let kept = if keep_ours { "b.txt" } else { "c.txt" };
            assert_eq!(
                std::fs::read_to_string(path.join(kept)).expect("读回"),
                "one\ntwo\nthree\n",
                "留下的那个名字应当是选中一侧的原文"
            );
        }
    }

    #[test]
    fn worktree_snapshot_tracks_external_edits() {
        let (_dir, path) = content_conflict();
        let before = worktree_hash(&path, "a.txt")
            .expect("哈希")
            .expect("文件在");
        assert_eq!(
            worktree_content(&path, "a.txt").expect("读内容").as_deref(),
            Some("第一行\n<<<<<<< HEAD\n主线\n=======\n并入\n>>>>>>> side\n第三行\n"),
            "草稿内容应当能原样读回来"
        );

        // 同内容再算一次：哈希稳定
        assert_eq!(
            worktree_hash(&path, "a.txt").expect("哈希"),
            Some(before.clone())
        );

        // 外部改了文件：哈希变了
        write(&path, "a.txt", "外部改过\n");
        let after = worktree_hash(&path, "a.txt").expect("哈希");
        assert!(
            after.is_some() && after != Some(before.clone()),
            "外部修改要能被发现"
        );

        // 外部把文件删了：None，同样算变化
        std::fs::remove_file(path.join("a.txt")).expect("删掉");
        assert_eq!(worktree_hash(&path, "a.txt").expect("哈希"), None);
    }
}
