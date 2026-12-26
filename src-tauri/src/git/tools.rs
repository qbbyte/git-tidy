use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::error::GitError;

/// 外部工具集成：用外部编辑器打开仓库内文件，以及用 `git mergetool` 处理冲突文件。
///
/// 两条硬边界：
/// - **不经过 shell**：编辑器命令拆成独立 argv 后直接 `Command::spawn`，文件路径只是参数，
///   不会被当成命令片段解析；模板里除 `{file}` `{line}` `{col}` 外不做任何变量展开。
/// - **路径只能落在仓库内**：前端传的是仓库相对路径，这里拒绝绝对路径、`..` 与盘符前缀，
///   再由注册表解析出的仓库目录拼成绝对路径。
///
/// 这两个动作都不走 `write_guard`：编辑器打开是只读动作；mergetool 会由 git 自己把解好的
/// 文件标成已解决，失败时保留现场让用户继续处理，比套一层"失败就 reset --hard"安全。
pub fn open_in_editor(
    repo: &Path,
    rel_path: &str,
    line: Option<u32>,
    col: Option<u32>,
    template: &str,
) -> Result<String, GitError> {
    let template = template.trim();
    if template.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "还没有配置外部编辑器：到「设置 → 外部工具」里填写编辑器命令".into(),
        });
    }
    let file = repo_file(repo, rel_path)?;
    let line = line.unwrap_or(1).max(1);
    let col = col.unwrap_or(1).max(1);
    let argv = editor_argv(template, &file, line, col)?;
    let program = resolve_program(&argv[0], repo)?;
    Command::new(&program)
        .args(&argv[1..])
        .current_dir(repo)
        .spawn()
        .map_err(|err| {
            GitError::Internal(format!(
                "没能启动外部编辑器（{}）：{err}。请检查「设置 → 外部工具」里的命令与程序路径",
                program.display()
            ))
        })?;
    // 刻意不等编辑器退出：它开的是独立窗口，等它会把"打开"卡成一次长操作
    Ok(file.to_string_lossy().into_owned())
}

/// 用 `git mergetool` 处理一个冲突文件。
///
/// 固定带 `--no-prompt`：没有 TTY 的 GUI 进程被问"是否启动工具"只会卡住。
/// 工具名来自设置，留空则沿用仓库/全局的 `merge.tool`。
/// 这是一个会等到合并工具退出的同步调用（用户关掉工具后才返回），
/// 界面在调用期间保持 loading，回来后重读冲突清单与工作区。
pub fn run_mergetool(repo: &Path, rel_path: &str, tool: Option<&str>) -> Result<(), GitError> {
    // 只做路径形状校验，不要求文件此刻存在：改删/删改冲突里工作区那一侧可能已被删掉
    let _ = safe_relative(repo, rel_path)?;
    let args = mergetool_args(rel_path, tool)?;
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = crate::git::process::run(Some(repo), &arg_refs)?;
    if output.success {
        return Ok(());
    }
    Err(mergetool_failed(&output.stderr))
}

fn mergetool_args(rel_path: &str, tool: Option<&str>) -> Result<Vec<String>, GitError> {
    let file = rel_path.trim();
    if file.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "文件路径为空".into(),
        });
    }
    let mut args = vec!["mergetool".to_string(), "--no-prompt".to_string()];
    if let Some(tool) = tool.map(str::trim).filter(|name| !name.is_empty()) {
        if !is_safe_tool_name(tool) {
            return Err(GitError::InvalidArgument {
                detail: format!(
                    "合并工具名不合法：{tool}（只填 git mergetool 的工具名，如 vscode / meld / tortoisemerge）"
                ),
            });
        }
        args.push("--tool".to_string());
        args.push(tool.to_string());
    }
    args.push("--".to_string());
    args.push(file.to_string());
    Ok(args)
}

/// 工具名只收 git mergetool 认识的简单名字：字母数字与 `-` `_` `.`。
/// 它会被原样传给 git，限制字符集能避免把选项、路径或带空白的串误填进来。
fn is_safe_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// 没配置工具时 git 的 stderr 是一段带说明的文字；把它翻成用户能直接照做的提示，
/// 而不是让界面只丢一段英文。
fn mergetool_failed(stderr: &str) -> GitError {
    let lower = stderr.to_lowercase();
    let unconfigured = lower.contains("merge.tool")
        || lower.contains("no known merge tool")
        || lower.contains("cannot find merge tool")
        || lower.contains("not configured");
    if unconfigured {
        return GitError::Internal(format!(
            "没有可用的合并工具：请在「设置 → 外部工具」里填写工具名（如 vscode / meld），\
             或在本机 git 里配置 merge.tool。git 原话：{stderr}"
        ));
    }
    GitError::GitFailed {
        stderr: stderr.to_string(),
    }
}

