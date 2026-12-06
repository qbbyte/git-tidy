use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::GitError;

/// 便携模式标记：放在 exe 同目录，数据写在 exe 同目录的 `data/`。
pub const PORTABLE_MARKER: &str = "portable.flag";
pub const ENV_DATA_DIR: &str = "GIT_TIDY_DATA_DIR";
pub const DATA_SUBDIR: &str = "data";
/// 设置页指定的存储根记在这个文件里（放在**默认**配置目录，理由见 `config_file`）。
pub const CONFIG_FILE: &str = "storage.json";

/// 存储位置的来源。枚举顺序即优先级：越靠后越优先（见 `Storage::resolve_with`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StorageSource {
    Default,
    Portable,
    Config,
    Env,
    Arg,
}

/// 存储根：偏好、API Key、索引库、克隆缓存的位置。
///
/// 默认沿用系统目录（配置与数据分属 `app_config_dir` / `app_data_dir`）；
/// 一旦自定义就把两者合并成同一个根——用户搬目录时只面对一个路径。
/// 优先级：`--data-dir` > `GIT_TIDY_DATA_DIR` > 设置页（`storage.json`）> `portable.flag` > 默认。
#[derive(Debug, Clone)]
pub struct Storage {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub source: StorageSource,
}

impl Storage {
    pub fn resolve(default_config: PathBuf, default_data: PathBuf) -> Result<Self, GitError> {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        let env = std::env::var_os(ENV_DATA_DIR);
        let exe = std::env::current_exe().ok();
        Self::resolve_with(&args, env, exe.as_deref(), default_config, default_data)
    }

    pub fn resolve_with(
        args: &[OsString],
        env: Option<OsString>,
        exe: Option<&Path>,
        default_config: PathBuf,
        default_data: PathBuf,
    ) -> Result<Self, GitError> {
        if let Some(raw) = data_dir_arg(args)? {
            return Self::from_root(raw, StorageSource::Arg);
        }
        if let Some(raw) = env.filter(|value| !value.is_empty()) {
            return Self::from_root(raw, StorageSource::Env);
        }
        if let Some(root) = read_config(&default_config) {
            return Self::from_root(root.into_os_string(), StorageSource::Config);
        }
        if let Some(root) = portable_root(exe) {
            return Self::from_root(root.into_os_string(), StorageSource::Portable);
        }
        Ok(Self {
            config_dir: default_config,
            data_dir: default_data,
            source: StorageSource::Default,
        })
    }

    fn from_root(raw: OsString, source: StorageSource) -> Result<Self, GitError> {
        let root = absolute(PathBuf::from(raw))?;
        std::fs::create_dir_all(&root).map_err(|err| {
            GitError::Internal(format!(
                "无法创建数据目录 {}：{err}。请检查路径是否存在、是否有写权限",
                root.display()
            ))
        })?;
        Ok(Self {
            config_dir: root.clone(),
            data_dir: root,
            source,
        })
    }
}

/// `storage.json` 的形状。只有根目录一个字段——认不出就当没指定，退回下一个来源。
#[derive(Debug, Serialize, Deserialize)]
struct StoredRoot {
    data_dir: String,
}

/**
 * 设置页指定的存储根写在哪：**必须用默认（系统）配置目录**，不能写进自定义根。
 *
 * 这是那个"鸡生蛋"问题的答案——自定义时 `config_dir` 与 `data_dir` 会合并成同一个根，
 * 若把选择写进根里，下次启动还没解出根就读不到它。放在默认系统目录则与用户的选择无关，
 * 永远读得到。代价：便携模式换机器时这份设置留在原来那台机器上（便携标记仍然生效）。
 */
pub fn config_file(default_config: &Path) -> PathBuf {
    default_config.join(CONFIG_FILE)
}

/// 读出设置页指定的根目录。没写过、或文件读坏了，都当"没指定"——
/// 一份坏设置不该让应用起不来，退回下一个来源即可。
pub fn read_config(default_config: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(config_file(default_config)).ok()?;
    let stored: StoredRoot = serde_json::from_str(&raw).ok()?;
    if stored.data_dir.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(stored.data_dir))
}

