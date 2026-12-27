use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::error::GitError;

/// 个人偏好（需求 6.7 的第二层）。
///
/// 与团队规范（仓库里的 `git-tidy.config.json`）、本地索引（app data 里的 SQLite）
/// 分开的三层之一：**这一层不提交进仓库**，跟着机器走，所以它存 app config dir 的
/// `preferences.json`，而不是仓库目录。
///
/// 序列化用 camelCase 且每项都有默认值：老版本写的文件缺字段时按默认补齐，
/// 而不是整份读不出来——丢一份设置比多一个默认值糟糕得多。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Preferences {
    /// 拉取策略。快进优先是这里的默认：合不进去就停住让人决定（需求 6.14）
    pub pull_strategy: PullStrategy,
    /// 主题模式：跟随系统 / 月之亮面 / 月之暗面 / 羊皮纸
    pub theme: ThemeMode,
    /// Git Flow 的命名前缀（需求 7.16）：可改，不用就改空串
    pub flow_prefixes: FlowPrefixes,
    /// 启动时检查一次更新（需求 7.24）。关掉就完全不联网问版本
    pub auto_update: bool,
    /// 已忽略的新版本号（不带 `v` 前缀）。启动检查命中同一个版本就不再提示；
    /// 换了新版本号时旧值自然失效，设置页「恢复提示」清成 None 即可恢复
    pub ignored_update_version: Option<String>,
    /// 后台自动抓取：打开仓库、窗口回到前台、定时静默执行 git fetch。
    /// 只更新远程跟踪引用（refs/remotes/*），不碰本地分支与工作区；
    /// 历史页靠它看到远程新提交（与 IDEA 的后台 fetch 同思路）
    pub auto_fetch: bool,
    /// 后台抓取间隔（分钟）。写盘前夹到 1..=120
    pub fetch_interval_min: u32,
    /// 提交列表显示哪些列。默认全开——省的是眼睛，不是数据
    pub columns: Columns,
    pub window: WindowState,
    /// 上次打开的仓库（`repos.id`）。只有这一层记它是合理的：窗口尺寸已经落盘，
    /// 重启后回到同一个仓库才算"接着上次干活"。仓库被移除后这个 id 自然失效，
    /// 前端按"列表里有没有"来判断，不在这儿做级联清理。
    pub last_repo_id: Option<i64>,
    /// AI 生成提交信息的接入配置（§AI）。`api_key` 不落在 preferences.json，
    /// 由单独的 `ai_api_key_get` / `ai_api_key_set` 命令管理，存在独立的 `.ai_key` 文件里。
    pub ai: AiConfig,
    /// 远程认证：走系统那套（ssh-agent / 凭据管理器），还是指定一个私钥文件。
    pub ssh: SshConfig,
    /// 外部工具：外部编辑器命令模板与冲突合并工具名。
    pub tools: ToolsConfig,
}

/// 外部工具配置（设置 → 外部工具）。
///
/// 两项都是命令模板/工具名，不是路径注册表：应用不探测、不写系统设置，
/// 只把用户填的字符串按原样交给 git 或独立进程启动。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolsConfig {
    /// 外部编辑器命令模板。支持 `{file}` `{line}` `{col}` 占位；
    /// 没有 `{file}` 占位时把文件绝对路径追加为最后一个参数。空串 = 未配置。
    pub editor: String,
    /// `git mergetool --tool=<name>` 的工具名。空串 = 沿用 git 自己的 `merge.tool`。
    pub merge_tool: String,
}

/// 远程认证方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshAuth {
    /// 用系统已经配好的那套：`ssh` 读 `~/.ssh/config`、`ssh-agent` 里已加载的键、
    /// HTTPS 的凭据管理器，全都照旧。默认值，行为与老版本完全一致。
    #[default]
    System,
    /// 指定私钥。只对这一层生效：所有 git 调用带上 `GIT_SSH_COMMAND`。
    Key,
}

