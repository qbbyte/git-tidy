//! 远程操作走哪把 ssh 钥匙。
//!
//! 两种来源：
//! - `System`（默认）：什么都不做，git 用它自己那套——`~/.ssh/config`、`ssh-agent`
//!   里已加载的键、Windows 的 OpenSSH Authentication Agent，全都不受影响；
//! - `Key`：把 `GIT_SSH_COMMAND` 注入每一次 git 调用，只指定私钥文件。
//!
//! **为什么能在这一层做**：所有 git 进程都从 `process::build` 出去，那里是唯一的装配点，
//! 加一个环境变量就够，不必去改仓库的 `.git/config`（`core.sshCommand` 会写进仓库，
//! 换台机器、换个人就带着别人的路径走，那是错误的边界）。
//!
//! 三个选项不是随手加的，各自挡一类"设置完却用不了"：
//! - `IdentitiesOnly=yes`：不指定的话 ssh 会先把 agent 里的键挨个试一遍，
//!   选中哪把钥匙取决于运气，而不是用户挑的那个文件；
//! - `StrictHostKeyChecking=accept-new`：GUI 进程里没有终端，首次连接遇到
//!   "Are you sure you want to continue connecting?" 会直接失败；accept-new 只放行
//!   首次连接，之后指纹变了照样拒绝——比 `no` 安全，比 `yes` 可用；
//! - `BatchMode=yes`：口令、密码、主机确认一律不再交互，直接把失败原因写进 stderr，
//!   而不是挂在那里等一个永远不会来的输入。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::RwLock;

use crate::error::GitError;
use crate::store::prefs::{SshAuth, SshConfig};

/// 当前生效的 `GIT_SSH_COMMAND`。`None` = 走系统那套。
///
/// 用静态变量而不是把 `Prefs` 传进 `process`：`process` 是叶子模块，让它依赖整套
/// 偏好存储会把"起一个 git 进程"和"读设置文件"绑死。设置变更时由命令层刷新一次。
static CURRENT: RwLock<Option<String>> = RwLock::new(None);

/// 由偏好算出要注入的命令行。返回 `None` 表示"别管，交给系统"。
///
/// 路径用双引号包住：Windows 的 `C:\Users\张三\AppData\...` 里既有空格也可能有非 ASCII，
/// git 会对 `GIT_SSH_COMMAND` 再切一次词，不包引号就会被切成两段。
pub fn command_for(ssh: &SshConfig) -> Option<String> {
    if ssh.auth != SshAuth::Key {
        return None;
    }
    let key = ssh.key_path.trim();
    if key.is_empty() {
        return None;
    }
    Some(format!(
        "ssh -i \"{key}\" -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new -o BatchMode=yes"
    ))
}

/// 设置变更后刷新一次，之后新起的 git 进程就按新的来。
pub fn apply(ssh: &SshConfig) {
    let next = command_for(ssh);
    if let Ok(mut guard) = CURRENT.write() {
        *guard = next;
    }
}

/// 读当前值。每个 git 进程装配时读一次，是个 `RwLock` 读，代价可以忽略。
pub fn current() -> Option<String> {
    CURRENT.read().ok().and_then(|guard| guard.clone())
}

/// 一次连通性探测的结果。设置页拿它显示"到底能不能用"。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Probe {
    pub ok: bool,
    /// 给人看的一句话：成功是 `Hi qbbyte! You've successfully authenticated...`，
    /// 失败是 ssh 自己那行原因（`Permission denied (publickey)` 之类）
    pub message: String,
    pub duration_ms: i64,
    /// ssh 的退出码。GitHub 认证成功也返回 1（它不提供 shell），所以不能只看码
    pub code: Option<i32>,
}

