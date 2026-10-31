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
    /// 进程还在跑。为 `true` 时 `duration_ms`/`code`/`success` 都还是占位值，
    /// `stderr` 是已经收到的那部分（只有流式调用边收边写，普通调用要等进程结束）。
    pub running: bool,
}

/// 进程内共享。`Mutex::new(VecDeque::new())` 都是 const，不需要 OnceLock。
static CALLS: Mutex<VecDeque<Call>> = Mutex::new(VecDeque::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 一条正在执行的命令。`finish` / `failed` 二选一收尾，无论成败都会留下一条完整的。
pub struct Pending {
    id: u64,
    at_ms: i64,
    cwd: Option<String>,
    args: String,
    started: Instant,
}

/// 在命令真正跑起来之前取一个句柄，并**立刻**往日志里落一条"进行中"。
/// 开跑就落是这一版的关键：诊断要看的是"现在正卡在哪条命令上"，等它跑完才出现就晚了。
pub fn begin(cwd: Option<&Path>, args: &[&str]) -> Pending {
    let pending = Pending {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        at_ms: now_ms(),
        cwd: cwd.map(|path| path.display().to_string()),
        args: clip(&join(args), ARGS_CHARS),
        started: Instant::now(),
    };
    push(Call {
        id: pending.id,
        at_ms: pending.at_ms,
        cwd: pending.cwd.clone(),
        args: pending.args.clone(),
        duration_ms: 0,
        code: None,
        success: false,
        stderr: String::new(),
        running: true,
    });
    pending
}

impl Pending {
    /// 进程跑完了（不管成功还是非零退出）。就地改掉 `begin` 那条，不另起一行。
    pub fn finish(self, code: Option<i32>, success: bool, stderr: &str) {
        let duration_ms = self.started.elapsed().as_millis() as i64;
        // 先截断再脱敏：clone/fetch 的 stderr 可能有几十万字符，脱敏不该跑在全量上
        let stderr = redact(&clip(stderr, STDERR_CHARS));
        let done = update(self.id, |call| {
            call.duration_ms = duration_ms;
            call.code = code;
            call.success = success;
            call.stderr.clone_from(&stderr);
            call.running = false;
        });
        if done {
            return;
        }
        // 找不到只有一种可能：这一条跑到一半被环形缓冲挤出去了。补一条完整的收尾，
        // 至少"这事发生过、结果如何"留了痕，不必为了它把缓冲上限调大。
        push(Call {
            id: self.id,
            at_ms: self.at_ms,
            cwd: self.cwd,
            args: self.args,
            duration_ms,
            code,
            success,
            stderr,
            running: false,
        });
    }

    /// 连进程都没起来（git 不在 PATH、目录没了）。错误文本同样要脱敏。
    pub fn failed(self, message: &str) {
        self.finish(None, false, message);
    }

    /// 流式调用每收到一行 stderr 就补进那一条"进行中"的记录，抽屉里能看着它长出来。
    /// 逐行先脱敏再入库：这一份是直接给人看的，不能等收尾时才洗。
    pub fn line(&self, text: &str) {
        let Ok(mut calls) = CALLS.lock() else {
            return;
        };
        let Some(call) = calls
            .iter_mut()
            .rev()
            .find(|call| call.id == self.id && call.running)
        else {
            return;
        };
        // 收满就停：收尾那次会用完整的 stderr（同样截到这么多）覆盖，中间不必越攒越多
        if call.stderr.chars().count() >= STDERR_CHARS {
            return;
        }
        call.stderr.push_str(&redact(text));
        call.stderr.push('\n');
    }
}

/// 比 `after` 新的记录，加上一条**还没跑完**的老记录，按时间升序。
///
/// 游标语义从"纯追加"变成了"新记录 + 在途记录"：进行中的行 id 不再变、内容一直在变，
/// 只按 `id > after` 过滤的话前端永远收不到它的收尾那一版，界面就停在一条假"进行中"上。
/// 所以调用方的游标只能越过**已经跑完**的行（`running` 为 false 的最大 id）。
/// `limit` 取最新的一批，不会漏（除非一次涌入超过 limit 条）。
pub fn since(after: u64, limit: usize) -> Vec<Call> {
    let Ok(calls) = CALLS.lock() else {
        return Vec::new();
    };
    let mut picked: Vec<&Call> = calls
        .iter()
        .rev()
        .filter(|call| call.id > after || call.running)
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

/// 按 id 就地改那一条。找到返回 `true`。
/// 从尾部找：正在跑的那条几乎一定在末尾，翻到尾部的概率远高于头部。
fn update(id: u64, change: impl FnOnce(&mut Call)) -> bool {
    let Ok(mut calls) = CALLS.lock() else {
        return false;
    };
    match calls.iter_mut().rev().find(|call| call.id == id) {
        Some(call) => {
            change(call);
            true
        }
        None => false,
    }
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

    // 下面四条测的是"进行中"那套契约。别的测试（包括 process.rs 里真跑 git 的那些）
    // 会和它们并发写同一份全局缓冲，所以一律按自己那条的 id 挑，不断言全局条数。

    /// 命令一开跑就该在日志里出现，哪怕还没有结果——诊断问的正是"现在卡在哪条上"
    #[test]
    fn a_running_command_is_already_in_the_log() {
        let call = begin(None, &["fetch", "origin"]);
        let mine: Vec<Call> = since(0, LIMIT)
            .into_iter()
            .filter(|item| item.id == call.id)
            .collect();
        assert_eq!(mine.len(), 1, "开跑落一条就够，收尾时不该另起一行");
        assert!(mine[0].running);
        assert_eq!(mine[0].args, "fetch origin", "命令行要立刻可读，不能等跑完");
        call.finish(Some(0), true, "");
    }

    #[test]
    fn finishing_rewrites_that_row_instead_of_appending() {
        let call = begin(None, &["push", "origin"]);
        let id = call.id;
        call.line("error: failed to push some refs");
        call.finish(Some(1), false, "error: failed to push some refs");

        let mine: Vec<Call> = since(0, LIMIT)
            .into_iter()
            .filter(|item| item.id == id)
            .collect();
        assert_eq!(mine.len(), 1, "收尾是改那一行，不是再来一行");
        assert!(!mine[0].running);
        assert_eq!(mine[0].code, Some(1));
        assert!(!mine[0].success);
        assert_eq!(mine[0].stderr, "error: failed to push some refs");
    }

    /// 界面把游标停在"已收尾的最大 id"，所以还在跑的那条得越过游标再给一次，
    /// 否则它只会以"进行中"的样子出现一次，之后永远停在假进行中。
    #[test]
    fn a_running_row_is_handed_out_again_after_the_cursor() {
        let running = begin(None, &["clone", "https://example.com/a"]);
        let running_id = running.id;
        let later = begin(None, &["status"]);
        let later_id = later.id;
        later.finish(Some(0), true, "");

        let back = since(later_id, LIMIT);
        assert!(
            back.iter().any(|item| item.id == running_id && item.running),
            "比游标老、但还在跑的那条必须再出现一次"
        );
        running.finish(Some(0), true, "");
    }

    #[test]
    fn lines_seen_while_running_show_up_right_away() {
        let call = begin(None, &["fetch"]);
        call.line("remote: Bearer abcdefghijkl");
        let shown = since(0, LIMIT)
            .into_iter()
            .find(|item| item.id == call.id)
            .expect("在途的那一条");
        assert_eq!(
            shown.stderr, "remote: Bearer ***\n",
            "逐行也要先脱敏：这一份是直接给人看的"
        );
        call.finish(Some(0), true, "");
    }
}