/// SSH 认证配置。
///
/// 为什么存**路径**而不是把私钥内容复制进来：私钥是用户的东西，可能被 ssh-agent、
/// 被 `~/.ssh/config` 的 `IdentityFile`、被别的工具同时用着；复制一份就多一份要维护的
/// 副本，还多一份泄漏面。这里只记住"用哪个文件"，文件本身留在原地。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SshConfig {
    pub auth: SshAuth,
    /// 私钥绝对路径。`auth == Key` 时才有意义；空串等同于没配。
    pub key_path: String,
    /// 要不要把同样的配置同时写进本机 `~/.ssh/config`（受管块）。
    ///
    /// 默认关：写机器级配置是"替用户做了个决定"，得他自己点头。打开之后只影响
    /// `host` 这一个主机——不是 `git config --global core.sshCommand`，那条会把
    /// 所有仓库、所有远端（gitee、公司 GitLab）一起顶掉。
    pub sync_system: bool,
    /// 受管块对应的主机名。空串按 github.com 处理。
    pub host: String,
}

impl SshConfig {
    /// 主机名归一：设置里可能被填成 `git@github.com` 或 `ssh://github.com/x`。
    pub fn host_or_default(&self) -> String {
        normalize_host(&self.host)
    }
}

/// 把用户填的各种写法收成一个裸主机名；空串给默认值。
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "github.com".to_string();
    }
    let host = trimmed
        .trim_start_matches("ssh://")
        .trim_start_matches("https://")
        .trim_start_matches("git@")
        .split(['/', ':'])
        .next()
        .unwrap_or(trimmed);
    if host.is_empty() {
        "github.com".to_string()
    } else {
        host.to_string()
    }
}

/// AI 接入配置。`endpoint` 是 OpenAI 兼容的 `/chat/completions` 基址
/// （可接 OpenAI / DeepSeek / 通义 / 本地 Ollama 等），`model` 是该服务上的模型名。
///
/// `api_key` 用 `#[serde(skip_serializing)]`：旧版 preferences.json 里如果带了明文 key，
/// 反序列化时能读到（做迁移），但之后写盘不会再落出去。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiConfig {
    pub endpoint: String,
    #[serde(skip_serializing)]
    pub api_key: String,
    pub model: String,
    /// 送进提示词的 diff 字符预算（`git/diff` 那一侧的压缩闸门）。
    ///
    /// 为什么可调：同一个 12000，对 128k 上下文的模型是浪费，对本地 8k 的小模型又不够。
    /// 值由前端按模型档位给出建议，这里只负责兜住下限与上限——写进文件的值必须能跑，
    /// 不能让一个手滑的 5 把提示词榨成一句"以下是 diff"。
    pub diff_budget: u32,
}

/// 默认预算，与前端 `lib/ai.ts` 的 `MAX_DIFF_CHARS` 对齐。
pub const DEFAULT_DIFF_BUDGET: u32 = 12_000;
/// 再小就看不到任何一处改动：只剩文件头与统计，模型只能凭文件名猜
pub const MIN_DIFF_BUDGET: u32 = 2_000;
/// 再大既烧钱又容易撞上超时，而且多数模型的有效注意力也吃不下
pub const MAX_DIFF_BUDGET: u32 = 120_000;

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            api_key: String::new(),
            model: String::new(),
            diff_budget: DEFAULT_DIFF_BUDGET,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullStrategy {
    /// 快进优先：合不进去就停，不自动制造合并提交（需求 6.14）
    #[default]
    FfOnly,
    Rebase,
    Merge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FlowPrefixes {
    pub feature: String,
    pub hotfix: String,
    pub release: String,
}

impl Default for FlowPrefixes {
    fn default() -> Self {
        Self {
            feature: "feature/".into(),
            hotfix: "hotfix/".into(),
            release: "release/".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Columns {
    pub refs: bool,
    pub author: bool,
    pub time: bool,
    pub sha: bool,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            refs: true,
            author: true,
            time: true,
            sha: true,
        }
    }
}

/// 窗口尺寸。下限写死在这儿而不是散在两处：小于这个尺寸的窗口会让左栏与主区
/// 互相挤成一条缝，而那是用户拖出来的、不是默认值。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowState {
    pub width: u32,
    pub height: u32,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
        }
    }
}