/// 用**当前配置**连一次远端，只做认证，不碰任何仓库。
///
/// 走的是真正的 `ssh` 可执行文件而不是 `git ls-remote`：探测要回答的是"钥匙能不能用"，
/// 而 `ls-remote` 会把"仓库不存在""分支被删"也混进同一个失败里。
pub fn probe(ssh: &SshConfig, host: &str) -> Probe {
    let host = crate::store::prefs::normalize_host(host);
    let host = host.as_str();

    let mut cmd = Command::new("ssh");
    cmd.arg("-T")
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new")
        .arg("-o")
        .arg("ConnectTimeout=10")
        .stdin(Stdio::null());
    if ssh.auth == SshAuth::Key {
        let key = ssh.key_path.trim();
        if !key.is_empty() {
            cmd.arg("-i").arg(key).arg("-o").arg("IdentitiesOnly=yes");
        }
    }
    cmd.arg(format!("git@{host}"));

    let started = std::time::Instant::now();
    let output = match cmd.output() {
        Ok(output) => output,
        Err(err) => {
            return Probe {
                ok: false,
                message: format!(
                "起不来 ssh 进程：{err}。系统里要能直接跑 ssh（Windows 自带的 OpenSSH 客户端就够）"
            ),
                duration_ms: started.elapsed().as_millis() as i64,
                code: None,
            }
        }
    };
    let duration_ms = started.elapsed().as_millis() as i64;
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    // GitHub / Gitee 认证成功时退出码是 1，只认 "successfully authenticated" 这句话
    let ok =
        output.status.success() || stderr.to_lowercase().contains("successfully authenticated");
    Probe {
        ok,
        message: if stderr.is_empty() {
            String::from("连接成功，但没有返回内容")
        } else {
            stderr
        },
        duration_ms,
        code: output.status.code(),
    }
}

// ---------------------------------------------------------------- 本机 ssh config

/// 受管块的起止标记。用显眼的 `>>>` / `<<<`：写进用户自己的文件，得一眼能看出来
/// 哪几行不是他写的。也能在文件里搜到、手工删掉，不依赖本应用。
pub const BLOCK_BEGIN: &str = "# >>> git-tidy managed >>>";
pub const BLOCK_END: &str = "# <<< git-tidy managed <<<";

/// 本机 ssh 配置文件的位置。Windows 上是 `%USERPROFILE%\.ssh\config`，
/// 其余平台是 `$HOME/.ssh/config`——都跟 ssh 自己找的是同一个文件。
pub fn config_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    Some(home.join(".ssh").join("config"))
}

/// 这一块该长什么样。
///
/// 只写 `Host` 一个段：`IdentityFile` 与 `IdentitiesOnly` 挂在它下面，作用范围就是
/// 这一个主机。写 `git config --global core.sshCommand` 是另一回事——那是一串参数
/// 顶掉所有主机、所有仓库，gitee 与公司 GitLab 用别的钥匙的立刻就废了。
pub fn render_block(host: &str, key_path: &str) -> String {
    format!(
        "{BLOCK_BEGIN}\nHost {host}\n    HostName {host}\n    IdentityFile \"{key_path}\"\n    IdentitiesOnly yes\n{BLOCK_END}\n"
    )
}

/// 把受管块从文件内容里摘掉，其余内容一个字节都不动。
///
/// 标记不全（只有开头没有结尾，或者压根没有）时**原样返回**：那种文件不是本应用写的，
/// 猜着删会删掉用户手写的东西，不如什么都不做。
pub fn strip_block(existing: &str) -> String {
    let Some(begin) = existing.find(BLOCK_BEGIN) else {
        return existing.to_string();
    };
    let Some(rel_end) = existing[begin..].find(BLOCK_END) else {
        return existing.to_string();
    };
    let end = begin + rel_end + BLOCK_END.len();
    let mut head = existing[..begin].to_string();
    let mut tail = existing[end..].to_string();
    // 吃完结尾标记后面那一行的换行，避免留下一个孤零零的空行
    if let Some(rest) = tail.strip_prefix("\r\n") {
        tail = rest.to_string();
    } else if let Some(rest) = tail.strip_prefix('\n') {
        tail = rest.to_string();
    }
    // 块两侧各留一个空行会让反复开关越攒越多，收成"有内容就一个空行"
    let head_has = !head.trim().is_empty();
    let tail_has = !tail.trim().is_empty();
    if head_has && tail_has {
        head = format!("{}\n\n", head.trim_end());
        tail = tail.trim_start().to_string();
    } else if head_has {
        head = format!("{}\n", head.trim_end());
        tail.clear();
    } else {
        head.clear();
        tail = tail.trim_start().to_string();
    }
    format!("{head}{tail}")
}

/// 写入或更新受管块。重复调用结果一致（幂等），所以"改主机名""换私钥"都走这一个。
///
/// **写在文件最前面**，不是末尾：ssh 对同一个参数取"第一个匹配到的值"，文件里如果另有
/// 一段 `Host github.com` 写了别的 `IdentityFile`，排在它后面就等于没生效。放在最前面
/// 才能保证"设置里选的钥匙就是真正用的那把"，而撤销时整块拿走，文件又变回原样。
pub fn upsert_block(existing: &str, host: &str, key_path: &str) -> String {
    let base = strip_block(existing);
    let mut out = render_block(host, key_path);
    if !base.trim().is_empty() {
        out.push('\n');
        out.push_str(base.trim_start_matches(['\r', '\n']));
    }
    out
}

