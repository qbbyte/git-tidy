use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::lfs;
use super::process;
use crate::error::GitError;

/// 单个文件的正文，一次最多回这么多字节。超出只给前缀并标 `truncated`。
const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// 跨修订文件树的一个条目（§7.6）。
///
/// 刻意返回**扁平列表**而不是嵌套结构：树上要做的是筛、缩进、跳，
/// 而嵌套结构在 Rust 侧要额外处理中间层目录是空的情况，前端还得再拆一次。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub path: String,
    /// 树里的 mode（如 `100644`）。可执行位变了用户要能看出来，所以留着
    pub mode: String,
    /// blob / commit（子模块指针）。tree 不会出现——用了 `-r` 就已经展开了
    pub kind: EntryKind,
    pub oid: String,
    /// blob 字节数；LFS 文件给的是指针里记录的真实内容大小。子模块指针与符号链接在这一版不给（`-l` 只对 blob 报大小）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// 这个 blob 是一份 Git LFS 指针；`size` 已经换成真实内容大小
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lfs: Option<lfs::Info>,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Blob,
    /// 子模块指针。那一端的提交号在本仓库里查不到，所以界面上不给它开 blame
    Commit,
}

/// 某个修订里的文件正文（§7.6「树上可跳该修订的 blob 内容」）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Content {
    pub path: String,
    /// 正文。二进制、超阈值、LFS 指针时为 None
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 内容大小；LFS 指针文件给的是指针里记录的真实内容大小
    pub size: u64,
    /// 内容不是 UTF-8 文本（也可能是二进制）：界面就只给大小，不给正文
    pub binary: bool,
    /// 文本被字节闸门截断过
    pub truncated: bool,
    /// 内容本身是一份 Git LFS 指针（对象库里的版本天然如此；工作区文件缺对象时也是）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lfs: Option<lfs::Info>,
}

/// 一个修订的文件树。
///
/// `ls-tree -r -l -z` 的记录形态（本机 git 2.54 实测，很久没变过）：
/// `<mode> SP <type> SP <object> SP <size|-> TAB <path>`，一条一个 NUL。
/// 刻意用这一种传统形态而不是 `--format=`：后者是 git 2.36 才有的，
/// 换来的好处只是少切一次空格，而少一次切分不值得把下限抬上去。
///
/// **头字段按空白切**（`-l` 会把大小右对齐补空格，实测 `blob <oid>      16`），
/// 但路径那一段按第一个 TAB 原样取：git 的路径里允许有空格和换行，用空白切路径会把它切碎。
pub fn list(repo: &Path, rev: &str) -> Result<Vec<Entry>, GitError> {
    let stdout = process::run(Some(repo), &["ls-tree", "-r", "-l", "-z", rev])?.expect_success()?;
    let mut entries = parse(&stdout)?;
    attach_lfs(repo, &mut entries);
    Ok(entries)
}

/// 把 LFS 指针文件认出来，并把大小换成指针里记录的真实内容大小。
///
/// 候选只可能是 ≤1024 字节、非符号链接的 blob（指针规范上限），所以大仓库里也只会
/// 批量读一批很小的对象。一批 200 个对象号，stdin 只有几千字节，不会撑满管道；
/// 识别失败（cat-file 出错、对象缺失）就当普通文件——列文件树不能因此整页报错。
fn attach_lfs(repo: &Path, entries: &mut [Entry]) {
    let mut seen = HashSet::new();
    let candidates: Vec<String> = entries
        .iter()
        .filter(|entry| {
            entry.kind == EntryKind::Blob
                && entry.mode != "120000"
                && entry
                    .size
                    .is_some_and(|size| size > 0 && size <= lfs::MAX_POINTER_BYTES as u64)
        })
        .map(|entry| entry.oid.clone())
        .filter(|oid| seen.insert(oid.clone()))
        .collect();
    if candidates.is_empty() {
        return;
    }

    let mut found: Vec<(String, lfs::Pointer)> = Vec::new();
    for chunk in candidates.chunks(200) {
        let stdin: String = chunk.iter().map(|oid| format!("{oid}\n")).collect();
        let Ok(out) = process::run_bytes(Some(repo), &["cat-file", "--batch"], stdin.as_bytes())
        else {
            continue;
        };
        if !out.success {
            continue;
        }
        collect_pointers(&out.stdout, &mut found);
    }
    if found.is_empty() {
        return;
    }

    let storage = lfs::storage_dir(repo).ok();
    let map: std::collections::HashMap<&str, &lfs::Pointer> = found
        .iter()
        .map(|(oid, pointer)| (oid.as_str(), pointer))
        .collect();
    for entry in entries {
        let Some(pointer) = map.get(entry.oid.as_str()) else {
            continue;
        };
        entry.size = Some(pointer.size);
        entry.lfs = Some(lfs::info_with(storage.as_deref(), pointer));
    }
}