/// 把仓库相对路径解析成仓库内的绝对路径。拒绝绝对路径、`..`、根与盘符前缀。
fn safe_relative(repo: &Path, rel_path: &str) -> Result<PathBuf, GitError> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "文件路径为空".into(),
        });
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(GitError::InvalidArgument {
            detail: format!("只接受仓库内的相对路径：{trimmed}"),
        });
    }
    for component in rel.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(GitError::InvalidArgument {
                    detail: format!("路径不能跳出仓库目录：{trimmed}"),
                });
            }
        }
    }
    Ok(repo.join(rel))
}

/// 外部编辑器打开的文件必须真实存在：打开一个不存在的路径，编辑器可能反过来新建一个
/// 删掉的文件，那比直接报"文件不存在"更意外。
fn repo_file(repo: &Path, rel_path: &str) -> Result<PathBuf, GitError> {
    let full = safe_relative(repo, rel_path)?;
    if !full.is_file() {
        return Err(GitError::InvalidArgument {
            detail: format!("文件不存在：{}", rel_path.trim()),
        });
    }
    Ok(full)
}

/// 把编辑器命令模板拆成 argv。支持单/双引号包住含空格的程序路径，**不处理反斜杠转义**
/// （Windows 路径里的 `\` 要原样保留）；引号没有闭合时直接报错，不猜用户想写什么。
fn split_template(template: &str) -> Result<Vec<String>, GitError> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    for ch in template.chars() {
        match quote {
            Some(open) => {
                if ch == open {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                c => {
                    current.push(c);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err(GitError::InvalidArgument {
            detail: "编辑器命令里的引号没有闭合".into(),
        });
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

fn editor_argv(template: &str, file: &Path, line: u32, col: u32) -> Result<Vec<String>, GitError> {
    let tokens = split_template(template)?;
    if tokens.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "编辑器命令是空的".into(),
        });
    }
    let file_text = file.to_string_lossy().into_owned();
    let line_text = line.to_string();
    let col_text = col.to_string();
    let mut has_file = false;
    let mut expanded = Vec::with_capacity(tokens.len() + 1);
    for token in tokens {
        let (value, used_file) = expand_token(&token, &file_text, &line_text, &col_text);
        has_file |= used_file;
        expanded.push(value);
    }
    // 模板只写了程序名（如 `code`）时把文件路径追加到最后，省得用户背占位符
    if !has_file {
        expanded.push(file_text);
    }
    Ok(expanded)
}

/// 单趟替换占位符：文件路径里即使带 `{line}` 这样的字面量，也不会被二次替换。
fn expand_token(token: &str, file: &str, line: &str, col: &str) -> (String, bool) {
    let mut out = String::with_capacity(token.len());
    let mut rest = token;
    let mut used_file = false;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        if let Some(after) = tail.strip_prefix("{file}") {
            out.push_str(file);
            used_file = true;
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{line}") {
            out.push_str(line);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{col}") {
            out.push_str(col);
            rest = after;
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    (out, used_file)
}

/// 解析要启动的程序。
///
/// Windows 上的麻烦：VS Code / Cursor 在 PATH 里放的是 `code.cmd` / `cursor.cmd` 包装脚本，
/// 而 `CreateProcess` 不能直接执行 `.cmd`（必须经 cmd.exe，那会把参数再解析一遍）。
/// 所以这里先找同名 `.exe`，找不到再顺着包装脚本往上找真正的 exe；实在找不到就给一条
/// 明确提示，让用户填 exe 路径，而不是悄悄退回 shell。
fn resolve_program(program: &str, repo: &Path) -> Result<PathBuf, GitError> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return Err(GitError::InvalidArgument {
            detail: "编辑器命令缺少程序名".into(),
        });
    }
    let direct = PathBuf::from(trimmed);

    #[cfg(windows)]
    {
        let has_separator = trimmed.contains('/') || trimmed.contains('\\');
        if has_separator || direct.is_absolute() {
            let candidate = if direct.is_absolute() {
                direct
            } else {
                repo.join(direct)
            };
            if is_shim(&candidate) {
                return resolve_shim_exe(&candidate);
            }
            return Ok(candidate);
        }
        // 裸命令名：先看 PATH 里的 <name>.exe；顺手记下第一个 .cmd/.bat 包装脚本
        let mut shim: Option<PathBuf> = None;
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                let exe = if has_known_extension(trimmed) {
                    dir.join(trimmed)
                } else {
                    dir.join(format!("{trimmed}.exe"))
                };
                if exe.is_file() {
                    if is_shim(&exe) {
                        shim.get_or_insert(exe);
                    } else {
                        return Ok(exe);
                    }
                }
                if shim.is_none() && !has_known_extension(trimmed) {
                    for ext in ["cmd", "bat"] {
                        let wrapper = dir.join(format!("{trimmed}.{ext}"));
                        if wrapper.is_file() {
                            shim = Some(wrapper);
                            break;
                        }
                    }
                }
            }
        }
        if let Some(wrapper) = shim {
            return resolve_shim_exe(&wrapper);
        }
        // 没找到：交回系统去报错（可能是绝对路径但不存在，或 PATH 之外的可执行文件）
        Ok(direct)
    }
    #[cfg(not(windows))]
    {
        let _ = repo;
        Ok(direct)
    }
}

