use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::process;
use crate::error::GitError;

/// LFS 指针规范上限（超过 1024 字节的一定不是指针，不必去解析）。
/// 规范：https://github.com/git-lfs/git-lfs/blob/main/docs/spec.md
pub const MAX_POINTER_BYTES: usize = 1024;

const POINTER_VERSION: &str = "version https://git-lfs.github.com/spec/v1";
const OID_PREFIX: &str = "oid sha256:";
const SIZE_PREFIX: &str = "size ";

/// 一份 LFS 指针里对界面有用的两个字段。指针文本本身在仓库里只占一百多字节，
/// 真正的内容在 LFS 对象存储里。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pointer {
    /// sha256 的 64 位十六进制（不含 `sha256:` 前缀）
    pub oid: String,
    /// 真实内容的字节数
    pub size: u64,
}

/// 给界面看的 LFS 文件信息：指针字段 + 本地有没有这个对象。
///
/// `tree::Entry` 与 `tree::Content` 共用它：一个用来在文件树上标出 LFS 与真实大小，
/// 一个用来把正文区的指针文本换成提示卡。
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub oid: String,
    pub size: u64,
    /// `.git/lfs/objects` 里有没有这个对象
    pub downloaded: bool,
}

/// 解析 LFS 指针文本。
///
/// 必须整份内容恰好长得像规范里的指针才认：首行是固定版本串，且 `oid sha256:` 与
/// `size` 各出现一次。普通短文本文件里有 `version`、`size` 这类字样很常见，宽松匹配
/// 会把它们误判成 LFS 文件。
pub fn parse_pointer(bytes: &[u8]) -> Option<Pointer> {
    if bytes.is_empty() || bytes.len() > MAX_POINTER_BYTES {
        return None;
    }
    // 非 UTF-8 的字节直接排除；指针是纯 ASCII
    let text = std::str::from_utf8(bytes).ok()?;
    // str::lines 会一并去掉行尾的 `\r`，兼容被 core.autocrlf 改过的指针
    let mut lines = text.lines();
    if lines.next()? != POINTER_VERSION {
        return None;
    }

    let mut oid: Option<&str> = None;
    let mut size: Option<u64> = None;
    for line in lines {
        if let Some(rest) = line.strip_prefix(OID_PREFIX) {
            if oid.is_some() || !shaped_oid(rest) {
                return None;
            }
            oid = Some(rest);
        } else if let Some(rest) = line.strip_prefix(SIZE_PREFIX) {
            if size.is_some() {
                return None;
            }
            size = Some(rest.parse::<u64>().ok()?);
        } else if line.starts_with("ext-") {
            // 规范允许附加扩展行（`ext-0-...`），不认识也不影响指针成立
        } else {
            return None;
        }
    }

    Some(Pointer {
        oid: oid?.to_ascii_lowercase(),
        size: size?,
    })
}

fn shaped_oid(raw: &str) -> bool {
    raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit())
}

/// 仓库的 LFS 对象目录（通常是 `.git/lfs`）。
///
/// 走 `git rev-parse --git-path lfs` 而不是拼 `.git/lfs`：关联工作树、`core.worktree`、
/// `lfs.storage` 这些情况下对象目录不在当前目录的 `.git` 下面，只有 git 自己算得对。
pub fn storage_dir(repo: &Path) -> Result<PathBuf, GitError> {
    let stdout = process::run(Some(repo), &["rev-parse", "--git-path", "lfs"])?.expect_success()?;
    let raw = stdout.trim();
    let path = Path::new(raw);
    Ok(if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo.join(path)
    })
}

/// 对象在本地是否存在：`objects/<oid 前两位>/<次两位>/<oid>`。
/// oid 形状不合法一律按不存在处理——它会被拼进文件路径。
pub fn object_present(storage: Option<&Path>, oid: &str) -> bool {
    if !shaped_oid(oid) {
        return false;
    }
    let Some(storage) = storage else {
        return false;
    };
    storage
        .join("objects")
        .join(&oid[..2])
        .join(&oid[2..4])
        .join(oid)
        .is_file()
}