pub const MIN_WINDOW_WIDTH: u32 = 960;
pub const MIN_WINDOW_HEIGHT: u32 = 600;

/// 后台抓取间隔（分钟）的上下限与默认值。下限 1 分钟：再快就是在打远程；
/// 上限 120 分钟：再慢就不像"自动"了。
pub const MIN_FETCH_INTERVAL_MIN: u32 = 1;
pub const MAX_FETCH_INTERVAL_MIN: u32 = 120;
pub const DEFAULT_FETCH_INTERVAL_MIN: u32 = 5;

impl Default for Preferences {
    fn default() -> Self {
        Self {
            pull_strategy: PullStrategy::default(),
            theme: ThemeMode::default(),
            flow_prefixes: FlowPrefixes::default(),
            auto_update: true,
            ignored_update_version: None,
            auto_fetch: true,
            fetch_interval_min: DEFAULT_FETCH_INTERVAL_MIN,
            columns: Columns::default(),
            window: WindowState::default(),
            last_repo_id: None,
            ai: AiConfig::default(),
            ssh: SshConfig::default(),
            tools: ToolsConfig::default(),
        }
    }
}

impl Preferences {
    /// 写盘之前收一收边：窗口小到某个程度就没法用了，夹住比让它存进去再打不开强。
    /// 放在这一层而不是命令层，是因为改设置的入口不止一个（设置页、命令行、测试）。
    fn clamped(&self) -> Preferences {
        let mut fixed = self.clone();
        fixed.window.width = fixed.window.width.max(MIN_WINDOW_WIDTH);
        fixed.window.height = fixed.window.height.max(MIN_WINDOW_HEIGHT);
        fixed.ai.diff_budget = fixed.ai.diff_budget.clamp(MIN_DIFF_BUDGET, MAX_DIFF_BUDGET);
        fixed.fetch_interval_min = fixed
            .fetch_interval_min
            .clamp(MIN_FETCH_INTERVAL_MIN, MAX_FETCH_INTERVAL_MIN);
        fixed.ssh.key_path = fixed.ssh.key_path.trim().to_string();
        // 主机名只去空白，不在这里补默认值：补了会让"写出去的值"和"传进来的值"不等；
        // 空串本身就表示"按 github.com 处理"，由 `host_or_default` 解释
        fixed.ssh.host = fixed.ssh.host.trim().to_string();
        fixed.tools.editor = fixed.tools.editor.trim().to_string();
        fixed.tools.merge_tool = fixed.tools.merge_tool.trim().to_string();
        // 忽略的版本号归一成不带 `v` 前缀：判定侧按同一规则比较，
        // 不归一的话带前缀写进来的值永远匹配不上 Release 的版本号
        fixed.ignored_update_version = fixed
            .ignored_update_version
            .as_deref()
            .map(crate::update::normalize_version)
            .filter(|version| !version.is_empty());
        fixed
    }
}

/// 偏好存储。内存里一份 + 磁盘一份 JSON。
///
/// 用 `RwLock` 而不是每次读盘：设置页的控件会连续改好几次，每次起一次进程读文件
/// 太浪费；而写盘是同步的，代价也只有一个几百字节的文件。
pub struct Prefs {
    path: PathBuf,
    current: RwLock<Preferences>,
}