/// 按偏好把本机 `~/.ssh/config` 对齐一次。
///
/// 返回改动的文件路径（没动到文件时也返回，界面要显示"写在哪"）。失败只在真的写不进去时
/// 才报错——读不到文件按空文件处理，那是"还没建过这份配置"，不是错误。
pub fn sync_system(ssh: &SshConfig) -> Result<Option<PathBuf>, GitError> {
    let Some(path) = config_path() else {
        return Ok(None);
    };
    sync_to(&path, ssh)?;
    Ok(Some(path))
}

/// `sync_system` 的实现，路径作为参数传进来——测试要能指到临时文件上，
/// 而不是去动测试机自己的 `~/.ssh/config`。
///
/// 返回值是"这次有没有真的改文件"。不需要改就不写：一个字节没变的文件不值得
/// 触发一次 rename，也让"只是打开设置页"不至于摸到用户的磁盘。
pub fn sync_to(path: &Path, ssh: &SshConfig) -> Result<bool, GitError> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let wanted = (ssh.auth == SshAuth::Key && ssh.sync_system && !ssh.key_path.trim().is_empty())
        .then(|| (ssh.host_or_default(), ssh.key_path.trim().to_string()));
    let next = match wanted {
        Some((host, key)) => upsert_block(&existing, &host, &key),
        None => strip_block(&existing),
    };
    if next == existing {
        return Ok(false);
    }
    write_atomic(path, &next)?;
    Ok(true)
}