/// 写入设置页指定的根目录。
///
/// 同目录临时文件 + rename（与 `store::prefs::Prefs::replace` 一致）：这是启动就要读的
/// 文件，写到一半断电不能留下半个 JSON。目录在写之前就已由调用方建好并探过可写。
pub fn write_config(default_config: &Path, root: &Path) -> Result<(), GitError> {
    std::fs::create_dir_all(default_config).map_err(GitError::internal)?;
    let body = serde_json::to_string_pretty(&StoredRoot {
        data_dir: root.to_string_lossy().into_owned(),
    })
    .map_err(GitError::internal)?;
    let target = config_file(default_config);
    let temp = target.with_extension("json.tmp");
    std::fs::write(&temp, body).map_err(GitError::internal)?;
    std::fs::rename(&temp, &target).map_err(GitError::internal)?;
    Ok(())
}

/// 清掉设置页指定的存储根，回到「没指定」——下次启动按便携标记 / 系统默认走。
/// 文件本来就不存在也算成功：清一个不存在的东西不需要报错。
pub fn clear_config(default_config: &Path) -> Result<(), GitError> {
    match std::fs::remove_file(config_file(default_config)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(GitError::Internal(format!(
            "无法清除存储位置 {}：{err}",
            config_file(default_config).display()
        ))),
    }
}

/// `--data-dir <目录>` 或 `--data-dir=<目录>`。值缺失直接报错，不退化成默认位置——
/// 用户明确指定了位置却悄悄写回系统目录，比启动失败更难发现。
fn data_dir_arg(args: &[OsString]) -> Result<Option<OsString>, GitError> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(text) = arg.to_str() else { continue };
        if text == "--data-dir" {
            return match iter.next() {
                Some(value) if !value.is_empty() => Ok(Some(value.clone())),
                _ => Err(GitError::Internal(
                    "启动参数 --data-dir 后面缺少目录".into(),
                )),
            };
        }
        if let Some(value) = text.strip_prefix("--data-dir=") {
            if value.is_empty() {
                return Err(GitError::Internal(
                    "启动参数 --data-dir 后面缺少目录".into(),
                ));
            }
            return Ok(Some(OsString::from(value)));
        }
    }
    Ok(None)
}

fn portable_root(exe: Option<&Path>) -> Option<PathBuf> {
    let dir = exe?.parent()?;
    dir.join(PORTABLE_MARKER)
        .is_file()
        .then(|| dir.join(DATA_SUBDIR))
}

