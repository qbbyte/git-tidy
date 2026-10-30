use std::path::Path;

use serde::Serialize;

use super::process;
use crate::error::GitError;

/// 搜索范围。对应 LazyGit 的 grep 面板：默认搜工作区（tracked 文件的内容，
/// 含已暂存与未暂存的改动），也能指定某次提交或索引。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GrepScope {
    /// 工作区 tracked 文件（git grep 默认行为）
    Worktree,
    /// 索引（git grep --cached）
    Index,
    /// 某个提交 / 分支 / tag（git grep <rev>）
    Rev,
}

/// 一条匹配在文件内的相对位置
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepLine {
    pub line: u32,
    pub column: u32,
    pub text: String,
}

/// 一个文件的所有命中
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepFile {
    pub path: String,
    pub hits: Vec<GrepLine>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepResult {
    pub files: Vec<GrepFile>,
    /// 命中数超过上限被截断（避免超大仓库卡死 UI）
    pub truncated: bool,
}

/// 单仓库最多保留的命中数。超过就停止解析并标记 truncated。
const MAX_HITS: usize = 5000;

/// 在仓库里搜代码内容。
///
/// 用 `git grep -z --null -n --column`：`-z` 让多条命中之间用 NUL 分隔，`--null` 让
/// 文件名与 `行:列:文本` 之间也用 NUL（文件名可含空格/冒号）。无匹配时 git grep
/// 退出码为 1 且 stderr 为空，要当成"零结果"而不是错误。
pub fn search(
    repo: &Path,
    pattern: &str,
    ignore_case: bool,
    fixed: bool,
    scope: GrepScope,
    rev: Option<&str>,
    path_filter: Option<&str>,
) -> Result<GrepResult, GitError> {
    let mut args: Vec<String> = vec![
        "grep".to_string(),
        "-z".to_string(),
        "--null".to_string(),
        "-n".to_string(),
        "-I".to_string(), // 跳过二进制
        "--column".to_string(),
    ];
    if ignore_case {
        args.push("-i".to_string());
    }
    if fixed {
        args.push("-F".to_string());
    }
    // --cached 只在搜索引时加；工作区/指定提交不需要
    if let GrepScope::Index = scope {
        args.push("--cached".to_string());
    }
    // git grep 语法：pattern 必须在前，rev/pathspec 在后
    args.push(pattern.to_string());
    if let GrepScope::Rev = scope {
        // 前端已校验 rev 非空，这里再兜一层：为空就退化成工作区搜索
        if let Some(rev) = rev {
            args.push(rev.to_string());
        }
    }
    if let Some(filter) = path_filter {
        args.push("--".to_string());
        args.push(filter.to_string());
    }

    let argv = process::strs(&args);
    let out = process::run(Some(repo), &argv)?;
    if !out.success {
        // git grep 没匹配到任何东西时退出码 1 且 stderr 为空，这是正常零结果
        if out.stderr.trim().is_empty() {
            return Ok(GrepResult {
                files: Vec::new(),
                truncated: false,
            });
        }
        return Err(GitError::GitFailed {
            stderr: out.stderr,
        });
    }

    parse(&out.stdout)
}

/// 把 `git grep -z --null` 的输出收成按文件分组的命中。
///
/// `-z` 模式下 git grep 把每个字段（文件名 / 行号 / 列号 / 文本）都用 NUL 分隔，
/// 而**多条命中之间用换行 `\n` 分隔**。所以一条记录长这样：
///
/// ```text
/// path\0line\0col\0text\npath\0line\0col\0text\n...
/// ```
///
/// 文本本身不含换行（一行就是一行），所以按 `\n` 切出每条记录、再按 `\0` 切出四段，
/// 文件名可含空格/冒号也不受影响。
fn parse(raw: &str) -> Result<GrepResult, GitError> {
    let mut files: Vec<GrepFile> = Vec::new();
    let mut truncated = false;
    let mut total: usize = 0;

    for record in raw.split('\n') {
        if record.is_empty() {
            continue;
        }
        let fields: Vec<&str> = record.split('\u{0}').collect();
        // 期望四段：path / line / col / text（文本理论上不含 NUL）
        if fields.len() < 4 {
            return Err(GitError::ParseFailure {
                snippet: process::snippet(record),
            });
        }
        let path = fields[0];
        let line_no: u32 = fields[1]
            .parse()
            .map_err(|_| GitError::ParseFailure {
                snippet: process::snippet(record),
            })?;
        let col_no: u32 = fields[2]
            .parse()
            .map_err(|_| GitError::ParseFailure {
                snippet: process::snippet(record),
            })?;
        // 第 4 段起都是文本；正常只有一段，合并以防万一
        let text = fields[3..].join("\u{0}");

        let file = match files.iter_mut().find(|f| f.path == path) {
            Some(f) => f,
            None => {
                files.push(GrepFile {
                    path: path.to_string(),
                    hits: Vec::new(),
                });
                files.last_mut().unwrap()
            }
        };
        file.hits.push(GrepLine {
            line: line_no,
            column: col_no,
            text,
        });
        total += 1;
        if total >= MAX_HITS {
            truncated = true;
            break;
        }
    }

    Ok(GrepResult { files, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        process::run(Some(dir.path()), &["init", "-q", "-b", "main", "."]).expect("init");
        process::run(Some(dir.path()), &["config", "user.name", "t"]).expect("config");
        process::run(Some(dir.path()), &["config", "user.email", "t@example.com"]).expect("config");
        dir
    }

    fn write(dir: &Path, path: &str, content: &str) {
        fs::write(dir.join(path), content).expect("write");
        process::run(Some(dir), &["add", path]).expect("add");
    }

    fn commit(dir: &Path, msg: &str) {
        process::run(Some(dir), &["commit", "-q", "-m", msg]).expect("commit");
    }

    #[test]
    fn finds_a_match_in_the_worktree() {
        let dir = repo();
        write(&dir.path(), "a.rs", "fn main() {}\nhello_world();\n");
        commit(&dir.path(), "feat: a");

        let result = search(
            &dir.path(),
            "hello",
            false,
            false,
            GrepScope::Worktree,
            None,
            None,
        )
        .expect("search");
        assert!(!result.files.is_empty());
        assert_eq!(result.files[0].path, "a.rs");
        assert_eq!(result.files[0].hits[0].line, 2);
        let text = &result.files[0].hits[0].text;
        assert!(text.contains("hello_world"), "text = {text}");
    }

    #[test]
    fn no_match_is_an_empty_result_not_an_error() {
        let dir = repo();
        write(&dir.path(), "a.rs", "nothing here\n");
        commit(&dir.path(), "feat: a");

        let result = search(
            &dir.path(),
            "definitely_not_present_xyz",
            false,
            false,
            GrepScope::Worktree,
            None,
            None,
        )
        .expect("search");
        assert!(result.files.is_empty());
        assert!(!result.truncated);
    }

    #[test]
    fn fixed_string_matches_literally() {
        let dir = repo();
        write(&dir.path(), "a.rs", "a + b == c\n");
        commit(&dir.path(), "feat: a");

        // "-" 在默认 regex 里是区间符，单独出现会让 git grep 报错；-F 下按字面量匹配
        let with_fixed = search(
            &dir.path(),
            "a + b",
            false,
            true,
            GrepScope::Worktree,
            None,
            None,
        )
        .expect("search");
        assert!(!with_fixed.files.is_empty(), "字面量搜索应命中");
    }

    #[test]
    fn searches_a_specific_revision() {
        let dir = repo();
        write(&dir.path(), "a.rs", "version_one\n");
        commit(&dir.path(), "feat: v1");
        write(&dir.path(), "a.rs", "version_two\n");
        commit(&dir.path(), "feat: v2");

        let at_v1 = search(
            &dir.path(),
            "version_one",
            false,
            false,
            GrepScope::Rev,
            Some("HEAD~1"),
            None,
        )
        .expect("search");
        assert!(!at_v1.files.is_empty(), "旧版本里应有 version_one");

        let missing_in_v1 = search(
            &dir.path(),
            "version_two",
            false,
            false,
            GrepScope::Rev,
            Some("HEAD~1"),
            None,
        )
        .expect("search");
        assert!(
            missing_in_v1.files.is_empty(),
            "旧版本里不应有 version_two"
        );
    }

    #[test]
    fn path_filter_limits_which_files_are_searched() {
        let dir = repo();
        write(&dir.path(), "a.rs", "target_token\n");
        write(&dir.path(), "b.txt", "target_token\n");
        commit(&dir.path(), "feat: a");

        let only_rs = search(
            &dir.path(),
            "target_token",
            false,
            false,
            GrepScope::Worktree,
            None,
            Some("*.rs"),
        )
        .expect("search");
        assert_eq!(only_rs.files.len(), 1, "pathspec 应只命中 a.rs");
        assert_eq!(only_rs.files[0].path, "a.rs");
    }
}