/// 同目录临时文件 + rename：写到一半断电不会留下半份 ssh 配置，而这份文件坏了
/// 会让所有 ssh 连接一起出问题。
fn write_atomic(path: &Path, body: &str) -> Result<(), GitError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|err| GitError::Internal(format!("无法创建 {}：{err}", dir.display())))?;
    }
    let temp = path.with_extension("git-tidy.tmp");
    std::fs::write(&temp, body)
        .map_err(|err| GitError::Internal(format!("无法写入 {}：{err}", temp.display())))?;
    std::fs::rename(&temp, path)
        .map_err(|err| GitError::Internal(format!("无法保存 {}：{err}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(path: &str) -> SshConfig {
        SshConfig {
            auth: SshAuth::Key,
            key_path: path.to_string(),
            ..SshConfig::default()
        }
    }

    #[test]
    fn system_auth_injects_nothing() {
        assert_eq!(command_for(&SshConfig::default()), None);
        assert_eq!(
            command_for(&SshConfig {
                auth: SshAuth::System,
                key_path: "C:\\Users\\qb\\.ssh\\id_ed25519".into(),
                ..SshConfig::default()
            }),
            None,
            "选了系统方式就不该再塞私钥，哪怕路径还留着"
        );
    }

    #[test]
    fn a_key_path_becomes_a_guarded_command() {
        let cmd = command_for(&key("C:\\Users\\qb a\\.ssh\\id_ed25519")).expect("要有命令");
        assert!(
            cmd.contains("\"C:\\Users\\qb a\\.ssh\\id_ed25519\""),
            "路径要带引号：{cmd}"
        );
        assert!(cmd.contains("IdentitiesOnly=yes"), "只认这一把钥匙：{cmd}");
        assert!(
            cmd.contains("StrictHostKeyChecking=accept-new"),
            "首次连接要能过：{cmd}"
        );
        assert!(cmd.contains("BatchMode=yes"), "不能挂在交互提示上：{cmd}");
    }

    #[test]
    fn an_empty_path_falls_back_to_the_system() {
        assert_eq!(command_for(&key("   ")), None);
    }

    #[test]
    fn apply_changes_what_the_next_process_gets() {
        apply(&SshConfig::default());
        assert_eq!(current(), None);
        apply(&key("/home/qb/.ssh/id_ed25519"));
        assert!(current().expect("该有值").contains("id_ed25519"));
        apply(&SshConfig::default());
        assert_eq!(current(), None, "切回系统方式要能撤掉");
    }

    #[test]
    fn a_managed_block_goes_first_and_is_replaced_in_place() {
        let mine = "Host *
    ServerAliveInterval 30\n";
        let once = upsert_block(mine, "github.com", "C:\\Users\\qb\\.ssh\\id_ed25519");
        assert!(
            once.starts_with(BLOCK_BEGIN),
            "必须排在最前面才一定生效：{once}"
        );
        assert!(once.ends_with(mine), "别人的配置原样留在后面：{once}");
        assert_eq!(once.matches(BLOCK_BEGIN).count(), 1);
        assert!(once.contains("IdentityFile \"C:\\Users\\qb\\.ssh\\id_ed25519\""));

        // 换钥匙：同名块被替换而不是追加第二份
        let twice = upsert_block(&once, "github.com", "C:\\Users\\qb\\.ssh\\work_key");
        assert_eq!(
            twice.matches(BLOCK_BEGIN).count(),
            1,
            "不能攒出第二块：{twice}"
        );
        assert!(!twice.contains("id_ed25519"), "旧钥匙要消失：{twice}");
        assert!(twice.contains("work_key"));
        assert!(twice.ends_with(mine));
    }

    #[test]
    fn stripping_restores_the_file_to_what_the_user_wrote() {
        let mine = "Host *
    ServerAliveInterval 30\n";
        let with = upsert_block(mine, "github.com", "/home/qb/.ssh/id_ed25519");
        assert_eq!(strip_block(&with), mine, "撤销之后要还原成原样");
        // 反复开关不会攒空行
        let churn = upsert_block(
            &strip_block(&with),
            "github.com",
            "/home/qb/.ssh/id_ed25519",
        );
        assert_eq!(churn, with);
    }

    #[test]
    fn a_block_written_into_an_empty_file_leaves_nothing_behind() {
        let only = upsert_block("", "gitee.com", "/home/qb/.ssh/gitee");
        assert!(
            only.starts_with(BLOCK_BEGIN),
            "空文件直接就是块本身：{only}"
        );
        assert_eq!(strip_block(&only), "");
    }

    #[test]
    fn a_half_written_block_is_left_alone() {
        let broken = format!("{BLOCK_BEGIN}\nHost github.com\n");
        assert_eq!(
            strip_block(&broken),
            broken,
            "标记不全就不是我们写的，不能猜着删"
        );
        assert_eq!(strip_block("Host *\n"), "Host *\n");
    }

    #[test]
    fn sync_only_touches_the_file_when_it_is_asked_to() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ssh").join("config");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let mine = "Host *\n    ServerAliveInterval 30\n";
        std::fs::write(&path, mine).expect("seed");

        // 关着同步：文件一个字都不该变，连写都不该发生
        let off = SshConfig {
            auth: SshAuth::Key,
            key_path: "/home/qb/.ssh/id_ed25519".into(),
            ..SshConfig::default()
        };
        assert!(!sync_to(&path, &off).expect("sync"), "没打开同步就不动文件");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), mine);

        // 打开同步：块写进去，别人的配置还在
        let on = SshConfig {
            sync_system: true,
            ..off.clone()
        };
        assert!(sync_to(&path, &on).expect("sync"));
        let written = std::fs::read_to_string(&path).expect("read");
        assert!(
            written.starts_with(BLOCK_BEGIN),
            "受管块要在最前：{written}"
        );
        assert!(written.contains("Host github.com"));
        assert!(written.contains("id_ed25519"));
        assert!(written.ends_with(mine), "别人的配置要原样保留：{written}");

        // 再关掉：块整块消失，文件回到用户自己写的样子
        assert!(sync_to(&path, &off).expect("sync"));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), mine);
    }

    #[test]
    fn turning_off_auth_also_takes_the_block_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config");
        let on = SshConfig {
            auth: SshAuth::Key,
            key_path: "/home/qb/.ssh/id_ed25519".into(),
            sync_system: true,
            host: "gitee.com".into(),
        };
        assert!(sync_to(&path, &on).expect("sync"));
        assert!(std::fs::read_to_string(&path)
            .expect("read")
            .contains("Host gitee.com"));

        // 切回"跟随系统"：同步开关还开着也得把块撤掉，否则本机还在用那把钥匙
        let system = SshConfig {
            auth: SshAuth::System,
            ..on
        };
        assert!(sync_to(&path, &system).expect("sync"));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "");
    }

    #[test]
    fn a_pasted_remote_url_is_normalized_to_a_host() {
        use crate::store::prefs::normalize_host;
        assert_eq!(
            normalize_host("git@github.com:qbbyte/git-tidy.git"),
            "github.com"
        );
        assert_eq!(
            normalize_host("ssh://git@github.com/qbbyte/git-tidy.git"),
            "github.com"
        );
        assert_eq!(normalize_host("https://gitee.com/x/y.git"), "gitee.com");
        assert_eq!(normalize_host("  "), "github.com");
    }
}