#[cfg(windows)]
fn has_known_extension(name: &str) -> bool {
    let trimmed = name.trim();
    [".exe", ".cmd", ".bat"]
        .iter()
        .any(|ext| trimmed.len() > ext.len() && trimmed.to_ascii_lowercase().ends_with(ext))
}

#[cfg(windows)]
fn is_shim(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        .unwrap_or(false)
}

/// 顺着 `.cmd` 包装脚本往上找同名的 `.exe`（最多上溯三层）：
/// VS Code 是 `Microsoft VS Code/bin/code.cmd` → 上一层的 `Code.exe`；
/// Cursor 是 `cursor/resources/app/bin/cursor.cmd` → 上三层的 `Cursor.exe`。
/// Windows 文件系统大小写不敏感，这里按 ASCII 忽略大小写比对文件名。
#[cfg(windows)]
fn resolve_shim_exe(shim: &Path) -> Result<PathBuf, GitError> {
    let stem = shim.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if !stem.is_empty() {
        let wanted = format!("{stem}.exe");
        let mut dir = shim.parent();
        for _ in 0..3 {
            let Some(current) = dir else { break };
            if let Ok(entries) = std::fs::read_dir(current) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().eq_ignore_ascii_case(&wanted)
                        && entry.path().is_file()
                    {
                        return Ok(entry.path());
                    }
                }
            }
            dir = current.parent();
        }
    }
    Err(GitError::Internal(format!(
        "{} 是 .cmd/.bat 包装脚本，不能直接作为程序启动；请改成真正的 .exe 路径（例如 {}）",
        shim.display(),
        shim.with_file_name(format!("{stem}.exe")).display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quoted_program_path_with_spaces_is_one_argument() {
        let argv = split_template(
            r#""C:\Program Files\Microsoft VS Code\Code.exe" --goto {file}:{line}:{col}"#,
        )
        .expect("argv");
        assert_eq!(argv[0], r"C:\Program Files\Microsoft VS Code\Code.exe");
        assert_eq!(argv[1], "--goto");
        assert_eq!(argv[2], "{file}:{line}:{col}");
    }

    #[test]
    fn placeholders_are_filled_per_token_without_second_pass() {
        let file = Path::new("/repo/src/{line}.rs");
        let argv = editor_argv("code --goto {file}:{line}:{col}", file, 12, 3).expect("argv");
        assert_eq!(argv[0], "code");
        assert_eq!(argv[1], "--goto");
        // 文件路径里自带的 {line} 不能被二次替换成 12
        assert_eq!(argv[2], "/repo/src/{line}.rs:12:3");
    }

    #[test]
    fn the_file_is_appended_when_the_template_has_no_placeholder() {
        let file = Path::new("/repo/a.txt");
        let argv = editor_argv("code --wait", file, 1, 1).expect("argv");
        assert_eq!(argv, vec!["code", "--wait", "/repo/a.txt"]);
    }

    #[test]
    fn an_unclosed_quote_is_rejected() {
        let err = split_template("\"C:\\Program Files\\Code.exe --goto {file}");
        assert!(err.is_err(), "未闭合引号必须拒绝");
    }

    #[test]
    fn paths_escaping_the_repo_are_rejected() {
        let repo = Path::new("/repo");
        for bad in ["../secret.txt", "a/../../b.txt", "/etc/passwd", ""] {
            assert!(
                safe_relative(repo, bad).is_err(),
                "不应接受越界路径：{bad:?}"
            );
        }
        assert_eq!(
            safe_relative(repo, "src/main.rs").expect("合法相对路径"),
            repo.join("src/main.rs")
        );
    }

    #[test]
    fn opening_a_missing_file_explains_why() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = open_in_editor(dir.path(), "nope.txt", None, None, "code")
            .expect_err("文件不存在要报错");
        let text = format!("{err:?}");
        assert!(text.contains("文件不存在"), "{text}");
    }

    #[test]
    fn an_unconfigured_editor_is_a_clear_argument_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").expect("write");
        let err = open_in_editor(dir.path(), "a.txt", None, None, "   ").expect_err("要报未配置");
        let text = format!("{err:?}");
        assert!(text.contains("外部编辑器"), "{text}");
    }

    #[test]
    fn mergetool_always_uses_no_prompt_and_only_the_configured_tool() {
        assert_eq!(
            mergetool_args("src/a.txt", Some("vscode")).expect("args"),
            vec![
                "mergetool",
                "--no-prompt",
                "--tool",
                "vscode",
                "--",
                "src/a.txt"
            ]
        );
        assert_eq!(
            mergetool_args("src/a.txt", None).expect("args"),
            vec!["mergetool", "--no-prompt", "--", "src/a.txt"]
        );
        assert_eq!(
            mergetool_args("src/a.txt", Some("  ")).expect("args"),
            vec!["mergetool", "--no-prompt", "--", "src/a.txt"]
        );
    }

    #[test]
    fn a_tool_name_cannot_smuggle_an_option_or_command() {
        for bad in ["--no-prompt", "code --wait", "a&b", "x;y", "$(id)", "a/b"] {
            let err = mergetool_args("src/a.txt", Some(bad));
            assert!(err.is_err(), "工具名不该接受：{bad:?}");
        }
    }

    #[test]
    fn an_unconfigured_tool_turns_into_actionable_advice() {
        let stderr = "This message is displayed because 'merge.tool' is not configured.\n\
                      See 'git mergetool --tool-help' or 'git help config'.";
        let err = mergetool_failed(stderr);
        let text = format!("{err:?}");
        assert!(text.contains("设置 → 外部工具"), "{text}");
        assert!(text.contains("merge.tool"), "{text}");
    }

    #[test]
    fn other_mergetool_failures_keep_the_raw_stderr() {
        let err = mergetool_failed("fatal: could not read from interactive terminal");
        match err {
            GitError::GitFailed { stderr } => assert!(stderr.contains("interactive terminal")),
            other => panic!("应保留 git 原话，实际：{other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_cmd_wrapper_resolves_to_the_real_exe_next_to_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let install = dir.path().join("Microsoft VS Code");
        let bin = install.join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::write(install.join("Code.exe"), b"").expect("exe");
        let shim = bin.join("code.cmd");
        std::fs::write(&shim, b"@echo off").expect("shim");

        let resolved = resolve_shim_exe(&shim).expect("应找到上一层的 Code.exe");
        assert_eq!(
            resolved.file_name().and_then(|n| n.to_str()),
            Some("Code.exe")
        );
        assert_eq!(resolved.parent(), Some(install.as_path()));
    }

    #[cfg(windows)]
    #[test]
    fn a_wrapper_without_an_exe_asks_for_the_exe_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shim = dir.path().join("weird.cmd");
        std::fs::write(&shim, b"@echo off").expect("shim");
        let err = resolve_shim_exe(&shim).expect_err("找不到 exe 要报错");
        let text = format!("{err:?}");
        assert!(text.contains(".exe"), "{text}");
    }

    fn git(repo: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git 应可用")
    }

    fn git_ok(repo: &Path, args: &[&str]) {
        let out = git(repo, args);
        assert!(
            out.status.success(),
            "git {args:?} 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// 端到端锁一次 `run_mergetool` 的调用形状：`--no-prompt --tool fake -- <file>`
    /// 必须能被真实 git 接受，并把解决后的文件标成已解决。
    /// 假工具用 `cp "$LOCAL" "$MERGED"`，不依赖本机装没装图形合并工具。
    #[test]
    fn mergetool_resolves_and_marks_the_conflicting_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        git_ok(repo, &["init", "-q", "-b", "main", "."]);
        git_ok(repo, &["config", "user.email", "t@example.com"]);
        git_ok(repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("f.txt"), "a\nb\n").expect("write");
        git_ok(repo, &["add", "f.txt"]);
        git_ok(repo, &["commit", "-qm", "init"]);
        git_ok(repo, &["checkout", "-qb", "side"]);
        std::fs::write(repo.join("f.txt"), "a\ntheirs\n").expect("write");
        git_ok(repo, &["commit", "-qam", "side"]);
        git_ok(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("f.txt"), "a\nours\n").expect("write");
        git_ok(repo, &["commit", "-qam", "main"]);
        let merge = git(repo, &["merge", "side"]);
        assert!(!merge.status.success(), "这一步应当产生冲突");

        git_ok(
            repo,
            &["config", "mergetool.fake.cmd", "cp \"$LOCAL\" \"$MERGED\""],
        );
        git_ok(repo, &["config", "mergetool.fake.trustExitCode", "true"]);

        run_mergetool(repo, "f.txt", Some("fake")).expect("mergetool 应能跑通");
        let status = git(repo, &["status", "--porcelain"]);
        let text = String::from_utf8_lossy(&status.stdout);
        assert!(!text.contains("UU"), "冲突应已解决：{text}");
        let content = std::fs::read_to_string(repo.join("f.txt")).expect("read");
        assert!(content.contains("ours"), "假工具采的是本地一侧：{content}");
    }
}