/// `cat-file --batch` 的输出：每个对象一段
/// `<oid> <type> <size>\n<size 个字节的内容>\n`；对象缺失时只有 `<oid> missing\n`。
/// 内容可能是任意二进制，所以按字节切，不先转字符串。
fn collect_pointers(stdout: &[u8], out: &mut Vec<(String, lfs::Pointer)>) {
    let mut pos = 0;
    while pos < stdout.len() {
        let Some(rel) = stdout[pos..].iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&stdout[pos..pos + rel]);
        pos += rel + 1;
        let mut fields = header.split_whitespace();
        let Some(oid) = fields.next() else { break };
        let kind = fields.next().unwrap_or_default();
        let Some(size) = fields.next().and_then(|raw| raw.parse::<usize>().ok()) else {
            // missing / ambiguous 这类没有内容体，继续下一行
            continue;
        };
        let end = pos.saturating_add(size);
        if end > stdout.len() {
            break;
        }
        if kind == "blob" {
            if let Some(pointer) = lfs::parse_pointer(&stdout[pos..end]) {
                out.push((oid.to_string(), pointer));
            }
        }
        pos = end;
        // 内容后面固定跟一个换行符
        if pos < stdout.len() && stdout[pos] == b'\n' {
            pos += 1;
        }
    }
}

fn parse(stdout: &str) -> Result<Vec<Entry>, GitError> {
    let mut entries = Vec::new();
    for record in stdout.split('\0').filter(|record| !record.is_empty()) {
        let Some((head, path)) = record.split_once('\t') else {
            return Err(failure(record));
        };
        let fields: Vec<&str> = head.split_whitespace().collect();
        if fields.len() != 4 {
            return Err(failure(record));
        }
        let (mode, kind, oid, size) = (fields[0], fields[1], fields[2], fields[3]);
        if mode.is_empty() || oid.is_empty() || path.is_empty() {
            return Err(failure(record));
        }
        entries.push(Entry {
            path: path.to_string(),
            mode: mode.to_string(),
            kind: match kind {
                "commit" => EntryKind::Commit,
                // 符号链接在 ls-tree 里也是 blob；正文当文本看就是那串目标路径
                _ => EntryKind::Blob,
            },
            oid: oid.to_string(),
            size: size.parse::<u64>().ok(),
            lfs: None,
        });
    }

    // 同一目录里的兄弟排在一起，界面上按这个顺序画才像棵树
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// 读某个修订里一个文件的正文。子模块指针没有正文，界面也不该给这个入口。
pub fn content(repo: &Path, rev: &str, path: &str) -> Result<Content, GitError> {
    let object = format!("{rev}:{path}");
    let size = object_size(repo, &object)?;
    let bytes =
        process::run_bytes(Some(repo), &["cat-file", "blob", &object], &[])?.expect_success()?;
    Ok(describe(repo, path, &bytes, size))
}

/// 工作区里一个文件的正文。
///
/// 未跟踪文件两边都取不到差异（它还没进索引），可它恰恰是"这次要新增的东西"，
/// 提交前最该看一眼。所以这一类文件走正文预览，闸门与 `content` 完全同一套。
///
/// 与 `content` 的差别只有"从哪读"：那边走 `cat-file` 读对象库，这边直接读磁盘。
pub fn worktree_content(repo: &Path, path: &str) -> Result<Content, GitError> {
    let target = contained(repo, path)?;
    let size = std::fs::metadata(&target)
        .map_err(GitError::internal)?
        .len();

    if size > MAX_TEXT_BYTES as u64 {
        // 这一档只用得上前缀，就别把整个文件读进来——一个几百 MB 的产物整个读一遍
        // 只为丢掉后面 99%，是这一层最不该付的代价
        let head = read_prefix(&target, MAX_TEXT_BYTES)?;
        return Ok(describe(repo, path, &head, size));
    }

    let bytes = std::fs::read(&target).map_err(GitError::internal)?;
    Ok(describe(repo, path, &bytes, size))
}

/// 把仓库内的相对路径解析成一个**确实还在仓库里**的绝对路径。
///
/// 这一条必须有：路径来自前端。`worktree_file_diff` 那类命令把路径交给 git 当 pathspec
/// （带 `:(literal)` 前缀），逃逸由 git 自己拦；而这里是直接按路径读磁盘，
/// `../../..` 和 `D:` 开头的绝对路径都会走到仓库外面——那等于给 WebView 开了一个
/// 读任意文件的口子。
///
/// 判据用 canonicalize 之后比前缀，而不是逐段检查字符串：符号链接指到仓库外时，
/// 只有前者拦得住。
fn contained(repo: &Path, path: &str) -> Result<PathBuf, GitError> {
    let inside = |err: std::io::Error| GitError::Internal(err.to_string());
    let root = std::fs::canonicalize(repo).map_err(inside)?;
    let target = std::fs::canonicalize(repo.join(path)).map_err(inside)?;
    if !target.starts_with(&root) {
        return Err(GitError::GitFailed {
            stderr: format!("不是仓库内的路径：{path}"),
        });
    }
    Ok(target)
}

/// 读前 `limit` 个字节。
fn read_prefix(path: &Path, limit: usize) -> Result<Vec<u8>, GitError> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(GitError::internal)?;
    let mut buffer = Vec::new();
    file.take(limit as u64)
        .read_to_end(&mut buffer)
        .map_err(GitError::internal)?;
    Ok(buffer)
}