fn absolute(path: PathBuf) -> Result<PathBuf, GitError> {
    if path.is_absolute() {
        return Ok(path);
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(&path))
        .map_err(|err| GitError::Internal(format!("无法解析数据目录 {}：{err}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults(root: &Path) -> (PathBuf, PathBuf) {
        (root.join("config"), root.join("data"))
    }

    fn os(value: &str) -> OsString {
        OsString::from(value)
    }

    #[test]
    fn default_when_nothing_is_set() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (config, data) = defaults(tmp.path());
        let args: Vec<OsString> = Vec::new();

        let got = Storage::resolve_with(&args, None, None, config.clone(), data.clone())
            .expect("resolve");

        assert_eq!(got.source, StorageSource::Default);
        assert_eq!(got.config_dir, config);
        assert_eq!(got.data_dir, data);
    }

    #[test]
    fn arg_wins_over_env_and_portable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).expect("app dir");
        std::fs::write(app.join(PORTABLE_MARKER), "").expect("marker");
        let custom = tmp.path().join("custom");
        let env = tmp.path().join("from-env");
        let exe = app.join("git-tidy.exe");
        let (config, data) = defaults(tmp.path());

        let got = Storage::resolve_with(
            &[os("--data-dir"), custom.clone().into_os_string()],
            Some(env.into_os_string()),
            Some(exe.as_path()),
            config,
            data,
        )
        .expect("resolve");

        assert_eq!(got.source, StorageSource::Arg);
        assert_eq!(got.config_dir, custom);
        assert_eq!(got.data_dir, custom);
        assert!(custom.is_dir(), "自定义目录要建出来");
    }

    #[test]
    fn equals_form_is_parsed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let custom = tmp.path().join("custom-eq");
        let arg = format!("--data-dir={}", custom.display());
        let (config, data) = defaults(tmp.path());

        let got = Storage::resolve_with(&[os(&arg)], None, None, config, data).expect("resolve");

        assert_eq!(got.source, StorageSource::Arg);
        assert_eq!(got.data_dir, custom);
    }

    #[test]
    fn env_wins_over_portable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).expect("app dir");
        std::fs::write(app.join(PORTABLE_MARKER), "").expect("marker");
        let env = tmp.path().join("from-env");
        let exe = app.join("git-tidy.exe");
        let (config, data) = defaults(tmp.path());

        let got = Storage::resolve_with(
            &[],
            Some(env.clone().into_os_string()),
            Some(exe.as_path()),
            config,
            data,
        )
        .expect("resolve");

        assert_eq!(got.source, StorageSource::Env);
        assert_eq!(got.data_dir, env);
    }

    #[test]
    fn portable_marker_uses_exe_sibling_data() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).expect("app dir");
        std::fs::write(app.join(PORTABLE_MARKER), "").expect("marker");
        let exe = app.join("git-tidy.exe");
        let (config, data) = defaults(tmp.path());

        let got =
            Storage::resolve_with(&[], None, Some(exe.as_path()), config, data).expect("resolve");

        assert_eq!(got.source, StorageSource::Portable);
        assert_eq!(got.data_dir, app.join(DATA_SUBDIR));
        assert_eq!(got.config_dir, got.data_dir);
        assert!(got.data_dir.is_dir(), "便携数据目录要建出来");
    }

    #[test]
    fn empty_env_falls_back_to_default() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (config, data) = defaults(tmp.path());
        let args: Vec<OsString> = Vec::new();

        let got = Storage::resolve_with(&args, Some(os("")), None, config.clone(), data.clone())
            .expect("resolve");

        assert_eq!(got.source, StorageSource::Default);
        assert_eq!(got.config_dir, config);
        assert_eq!(got.data_dir, data);
    }

    #[test]
    fn missing_arg_value_is_an_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (config, data) = defaults(tmp.path());

        let err = Storage::resolve_with(&[os("--data-dir")], None, None, config, data)
            .expect_err("缺少目录应当报错");

        assert!(format!("{err:?}").contains("缺少目录"));
    }

    #[test]
    fn config_from_settings_is_read() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (config, data) = defaults(tmp.path());
        let chosen = tmp.path().join("chosen");
        write_config(&config, &chosen).expect("write config");

        let got = Storage::resolve_with(&[], None, None, config, data).expect("resolve");

        assert_eq!(got.source, StorageSource::Config);
        assert_eq!(got.data_dir, chosen);
        assert_eq!(got.config_dir, chosen);
    }

    #[test]
    fn env_beats_config() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (config, data) = defaults(tmp.path());
        let chosen = tmp.path().join("chosen");
        write_config(&config, &chosen).expect("write config");
        let from_env = tmp.path().join("from-env");

        let got = Storage::resolve_with(
            &[],
            Some(from_env.clone().into_os_string()),
            None,
            config,
            data,
        )
        .expect("resolve");

        assert_eq!(got.source, StorageSource::Env);
        assert_eq!(got.data_dir, from_env);
    }

    #[test]
    fn config_beats_portable_marker() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).expect("app dir");
        std::fs::write(app.join(PORTABLE_MARKER), "").expect("marker");
        let exe = app.join("git-tidy.exe");
        let (config, data) = defaults(tmp.path());
        let chosen = tmp.path().join("chosen");
        write_config(&config, &chosen).expect("write config");

        let got =
            Storage::resolve_with(&[], None, Some(exe.as_path()), config, data).expect("resolve");

        assert_eq!(got.source, StorageSource::Config);
        assert_eq!(got.data_dir, chosen);
    }

    #[test]
    fn broken_config_falls_back_to_default() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (config, data) = defaults(tmp.path());
        std::fs::create_dir_all(&config).expect("config dir");
        std::fs::write(config_file(&config), "{ 这不是 JSON").expect("write");

        let got = Storage::resolve_with(&[], None, None, config, data.clone()).expect("resolve");

        // 坏设置不该让应用起不来：认不出就当没指定
        assert_eq!(got.source, StorageSource::Default);
        assert_eq!(got.data_dir, data);
    }

    #[test]
    fn clear_config_restores_default() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (config, data) = defaults(tmp.path());
        let chosen = tmp.path().join("chosen");
        write_config(&config, &chosen).expect("write config");
        clear_config(&config).expect("clear");
        // 清一个已经不存在的文件也不该报错
        clear_config(&config).expect("clear again");

        let got = Storage::resolve_with(&[], None, None, config, data.clone()).expect("resolve");

        assert_eq!(got.source, StorageSource::Default);
        assert_eq!(got.data_dir, data);
    }
}
