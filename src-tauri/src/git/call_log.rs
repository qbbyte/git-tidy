use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 环形缓冲上限。日志只服务于"刚才发生了什么"，无限长没有意义。
pub const LIMIT: usize = 2000;
/// 单条记录里参数行与 stderr 的上限：防止一条 `show` 或一份长输出把内存撑起来。
const ARGS_CHARS: usize = 600;
const STDERR_CHARS: usize = 2000;

/// 一次 git 进程调用。界面上的"Git 日志"整张表就是它的队列。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    pub id: u64,
    /// Unix 毫秒
    pub at_ms: i64,
    /// 在哪个目录下跑的。`None` 表示不依赖仓库（如 `git --version`）
    pub cwd: Option<String>,
    /// 已脱敏、已截断的参数（不含开头的 `git`）
    pub args: String,
    pub duration_ms: i64,
    /// 被信号终止时没有退出码
    pub code: Option<i32>,
    pub success: bool,
    pub stderr: String,
}

/// 进程内共享。`Mutex::new(VecDeque::new())` 都是 const，不需要 OnceLock。
static CALLS: Mutex<VecDeque<Call>> = Mutex::new(VecDeque::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 一条正在执行的命令。`finish` / `failed` 二选一收尾，无论成败都会落一条。
pub struct Pending {
    id: u64,
    at_ms: i64,
    cwd: Option<String>,
    args: String,
    started: Instant,
}

/// 在命令真正跑起来之前取一个句柄。`on_line` 这类逐行回调不在日志范围内。
pub fn begin(cwd: Option<&Path>, args: &[&str]) -> Pending {
    Pending {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        at_ms: now_ms(),
        cwd: cwd.map(|path| path.display().to_string()),
        args: clip(&join(args), ARGS_CHARS),
        started: Instant::now(),
    }
}

impl Pending {
    /// 进程跑完了（不管成功还是非零退出）。
    pub fn finish(self, code: Option<i32>, success: bool, stderr: &str) {
        push(Call {
            id: self.id,
            at_ms: self.at_ms,
            cwd: self.cwd,
            args: self.args,
            duration_ms: self.started.elapsed().as_millis() as i64,
            code,
            success,
            // 先截断再脱敏：clone/fetch 的 stderr 可能有几十万字符，脱敏不该跑在全量上
            stderr: redact(&clip(stderr, STDERR_CHARS)),
        });
    }

    /// 连进程都没起来（git 不在 PATH、目录没了）。错误文本同样要脱敏。
    pub fn failed(self, message: &str) {
        self.finish(None, false, message);
    }
}

/// 比 `after` 新的记录，按时间升序。`limit` 取最新的一批，
/// 界面用上一批的最大 id 当游标，不会重复也不会漏（除非一次涌入超过 limit 条）。
pub fn since(after: u64, limit: usize) -> Vec<Call> {
    let Ok(calls) = CALLS.lock() else {
        return Vec::new();
    };
    let mut picked: Vec<&Call> = calls
        .iter()
        .rev()
        .filter(|call| call.id > after)
        .take(limit)
        .collect();
    picked.reverse();
    picked.into_iter().cloned().collect()
}

pub fn clear() {
    if let Ok(mut calls) = CALLS.lock() {
        calls.clear();
    }
}

fn push(call: Call) {
    // 锁中毒（别处 panic 在持锁期间）时宁可少一条日志，也不能让 git 调用跟着失败
    let Ok(mut calls) = CALLS.lock() else {
        return;
    };
    if calls.len() >= LIMIT {
        calls.pop_front();
    }
    calls.push_back(call);
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn join(args: &[&str]) -> String {
    args.iter()
        .map(|arg| {
            if arg.chars().any(char::is_whitespace) {
                format!("\"{arg}\"")
            } else {
                (*arg).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(chars).collect();
    out.push('…');
    out
}

/// 抹掉文本里的凭据后再展示。
///
/// 两处来源：URL 里的 `user:token@`（clone 的地址、git 报错里回显的地址），
/// 以及 `http.extraHeader` 这类参数里的 `Bearer <token>` / `Basic <base64>`。
/// 日志只在内存里，但界面上会给人看，凭据就不该出现。
pub fn redact(text: &str) -> String {
    redact_secrets(&redact_urls(text))
}

fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("://") {
        let split = pos + 3;
        out.push_str(&rest[..split]);
        let tail = &rest[split..];
        // authority 到第一个分隔符为止；`@` 只有落在这一段里才可能是凭据
        let end = tail
            .find(|c: char| {
                matches!(
                    c,
                    '/' | '?' | '#' | '\\' | '"' | '\'' | ' ' | '\t' | '\r' | '\n'
                )
            })
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str("***");
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn redact_secrets(text: &str) -> String {
    /// 凭据后面不会跟着标点或空白；`end` 也用来判断"这段到底算不算一个 token"
    const SHORTEST_TOKEN: usize = 8;

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((pos, prefix_len)) = find_secret(rest) {
        let token_start = pos + prefix_len;
        out.push_str(&rest[..token_start]);
        let tail = &rest[token_start..];
        let end = tail
            .find(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n' | '"' | '\'' | ',' | '}'))
            .unwrap_or(tail.len());
        // 太短的"token"是正文而不是凭据（`-m "basic setup"` 里的 setup）。
        // 原样留下并从它后面接着找，避免把提交信息改得面目全非。
        if end < SHORTEST_TOKEN {
            out.push_str(&tail[..end]);
            rest = &tail[end..];
            continue;
        }
        out.push_str("***");
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// 返回（前缀起点，前缀长度）。大小写不敏感，取靠前的那个。
fn find_secret(text: &str) -> Option<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    match (lower.find("bearer "), lower.find("basic ")) {
        (Some(a), Some(b)) if a <= b => Some((a, 7)),
        (Some(_), Some(b)) => Some((b, 6)),
        (Some(a), None) => Some((a, 7)),
        (None, Some(b)) => Some((b, 6)),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_are_joined_and_quoted_only_when_needed() {
        assert_eq!(
            join(&["commit", "-m", "feat: 有空格", "-q"]),
            "commit -m \"feat: 有空格\" -q"
        );
    }

    #[test]
    fn long_text_is_clipped_with_an_ellipsis() {
        assert_eq!(clip("abc", 5), "abc");
        assert_eq!(clip("abcdef", 3), "abc…");
    }

    #[test]
    fn url_credentials_are_redacted() {
        assert_eq!(
            redact("fatal: unable to access 'https://user:token@example.com/repo.git'"),
            "fatal: unable to access 'https://***@example.com/repo.git'"
        );
        // 只有分隔符之前那段算 authority：路径里的 @ 不能吃掉
        assert_eq!(
            redact("clone https://example.com/a@b"),
            "clone https://example.com/a@b"
        );
    }

    #[test]
    fn bearer_and_basic_tokens_are_redacted() {
        assert_eq!(
            redact("-c http.extraHeader=Authorization: Bearer abc.def.ghi"),
            "-c http.extraHeader=Authorization: Bearer ***"
        );
        assert_eq!(redact("Basic dXNlcjpwYXNz"), "Basic ***");
    }

    /// `basic setup` 这种正文不能被当成 Basic 凭据改掉
    #[test]
    fn short_words_after_the_prefix_are_left_alone() {
        assert_eq!(redact("-m \"basic setup\""), "-m \"basic setup\"");
    }

    #[test]
    fn a_trailing_prefix_does_not_loop_forever() {
        assert_eq!(redact("Authorization: Bearer "), "Authorization: Bearer ");
    }
}