impl Prefs {
    /// 读不到就用默认值，**读坏了也用默认值**：设置文件坏了不该让应用起不来，
    /// 而坏掉的那份内容留在原处，用户还能自己去修。
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("preferences.json");
        let mut current = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Preferences>(&raw).ok())
            .unwrap_or_default();
        let prefs = Self {
            path,
            current: RwLock::new(current.clone()),
        };
        // 迁移：旧版 preferences.json 里可能带了明文 api_key，把它搬到独立文件
        if !current.ai.api_key.is_empty() {
            let _ = prefs.set_api_key(&current.ai.api_key);
            current.ai.api_key.clear();
            let _ = prefs.replace(current);
        }
        prefs
    }

    pub fn get(&self) -> Preferences {
        self.current
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 读 API key。不在 preferences.json 里，单独存在 `.ai_key` 文件。
    /// 读坏了（权限问题等）返回错误，而非空串——与 CHANGELOG 的同一条原则。
    pub fn get_api_key(&self) -> Result<String, GitError> {
        match std::fs::read_to_string(self.key_path()) {
            Ok(s) => Ok(s.trim().to_string()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(err) => Err(GitError::Internal(format!("无法读取 API Key：{err}"))),
        }
    }

    /// 写 API key 到独立的 `.ai_key` 文件。用同目录临时文件 + rename 保证原子性。
    pub fn set_api_key(&self, key: &str) -> Result<(), GitError> {
        let key_path = self.key_path();
        let temp = key_path.with_extension("ai_key.tmp");
        std::fs::write(&temp, key.trim())
            .map_err(|err| GitError::Internal(format!("无法写入 API Key：{err}")))?;
        std::fs::rename(&temp, &key_path)
            .map_err(|err| GitError::Internal(format!("无法保存 API Key：{err}")))?;
        // Unix: 限制为当前用户可读写
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    fn key_path(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(".ai_key")
    }

    /// 整份替换（前端每次都交完整对象，省掉一层"哪些字段变了"的推断）。
    pub fn replace(&self, next: Preferences) -> Result<Preferences, GitError> {
        let next = next.clamped();
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(GitError::internal)?;
        }
        let body = serde_json::to_string_pretty(&next).map_err(GitError::internal)?;
        // 同目录临时文件 + rename：写到一半断电不会留下半个 JSON，
        // 而这个文件是应用启动就要读的
        let temp = self.path.with_extension("json.tmp");
        std::fs::write(&temp, body).map_err(GitError::internal)?;
        std::fs::rename(&temp, &self.path).map_err(GitError::internal)?;
        if let Ok(mut guard) = self.current.write() {
            *guard = next.clone();
        }
        Ok(next)
    }

    /// 设置文件在哪。设置页要显示它——用户得知道自己在改哪个文件
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 主题模式。默认跟随系统。
///
/// `Sepia` 是第四个档位「羊皮纸」——暖黄的纸面色，前端在 `styles/tokens.ts` 里铺。
/// 它和 `Light` 都走 Naive UI 的浅色 theme，区别只在 CSS 变量那层，所以这里必须是个
/// 独立的值：解析成 palette 的逻辑在前端，Rust 只管把它原样存回去。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
    Sepia,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Prefs) {
        let dir = tempfile::tempdir().expect("tempdir");
        let prefs = Prefs::load(dir.path());
        (dir, prefs)
    }

    #[test]
    fn defaults_are_the_ones_the_ui_shows() {
        let (_dir, prefs) = store();
        let got = prefs.get();
        assert_eq!(got.pull_strategy, PullStrategy::FfOnly);
        assert_eq!(got.flow_prefixes.feature, "feature/");
        assert!(got.auto_update, "默认要检查更新，要关只能显式关");
        assert!(got.columns.refs && got.columns.sha);
    }

    #[test]
    fn a_change_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Prefs::load(dir.path());
        let mut next = first.get();
        next.pull_strategy = PullStrategy::Rebase;
        next.columns.author = false;
        first.replace(next).expect("write");

        // 重新 load 模拟下次启动
        let second = Prefs::load(dir.path());
        assert_eq!(second.get().pull_strategy, PullStrategy::Rebase);
        assert!(!second.get().columns.author);
    }

    /// AI 三栏也要能过重启。
    ///
    /// 单独拎出来说：它和别的偏好不一样，是明文长串，丢了用户得回服务商那里重新取一次
    /// key。而它在界面上"看起来没了"的原因曾经不在这一层（前端草稿从没被落盘值填过），
    /// 所以更要把"存储层这一份是好的"钉住——否则下次出问题又得从头怀疑一遍。
    #[test]
    fn the_ai_config_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Prefs::load(dir.path());
        let mut next = first.get();
        next.ai = AiConfig {
            endpoint: "https://api.example.com/v1".into(),
            api_key: String::new(),
            model: "gpt-4o-mini".into(),
            diff_budget: 24_000,
        };
        first.replace(next).expect("write");
        // api_key 通过独立 .ai_key 文件持久化（不再写入 preferences.json）
        first.set_api_key("sk-test").expect("write key");

        let second = Prefs::load(dir.path());
        assert_eq!(second.get().ai.endpoint, "https://api.example.com/v1");
        // preferences.json 里的 api_key 字段已分离，应为空
        assert_eq!(second.get().ai.api_key, "");
        // 真正的 key 存在 .ai_key 文件里
        assert_eq!(second.get_api_key().expect("read key"), "sk-test");
        assert_eq!(second.get().ai.model, "gpt-4o-mini");
        assert_eq!(second.get().ai.diff_budget, 24_000);
    }

    /// 预算被手写成一个离谱的值时按上下限夹住：写进去的值必须能跑
    #[test]
    fn an_absurd_budget_is_clamped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Prefs::load(dir.path());
        let mut next = first.get();
        next.ai.diff_budget = 5;
        first.replace(next.clone()).expect("write");
        assert_eq!(first.get().ai.diff_budget, MIN_DIFF_BUDGET);

        next.ai.diff_budget = u32::MAX;
        first.replace(next).expect("write");
        assert_eq!(first.get().ai.diff_budget, MAX_DIFF_BUDGET);
    }

    /// 旧版本写的文件没有新字段：补默认值，而不是整份丢掉
    #[test]
    fn an_older_file_gains_new_fields_as_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("preferences.json"),
            r#"{"pullStrategy":"merge"}"#,
        )
        .expect("write");
        let prefs = Prefs::load(dir.path());
        let got = prefs.get();
        assert_eq!(got.pull_strategy, PullStrategy::Merge);
        assert_eq!(got.flow_prefixes.hotfix, "hotfix/", "缺的字段走默认");
        assert_eq!(
            got.last_repo_id, None,
            "老文件没记过上次打开的仓库，就该回到「什么都不开」"
        );
        assert_eq!(
            got.ai.diff_budget, DEFAULT_DIFF_BUDGET,
            "老文件没有 diffBudget，按默认预算补"
        );
        assert_eq!(
            got.ignored_update_version, None,
            "老文件没忽略过版本，按没忽略补"
        );
    }

    #[test]
    fn the_last_opened_repo_survives_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Prefs::load(dir.path());
        let mut next = first.get();
        next.last_repo_id = Some(7);
        first.replace(next).expect("write");

        let second = Prefs::load(dir.path());
        assert_eq!(second.get().last_repo_id, Some(7));
    }

    /// 设置文件坏了不挡启动：应用起得来比设置准确重要
    #[test]
    fn a_broken_file_falls_back_to_defaults_without_failing_startup() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("preferences.json"), "{ 这不是 JSON").expect("write");
        let prefs = Prefs::load(dir.path());
        assert_eq!(prefs.get(), Preferences::default());
        assert!(
            dir.path().join("preferences.json").exists(),
            "坏掉的那份留在原处，用户还能自己去修"
        );
    }

    #[test]
    fn a_window_smaller_than_usable_is_clamped() {
        let (_dir, prefs) = store();
        let mut next = prefs.get();
        next.window.width = 100;
        next.window.height = 10;
        let saved = prefs.replace(next).expect("write");
        assert_eq!(saved.window.width, MIN_WINDOW_WIDTH);
        assert_eq!(saved.window.height, MIN_WINDOW_HEIGHT);
    }

    /// 存进去的必须是合法 JSON，且读回来等于写进去的
    #[test]
    fn what_is_written_can_be_read_back() {
        let (dir, prefs) = store();
        let mut next = prefs.get();
        next.flow_prefixes.feature = "feat/".into();
        prefs.replace(next.clone()).expect("write");
        let raw = std::fs::read_to_string(dir.path().join("preferences.json")).expect("read");
        let parsed: Preferences = serde_json::from_str(&raw).expect("合法 JSON");
        assert_eq!(parsed, next);
        assert_eq!(prefs.get(), next, "内存里也要立刻是新值");
    }

    #[test]
    fn the_settings_file_lives_next_to_the_app_config() {
        let (dir, prefs) = store();
        assert_eq!(prefs.path(), dir.path().join("preferences.json"));
    }

    /// 主题的线格式名字钉死在这里：改了名，老设置文件里那一档就解析不回来了
    #[test]
    fn theme_modes_keep_their_wire_names() {
        for (variant, name) in [
            (ThemeMode::System, "system"),
            (ThemeMode::Light, "light"),
            (ThemeMode::Dark, "dark"),
            (ThemeMode::Sepia, "sepia"),
        ] {
            assert_eq!(
                serde_json::to_string(&variant).expect("encode"),
                format!("\"{name}\"")
            );
            assert_eq!(
                serde_json::from_str::<ThemeMode>(&format!("\"{name}\"")).expect("decode"),
                variant
            );
        }
    }

    /// 外部工具配置过重启后还在，且两端空白会被去掉（落盘值与界面下一次读到的值一致）
    #[test]
    fn the_tools_config_survives_a_restart_and_is_trimmed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Prefs::load(dir.path());
        let mut next = first.get();
        next.tools = ToolsConfig {
            editor: "  code --goto {file}:{line}:{col}  ".into(),
            merge_tool: " vscode ".into(),
        };
        let saved = first.replace(next).expect("write");
        assert_eq!(saved.tools.editor, "code --goto {file}:{line}:{col}");
        assert_eq!(saved.tools.merge_tool, "vscode");

        let second = Prefs::load(dir.path());
        assert_eq!(second.get().tools, saved.tools);
    }

    /// 老版本写的 preferences.json 没有 tools 字段时要按默认补齐，而不是整份读不出来
    #[test]
    fn a_prefs_file_without_tools_still_loads() {
        let legacy = r#"{"pullStrategy":"rebase","autoUpdate":false}"#;
        let parsed: Preferences = serde_json::from_str(legacy).expect("老文件要能读");
        assert_eq!(parsed.tools, ToolsConfig::default());
        assert_eq!(parsed.pull_strategy, PullStrategy::Rebase);
    }

    /// 后台自动抓取默认开启；间隔写离谱了要夹到上下限
    #[test]
    fn auto_fetch_defaults_on_and_interval_is_clamped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Prefs::load(dir.path());
        let got = first.get();
        assert!(got.auto_fetch, "后台抓取默认开启，要关只能显式关");
        assert_eq!(got.fetch_interval_min, DEFAULT_FETCH_INTERVAL_MIN);

        let mut next = got.clone();
        next.fetch_interval_min = 0;
        first.replace(next.clone()).expect("write");
        assert_eq!(first.get().fetch_interval_min, MIN_FETCH_INTERVAL_MIN);

        next.fetch_interval_min = u32::MAX;
        first.replace(next).expect("write");
        assert_eq!(first.get().fetch_interval_min, MAX_FETCH_INTERVAL_MIN);
    }

    /// 忽略的版本号：去掉空白与 `v` 前缀后落盘，过重启还在；空串等于没忽略
    #[test]
    fn the_ignored_update_version_survives_a_restart_and_is_normalized() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Prefs::load(dir.path());
        assert_eq!(
            first.get().ignored_update_version,
            None,
            "默认没忽略任何版本"
        );

        let mut next = first.get();
        next.ignored_update_version = Some(" v0.3.0 ".into());
        let saved = first.replace(next).expect("write");
        assert_eq!(saved.ignored_update_version.as_deref(), Some("0.3.0"));

        let second = Prefs::load(dir.path());
        assert_eq!(
            second.get().ignored_update_version.as_deref(),
            Some("0.3.0")
        );

        let mut cleared = second.get();
        cleared.ignored_update_version = Some("  ".into());
        assert_eq!(
            second
                .replace(cleared)
                .expect("write")
                .ignored_update_version,
            None,
            "空串等同于没忽略"
        );
    }
}