/// 二进制判定 + 截断 + 正文组装。
///
/// 两条读法（对象库 / 工作区）共用这一份，否则同一个文件在两个入口里可能一会儿是文本、
/// 一会儿是二进制，而用户没有理由相信其中哪一个。
///
/// `MAX_TEXT_BYTES` 管的是**回给前端的这一份**：超了截断并标 `truncated`。注意截断之后
/// 仍然要做二进制判定——一个 200 MB 的压缩包不该因为太大就被当成文本送给界面。
/// （`bytes` 可能已经是调用方截好的前缀，所以判定与截断都按它自己的长度来。）
fn describe(repo: &Path, path: &str, bytes: &[u8], size: u64) -> Content {
    // LFS 指针只可能很小（≤1024 字节）：命中时把大小换成指针里的真实大小，
    // 正文不交出去——把三行指针文本当正文画给用户没有意义，界面按 `lfs` 画提示卡
    if size <= lfs::MAX_POINTER_BYTES as u64 {
        if let Some(pointer) = lfs::parse_pointer(bytes) {
            return Content {
                path: path.to_string(),
                text: None,
                size: pointer.size,
                binary: false,
                truncated: false,
                lfs: Some(lfs::info(repo, &pointer)),
            };
        }
    }

    let truncated = size > MAX_TEXT_BYTES as u64 || bytes.len() > MAX_TEXT_BYTES;
    let head = &bytes[..bytes.len().min(MAX_TEXT_BYTES)];
    // 文本判定看前 8 KB：完整扫一遍几 MB 的文件只为了找 NUL 不值当，
    // 而没有 NUL 的二进制（PSD 之类）本来就超出这个视图的能力范围
    let binary = head[..head.len().min(8192)].contains(&0);

    Content {
        path: path.to_string(),
        text: (!binary).then(|| loose_text(head)),
        size,
        binary,
        truncated,
        lfs: None,
    }
}

/// 二进制判定与正文都用同一套宽松解码：坏字节换成 U+FFFD，
/// 界面不会因为一个坏字节整页报错。
fn loose_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn object_size(repo: &Path, object: &str) -> Result<u64, GitError> {
    let stdout = process::run(Some(repo), &["cat-file", "-s", object])?.expect_success()?;
    stdout
        .trim()
        .parse::<u64>()
        .map_err(|_| GitError::ParseFailure {
            snippet: process::snippet(&stdout),
        })
}