/// 用已经算好的对象目录组装 Info，批量列出文件树时省掉每个文件一次 rev-parse。
pub fn info_with(storage: Option<&Path>, pointer: &Pointer) -> Info {
    Info {
        oid: pointer.oid.clone(),
        size: pointer.size,
        downloaded: object_present(storage, &pointer.oid),
    }
}

/// 读单个文件时用：自己查一次对象目录。
pub fn info(repo: &Path, pointer: &Pointer) -> Info {
    let storage = storage_dir(repo).ok();
    info_with(storage.as_deref(), pointer)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub installed: bool,
    /// `git-lfs/3.7.1 (...)` 里的 `3.7.1`，解析不出来时给整行
    pub version: Option<String>,
}

/// 本机有没有安装 git-lfs。每次调用起一个进程，只在打开文件页与拉取时用到。
pub fn tool() -> Tool {
    let Ok(out) = process::run(None, &["lfs", "version"]) else {
        return Tool {
            installed: false,
            version: None,
        };
    };
    if !out.success {
        return Tool {
            installed: false,
            version: None,
        };
    }
    let first = out.stdout.lines().next().unwrap_or_default().trim();
    let version = first
        .split_whitespace()
        .next()
        .and_then(|token| token.strip_prefix("git-lfs/"))
        .map(str::to_string)
        .or_else(|| (!first.is_empty()).then(|| first.to_string()));
    Tool {
        installed: true,
        version,
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub installed: bool,
    pub version: Option<String>,
    /// 仓库是否在用 LFS：HEAD 里有指针文件，或者根 `.gitattributes` / `.lfsconfig` 里配了规则
    pub uses_lfs: bool,
    /// HEAD 树里受 LFS 管理的文件数
    pub tracked: usize,
    /// 这些文件里本地缺失对象的数量
    pub missing: usize,
}

/// 仓库级的 LFS 概况。不依赖本机装没装 git-lfs：没装时也照样能认出仓库里存的是
/// 指针文件（识别只看 blob 内容），只是拉取与还原做不了。
pub fn status(repo: &Path) -> Status {
    let tool = tool();
    let mut tracked = 0usize;
    let mut missing = 0usize;
    // 空仓库（还没有 HEAD）时 ls-tree 会失败，这不是错误：按 0 个受管文件算，
    // 是否使用 LFS 再看 `.gitattributes`
    if let Ok(entries) = super::tree::list(repo, "HEAD") {
        for entry in entries {
            let Some(info) = entry.lfs else { continue };
            tracked += 1;
            if !info.downloaded {
                missing += 1;
            }
        }
    }
    Status {
        installed: tool.installed,
        version: tool.version,
        uses_lfs: tracked > 0 || has_lfs_rules(repo),
        tracked,
        missing,
    }
}

/// 还没有指针文件进 HEAD，但规则已经写下来了（典型是刚 `git lfs track "*.psd"`）。
/// 只看仓库根这一份：绝大多数仓库的 LFS 规则都在这里，嵌套的 `.gitattributes`
/// 在文件进过提交后自然会由 HEAD 里的指针文件体现出来。
fn has_lfs_rules(repo: &Path) -> bool {
    let attr = std::fs::read_to_string(repo.join(".gitattributes")).unwrap_or_default();
    let tracks = attr.lines().any(|line| {
        let line = line.trim();
        !line.starts_with('#') && line.split_whitespace().any(|part| part == "filter=lfs")
    });
    tracks || repo.join(".lfsconfig").is_file()
}

/// 拉取当前检出 ref 缺失的 LFS 对象，并把工作区里的指针文件还原成真实内容。
///
/// 这是 README「出网面」里显式枚举的一项，只由用户点「拉取缺失对象」触发。
/// 与 fetch/pull 一样不进 write_guard：它只补齐 `.git/lfs/objects` 与缺对象的
/// 指针文件，不覆盖任何已修改的工作区内容，也没有可回滚的引用变更。
pub fn pull(repo: &Path) -> Result<Status, GitError> {
    let tool = tool();
    if !tool.installed {
        return Err(GitError::GitFailed {
            stderr: "本机没有安装 git-lfs，无法拉取 LFS 对象。请先安装 git-lfs，重启应用后再试。"
                .to_string(),
        });
    }
    let out = process::run(Some(repo), &["lfs", "pull"])?;
    if !out.success {
        let stderr = if out.stderr.trim().is_empty() {
            "git lfs pull 失败".to_string()
        } else {
            out.stderr
        };
        return Err(GitError::GitFailed { stderr });
    }
    Ok(status(repo))
}

pub fn pair_from_diff(text: &str) -> Option<(Option<Pointer>, Option<Pointer>)> {
    let mut old = String::new();
    let mut new = String::new();
    let mut seen = false;
    for raw in text.split('\n') {
        let (side, body) = match raw.as_bytes().first() {
            Some(b'-') => (Some(true), &raw[1..]),
            Some(b'+') => (Some(false), &raw[1..]),
            Some(b' ') => (None, &raw[1..]),
            _ => continue,
        };
        let pointer_line = body.starts_with(POINTER_VERSION)
            || body.starts_with(OID_PREFIX)
            || body.starts_with(SIZE_PREFIX)
            || body.starts_with("ext-");
        if !pointer_line {
            continue;
        }
        seen = true;
        let line = body.trim_end_matches('\r');
        match side {
            Some(true) => {
                old.push_str(line);
                old.push('\n');
            }
            Some(false) => {
                new.push_str(line);
                new.push('\n');
            }
            None => {
                old.push_str(line);
                old.push('\n');
                new.push_str(line);
                new.push('\n');
            }
        }
    }
    if !seen {
        return None;
    }
    let old_pointer = parse_pointer(old.as_bytes());
    let new_pointer = parse_pointer(new.as_bytes());
    if old_pointer.is_none() && new_pointer.is_none() || old_pointer == new_pointer {
        return None;
    }
    Some((old_pointer, new_pointer))
}

pub fn pair_from_blobs(
    repo: &Path,
    old: Option<&str>,
    new: Option<&str>,
) -> Option<(Option<Pointer>, Option<Pointer>)> {
    let shas: Vec<&str> = [old, new].into_iter().flatten().collect();
    if shas.is_empty() {
        return None;
    }
    let stdin: String = shas.iter().map(|sha| format!("{sha}\n")).collect();
    let out = process::run_bytes(Some(repo), &["cat-file", "--batch"], stdin.as_bytes()).ok()?;
    if !out.success {
        return None;
    }
    let mut parsed: HashMap<&str, Pointer> = HashMap::new();
    let mut pos = 0;
    for &sha in &shas {
        if pos >= out.stdout.len() {
            break;
        }
        let Some(nl) = out.stdout[pos..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&out.stdout[pos..pos + nl]);
        pos += nl + 1;
        if header.contains(" missing") {
            continue;
        }
        let Some(size) = header
            .split(' ')
            .nth(2)
            .and_then(|raw| raw.parse::<usize>().ok())
        else {
            break;
        };
        if pos + size > out.stdout.len() {
            break;
        }
        if let Some(pointer) = parse_pointer(&out.stdout[pos..pos + size]) {
            parsed.insert(sha, pointer);
        }
        pos = (pos + size + 1).min(out.stdout.len());
    }
    let old_pointer = old.and_then(|sha| parsed.get(sha)).cloned();
    let new_pointer = new.and_then(|sha| parsed.get(sha)).cloned();
    if old_pointer.is_none() && new_pointer.is_none() || old_pointer == new_pointer {
        return None;
    }
    Some((old_pointer, new_pointer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SAMPLE_OID: &str = "e96760a87768717bcebcfd25ddc7d46b4dbc95a4b0014def080c08539f7d90d0";

    fn pointer_text(oid: &str, size: u64) -> String {
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
    }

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

    #[test]
    fn parses_a_valid_pointer_including_crlf_and_extensions() {
        let plain = pointer_text(SAMPLE_OID, 8_388_608);
        let parsed = parse_pointer(plain.as_bytes()).expect("合法指针");
        assert_eq!(parsed.oid, SAMPLE_OID);
        assert_eq!(parsed.size, 8_388_608);

        let crlf = plain.replace('\n', "\r\n");
        assert_eq!(parse_pointer(crlf.as_bytes()).expect("CRLF 也要认"), parsed);

        let with_ext = format!(
            "version https://git-lfs.github.com/spec/v1\n\
             ext-0-foo abc\n\
             oid sha256:{SAMPLE_OID}\n\
             size 12\n"
        );
        let parsed = parse_pointer(with_ext.as_bytes()).expect("扩展行不挡解析");
        assert_eq!(parsed.size, 12);

        let upper = pointer_text(&SAMPLE_OID.to_uppercase(), 1);
        assert_eq!(
            parse_pointer(upper.as_bytes())
                .expect("大写十六进制也认")
                .oid,
            SAMPLE_OID,
            "统一落成小写，后面拼对象路径才不会对不上"
        );
    }

    #[test]
    fn anything_that_is_not_exactly_a_pointer_is_ignored() {
        for bad in [
            String::new(),
            "hello\n".to_string(),
            // 版本串不对：Git LFS 协议升级后旧格式不能再当指针
            format!("version https://git-lfs.example.com/spec/v1\noid sha256:{SAMPLE_OID}\nsize 3\n"),
            // 少 size
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{SAMPLE_OID}\n"),
            // oid 位数不足
            "version https://git-lfs.github.com/spec/v1\noid sha256:abcd\nsize 3\n".to_string(),
            // oid 不是十六进制
            format!(
                "version https://git-lfs.github.com/spec/v1\noid sha256:{}zz\nsize 3\n",
                &SAMPLE_OID[..62]
            ),
            // size 不是数字
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{SAMPLE_OID}\nsize 12MB\n"),
            // 多了一行规范之外的内容
            format!(
                "version https://git-lfs.github.com/spec/v1\noid sha256:{SAMPLE_OID}\nsize 3\n说明文字\n"
            ),
            // 超长内容不可能是指针
            format!("{}{}", pointer_text(SAMPLE_OID, 3), "x".repeat(MAX_POINTER_BYTES)),
        ] {
            assert!(
                parse_pointer(bad.as_bytes()).is_none(),
                "不该被认成指针：{bad:?}"
            );
        }
    }

    #[test]
    fn a_committed_pointer_is_reported_as_lfs_with_its_real_size() {
        let dir = repo();
        let repo_path = dir.path();
        // 不装 git-lfs 也能测试识别：指针只是一段被提交的普通文本
        fs::write(
            repo_path.join("photo.psd"),
            pointer_text(SAMPLE_OID, 8_388_608),
        )
        .expect("write");
        git_in(repo_path, &["add", "-A"]);
        git_in(repo_path, &["commit", "-q", "-m", "feat: 加一份设计稿"]);

        let entries = super::super::tree::list(repo_path, "HEAD").expect("读文件树");
        let entry = entries
            .iter()
            .find(|entry| entry.path == "photo.psd")
            .expect("文件要在树里");
        let info = entry.lfs.as_ref().expect("指针文件要被认出来");
        assert_eq!(info.oid, SAMPLE_OID);
        assert_eq!(info.size, 8_388_608);
        assert!(!info.downloaded, "对象目录里还没有这个对象");
        assert_eq!(
            entry.size,
            Some(8_388_608),
            "文件大小要读指针里的 size，而不是 130 字节的指针本身"
        );

        let content = super::super::tree::content(repo_path, "HEAD", "photo.psd").expect("读正文");
        assert!(content.lfs.is_some(), "正文入口也要给出 LFS 信息");
        assert!(content.text.is_none(), "指针文本不交给界面当正文");
        assert_eq!(content.size, 8_388_608);
        assert!(!content.binary, "指针本身是文本，二进制判定不该被它带偏");

        // 工作区里的文件还是指针（模拟对象没下载 / 没被 smudge）
        let worktree =
            super::super::tree::worktree_content(repo_path, "photo.psd").expect("读工作区文件");
        assert!(worktree.lfs.is_some(), "工作区里的指针也要认出来");
        assert_eq!(worktree.size, 8_388_608);

        let before = status(repo_path);
        assert!(before.uses_lfs);
        assert_eq!(before.tracked, 1);
        assert_eq!(before.missing, 1);

        // 把对象放进对象目录：本地就算齐全
        let object = repo_path
            .join(".git/lfs/objects")
            .join(&SAMPLE_OID[..2])
            .join(&SAMPLE_OID[2..4])
            .join(SAMPLE_OID);
        fs::create_dir_all(object.parent().expect("父目录")).expect("mkdir");
        fs::write(&object, b"x").expect("write");

        let after = status(repo_path);
        assert_eq!(after.missing, 0);
        let entries = super::super::tree::list(repo_path, "HEAD").expect("读文件树");
        assert!(entries[0].lfs.as_ref().expect("lfs").downloaded);
        let content = super::super::tree::content(repo_path, "HEAD", "photo.psd").expect("读正文");
        assert!(content.lfs.expect("lfs").downloaded);
    }

    #[test]
    fn short_text_files_are_not_mistaken_for_lfs() {
        let dir = repo();
        let repo_path = dir.path();
        fs::write(repo_path.join("notes.txt"), "version 1\nsize 10\n").expect("write");
        git_in(repo_path, &["add", "-A"]);
        git_in(repo_path, &["commit", "-q", "-m", "feat: 笔记"]);

        let entries = super::super::tree::list(repo_path, "HEAD").expect("读文件树");
        let entry = &entries[0];
        assert!(entry.lfs.is_none());
        assert_eq!(entry.size, Some(18), "普通文件大小仍是 blob 字节数");
        let content = super::super::tree::content(repo_path, "HEAD", "notes.txt").expect("读正文");
        assert!(content.lfs.is_none());
        assert_eq!(content.text.as_deref(), Some("version 1\nsize 10\n"));
    }

    #[test]
    fn lfs_tracking_rules_alone_count_as_using_lfs() {
        let dir = repo();
        fs::write(
            dir.path().join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )
        .expect("write");
        let got = status(dir.path());
        assert!(got.uses_lfs, "规则已经写下来就该提示仓库在用 LFS");
        assert_eq!(got.tracked, 0, "空仓库还没有任何受管文件");

        // 注释里提到 filter=lfs 不算
        fs::write(dir.path().join(".gitattributes"), "# *.bin filter=lfs\n").expect("write");
        assert!(!status(dir.path()).uses_lfs);
    }

    #[test]
    fn object_present_rejects_path_like_oids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = dir.path();
        assert!(!object_present(Some(storage), "../../etc/passwd"));
        assert!(!object_present(Some(storage), "abcd"));
        assert!(!object_present(None, SAMPLE_OID));
        assert!(!object_present(Some(storage), SAMPLE_OID));
    }

    #[test]
    fn pull_fetches_missing_objects_and_restores_the_worktree_file() {
        if !tool().installed {
            // 没装 git-lfs 的环境（比如精简 CI）跳过端到端用例；识别相关用例已经覆盖
            return;
        }
        let root = tempfile::tempdir().expect("tempdir");
        let origin = root.path().join("origin.git");
        git_in(
            root.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().expect("utf-8 路径"),
            ],
        );

        let src = root.path().join("src");
        fs::create_dir_all(&src).expect("mkdir");
        git_in(&src, &["init", "-q", "-b", "main", "."]);
        git_in(&src, &["config", "user.name", "测试者"]);
        git_in(&src, &["config", "user.email", "t@example.com"]);
        git_in(&src, &["config", "core.autocrlf", "false"]);
        git_in(&src, &["lfs", "install", "--local"]);
        git_in(&src, &["lfs", "track", "*.bin"]);
        let payload: Vec<u8> = (0..20_480u32).map(|i| (i % 251) as u8).collect();
        fs::write(src.join("big.bin"), &payload).expect("write");
        git_in(&src, &["add", "-A"]);
        git_in(&src, &["commit", "-q", "-m", "feat: 二进制"]);
        git_in(
            &src,
            &[
                "remote",
                "add",
                "origin",
                origin.to_str().expect("utf-8 路径"),
            ],
        );
        git_in(&src, &["push", "-q", "origin", "main"]);

        let clone = root.path().join("clone");
        let raw = origin.to_string_lossy().replace('\\', "/");
        let url = if raw.starts_with('/') {
            format!("file://{raw}")
        } else {
            format!("file:///{raw}")
        };
        git_in(
            root.path(),
            &["clone", "-q", &url, clone.to_str().expect("utf-8 路径")],
        );
        assert_eq!(fs::read(clone.join("big.bin")).expect("read"), payload);

        // 模拟「只有指针、没有对象」：把本地对象删干净，工作区文件写回指针文本
        let pointer = git_in(&clone, &["show", "HEAD:big.bin"]);
        assert!(
            parse_pointer(pointer.as_bytes()).is_some(),
            "提交里应是指针"
        );
        remove_files(&clone.join(".git/lfs/objects"));
        fs::write(clone.join("big.bin"), &pointer).expect("write pointer");

        let before = status(&clone);
        assert_eq!(before.tracked, 1);
        assert_eq!(before.missing, 1, "删掉对象后应报告缺失");

        let after = pull(&clone).expect("git lfs pull");
        assert_eq!(after.missing, 0, "拉取后本地对象应齐全");
        assert_eq!(
            fs::read(clone.join("big.bin")).expect("read"),
            payload,
            "工作区里的指针文件应被还原成真实内容"
        );
    }

    #[test]
    fn pair_from_diff_recognizes_pointer_changes() {
        let oid1 = "a".repeat(64);
        let oid2 = "b".repeat(64);
        let changed = format!(
            "diff --git a/big.bin b/big.bin\nindex 111..222 100644\n--- a/big.bin\n+++ b/big.bin\n@@ -1,3 +1,3 @@\n version https://git-lfs.github.com/spec/v1\n-oid sha256:{oid1}\n+oid sha256:{oid2}\n size 1024\n"
        );
        let (old, new) = pair_from_diff(&changed).expect("LFS 指针差异");
        assert_eq!(old.as_ref().expect("old").oid, oid1);
        assert_eq!(old.as_ref().expect("old").size, 1024);
        assert_eq!(new.as_ref().expect("new").oid, oid2);
        assert_eq!(new.as_ref().expect("new").size, 1024);

        let added = format!(
            "diff --git a/big.bin b/big.bin\nnew file mode 100644\n--- /dev/null\n+++ b/big.bin\n@@ -0,0 +1,3 @@\n+version https://git-lfs.github.com/spec/v1\n+oid sha256:{oid2}\n+size 2048\n"
        );
        let (old, new) = pair_from_diff(&added).expect("新增指针");
        assert!(old.is_none());
        assert_eq!(new.expect("new").size, 2048);
    }

    #[test]
    fn pair_from_diff_ignores_plain_text_and_identical_pointers() {
        let plain =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-hello\n+world\n";
        assert!(pair_from_diff(plain).is_none());

        let oid = "c".repeat(64);
        let same = format!(
            "diff --git a/big.bin b/big.bin\n--- a/big.bin\n+++ b/big.bin\n@@ -1,3 +1,3 @@\n version https://git-lfs.github.com/spec/v1\n oid sha256:{oid}\n-size 10\n+size 10\n"
        );
        assert!(pair_from_diff(&same).is_none());
    }

    fn remove_files(dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                remove_files(&path);
                let _ = fs::remove_dir(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
}