fn failure(record: &str) -> GitError {
    GitError::ParseFailure {
        snippet: process::snippet(record),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // 关掉 autocrlf：本机全局开着它，不关的话写进去的 CRLF 会在入库时被折成 LF，
        // 那些专门验 CRLF 的用例就变成验别的机器的设定了
        git_in(dir.path(), &["config", "core.autocrlf", "false"]);
        dir
    }

    #[test]
    fn a_tree_lists_files_with_mode_and_size() {
        let dir = repo();
        let repo_path = dir.path();
        std::fs::create_dir_all(repo_path.join("src")).expect("mkdir");
        std::fs::write(repo_path.join("src/主程序.rs"), "fn main() {}\n").expect("write");
        std::fs::write(repo_path.join("README.md"), "中文也要在\n").expect("write");
        git_in(repo_path, &["add", "-A"]);
        git_in(repo_path, &["commit", "-q", "-m", "feat: 初次"]);

        let entries = list(repo_path, "HEAD").expect("读文件树");
        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["README.md", "src/主程序.rs"],
            "扁平列表按路径排序，中文路径原样保留"
        );
        assert_eq!(entries[1].kind, EntryKind::Blob);
        assert_eq!(entries[1].mode, "100644");
        assert_eq!(entries[1].size, Some(13), "大小按字节算：三个汉字加换行");
        assert_eq!(entries[0].oid.len(), 40);
    }

    #[test]
    fn a_submodule_entry_is_marked_and_has_no_size() {
        let dir = repo();
        let repo_path = dir.path();
        std::fs::write(repo_path.join("a.txt"), "1\n").expect("write");
        git_in(repo_path, &["add", "-A"]);
        git_in(repo_path, &["commit", "-q", "-m", "feat: 基线"]);

        // 手搓一个 gitlink：submodule add 要联网，这里直接建对象再 update-index
        let child = repo_path.join("child");
        std::fs::create_dir_all(&child).expect("mkdir");
        git_in(&child, &["init", "-q", "-b", "main", "."]);
        git_in(&child, &["config", "user.name", "测试者"]);
        git_in(&child, &["config", "user.email", "t@example.com"]);
        std::fs::write(child.join("b.txt"), "2\n").expect("write");
        git_in(&child, &["add", "-A"]);
        git_in(&child, &["commit", "-q", "-m", "feat: 子仓库"]);
        let child_head = git_in(&child, &["rev-parse", "HEAD"]);
        git_in(
            repo_path,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &child_head,
                "sub",
            ],
        );
        git_in(repo_path, &["commit", "-q", "-m", "feat: 加子模块"]);

        let entries = list(repo_path, "HEAD").expect("读文件树");
        let sub = entries
            .iter()
            .find(|entry| entry.path == "sub")
            .expect("子模块指针要在树里");
        assert_eq!(sub.kind, EntryKind::Commit);
        assert_eq!(sub.mode, "160000");
        assert_eq!(sub.size, None, "gitlink 没有 blob 大小");
    }

    #[test]
    fn content_returns_text_and_marks_binaries() {
        let dir = repo();
        let repo_path = dir.path();
        std::fs::write(repo_path.join("a.txt"), "第一行\r\n第二行\n").expect("write");
        std::fs::write(repo_path.join("b.bin"), [0u8, 1, 2, 3, 0]).expect("write");
        git_in(repo_path, &["add", "-A"]);
        git_in(repo_path, &["commit", "-q", "-m", "feat: 两种内容"]);

        let text = content(repo_path, "HEAD", "a.txt").expect("读正文");
        assert!(!text.binary);
        assert_eq!(
            text.text.as_deref(),
            Some("第一行\r\n第二行\n"),
            "CRLF 原样"
        );
        assert!(!text.truncated);
        assert_eq!(text.size, 21, "三个汉字一行 + CRLF + 三个汉字 + 换行");

        let binary = content(repo_path, "HEAD", "b.bin").expect("读正文");
        assert!(binary.binary);
        assert_eq!(binary.text, None, "二进制不给正文");
    }

    #[test]
    fn a_huge_file_is_returned_as_a_truncated_prefix() {
        let dir = repo();
        let repo_path = dir.path();
        let many: String = "行\n".repeat(MAX_TEXT_BYTES / 3 + 100);
        std::fs::write(repo_path.join("big.txt"), &many).expect("write");
        git_in(repo_path, &["add", "-A"]);
        git_in(repo_path, &["commit", "-q", "-m", "feat: 大文件"]);

        let got = content(repo_path, "HEAD", "big.txt").expect("读正文");
        assert!(got.truncated, "超阈值要截断并说出来");
        assert!(got.size > MAX_TEXT_BYTES as u64);
        let text = got.text.expect("有前缀");
        assert!(text.starts_with("行\n"));
        // 「只给前缀」要真的截：闸门管的是回给前端的这一份，不截的话一个几百 MB 的
        // 日志会被整份塞进一次 IPC，而界面上还写着"只给前一段"
        assert!(
            text.len() <= MAX_TEXT_BYTES,
            "回给前端的是 {} 字节，闸门是 {MAX_TEXT_BYTES}",
            text.len()
        );
    }

    #[test]
    fn worktree_content_reads_the_file_on_disk() {
        let dir = repo();
        let repo_path = dir.path();
        // 刻意不 add：未跟踪文件在对象库里没有任何一份，只有磁盘上这一份可读
        std::fs::write(repo_path.join("新文件.txt"), "还没 add 的内容\n").expect("write");

        let got = worktree_content(repo_path, "新文件.txt").expect("读工作区正文");
        assert!(!got.binary);
        assert!(!got.truncated);
        assert_eq!(got.text.as_deref(), Some("还没 add 的内容\n"));
        assert_eq!(
            got.size, 21,
            "两个汉字 + 空格 + add + 空格 + 三个汉字 + 换行"
        );
    }

    #[test]
    fn a_worktree_binary_file_has_no_text() {
        let dir = repo();
        let repo_path = dir.path();
        std::fs::write(repo_path.join("blob.bin"), [0u8, 1, 2, 3]).expect("write");

        let got = worktree_content(repo_path, "blob.bin").expect("读工作区正文");
        assert!(got.binary);
        assert_eq!(got.text, None, "二进制不给正文");
    }

    /// 路径来自前端：`..` 与绝对路径都必须被挡在仓库里
    ///
    /// 这一条是安全边界，不是功能：本命令直接按路径读磁盘，而 WebView 可以传任意
    /// 字符串进来。漏了它就等于给界面开了一个读任意文件的口子。
    #[test]
    fn a_path_that_escapes_the_repository_is_refused() {
        let dir = repo();
        let repo_path = dir.path();
        std::fs::write(repo_path.join("inside.txt"), "x\n").expect("write");

        // 隔壁那个临时目录：与仓库同一个父目录，所以 `../<名字>/secret.txt` 真的存在
        let elsewhere = tempfile::tempdir().expect("tempdir");
        std::fs::write(elsewhere.path().join("secret.txt"), "secret\n").expect("write");
        let sibling = elsewhere
            .path()
            .file_name()
            .expect("有名字")
            .to_string_lossy();

        let up = format!("../{sibling}/secret.txt");
        // `.err().expect()` 而不是 `.expect_err()`：`Content` 没有 Debug（它只 Serialize），
        // 后者编不过。diff.rs 里对同一个问题用的也是这一种写法
        let err = worktree_content(repo_path, &up)
            .err()
            .expect("不许跑出仓库");
        assert!(format!("{err:?}").contains("仓库内"), "{err:?}");

        let absolute = elsewhere.path().join("secret.txt");
        let err = worktree_content(repo_path, absolute.to_str().expect("utf-8 路径"))
            .err()
            .expect("绝对路径也要挡");
        assert!(format!("{err:?}").contains("仓库内"), "{err:?}");

        assert!(
            worktree_content(repo_path, "inside.txt").is_ok(),
            "仓库里的正常路径不能被误伤"
        );
    }

    #[test]
    fn a_malformed_record_is_reported_as_parse_failure() {
        let err = parse("这不是 ls-tree 的记录").expect_err("坏记录必须报错");
        assert!(matches!(err, GitError::ParseFailure { .. }), "{err:?}");

        let err = parse("100644 blob abc -\0").expect_err("少一段字段必须报错");
        assert!(matches!(err, GitError::ParseFailure { .. }), "{err:?}");

        let err = parse("100644 blob abc - 没有制表符\0").expect_err("没有 TAB 分隔必须报错");
        assert!(matches!(err, GitError::ParseFailure { .. }), "{err:?}");
    }

    #[test]
    fn a_path_with_spaces_stays_one_entry() {
        // 路径那一段按第一个 TAB 原样取，用空白切会把它切碎
        let entry = parse("100644 blob abc123 6\t有 空格 的文件.txt\0")
            .expect("该解析成功")
            .remove(0);
        assert_eq!(entry.path, "有 空格 的文件.txt");
        assert_eq!(entry.size, Some(6));
    }
}
