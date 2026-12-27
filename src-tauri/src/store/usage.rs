use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::error::GitError;

/// 用量记录文件名：与 `preferences.json` / `.ai_key` 同目录，跟着存储根走。
const USAGE_FILE: &str = "ai_usage.jsonl";
/// 最多保留这么多条：一次请求一条，2000 条够回看很久；超出时丢最旧的。
pub const MAX_RECORDS: usize = 2000;
/// 失败原因只留一小段：它是给人看的线索，不是完整日志。
const MAX_ERROR_CHARS: usize = 300;

/// 一次 AI 请求（逻辑调用）的用量记录。
///
/// 字段全部 camelCase 且每项有默认值：JSONL 是逐行独立解析的，
/// 老版本少写一个字段不该让整行作废。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageRecord {
    /// 记录时间（Unix 毫秒）
    pub ts: u64,
    /// 用途：commit / split / release
    pub purpose: String,
    pub model: String,
    /// 只存主机名与端口，不存完整 URL（可能带查询串里的 token）
    pub endpoint_host: String,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// true = 响应没带 usage，token 数是本地按字符估的
    pub estimated: bool,
    pub duration_ms: u64,
    pub ok: bool,
    pub error: Option<String>,
}

impl Default for UsageRecord {
    fn default() -> Self {
        Self {
            ts: 0,
            purpose: String::new(),
            model: String::new(),
            endpoint_host: String::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            estimated: false,
            duration_ms: 0,
            ok: true,
            error: None,
        }
    }
}

/// 本机 AI 用量存储。内存里一份 + 磁盘一份 JSONL。
///
/// 为什么不用 localStorage：换 webview / 清缓存就把账清空了；而这是要跨月看的累计数。
/// 为什么用 JSONL 而不是 SQLite：数据量很小（请求频率低），纯文本坏一行只丢一行，
/// 也方便用户自己打开核对。
pub struct Usage {
    path: PathBuf,
    records: RwLock<Vec<UsageRecord>>,
}

impl Usage {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(USAGE_FILE);
        let mut records: Vec<UsageRecord> = match std::fs::read_to_string(&path) {
            Ok(raw) => raw
                .lines()
                .filter(|line| !line.trim().is_empty())
                .filter_map(|line| serde_json::from_str::<UsageRecord>(line).ok())
                .collect(),
            Err(_) => Vec::new(),
        };
        if records.len() > MAX_RECORDS {
            let cut = records.len() - MAX_RECORDS;
            records.drain(0..cut);
        }
        Self {
            path,
            records: RwLock::new(records),
        }
    }

    pub fn list(&self) -> Vec<UsageRecord> {
        self.records
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 追加一条并落盘。先写盘、成功后再换内存里的那份：
    /// 落盘失败时内存不留下盘上没有的记录，界面与磁盘不会对不上。
    pub fn record(&self, mut record: UsageRecord) -> Result<(), GitError> {
        record.purpose = record.purpose.trim().to_string();
        record.model = record.model.trim().to_string();
        record.endpoint_host = record.endpoint_host.trim().to_string();
        record.error = record
            .error
            .map(|text| truncate_chars(text.trim(), MAX_ERROR_CHARS))
            .filter(|text| !text.is_empty());

        // 整个过程拿着写锁：两条请求并发记录时，不能各自基于旧数组落盘后互相覆盖
        let mut guard = self
            .records
            .write()
            .map_err(|_| GitError::Internal("AI 用量记录被占用，无法写入".into()))?;
        let mut next = guard.clone();
        next.push(record);
        if next.len() > MAX_RECORDS {
            let cut = next.len() - MAX_RECORDS;
            next.drain(0..cut);
        }
        self.persist(&next)?;
        *guard = next;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), GitError> {
        let mut guard = self
            .records
            .write()
            .map_err(|_| GitError::Internal("AI 用量记录被占用，无法清空".into()))?;
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(GitError::Internal(format!(
                    "无法清空 AI 用量记录 {}：{err}",
                    self.path.display()
                )))
            }
        }
        guard.clear();
        Ok(())
    }

    fn persist(&self, records: &[UsageRecord]) -> Result<(), GitError> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(GitError::internal)?;
        }
        let mut body = String::new();
        for record in records {
            let line = serde_json::to_string(record).map_err(GitError::internal)?;
            body.push_str(&line);
            body.push('\n');
        }
        // 同目录临时文件 + rename：写到一半断电不会留下半行坏 JSON
        let temp = self.path.with_extension("jsonl.tmp");
        std::fs::write(&temp, body).map_err(GitError::internal)?;
        std::fs::rename(&temp, &self.path).map_err(GitError::internal)?;
        Ok(())
    }
}

/// 按字符数截断，不按字节：错误文案里有中文，按字节切会切出半个字。
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: u64, ok: bool) -> UsageRecord {
        UsageRecord {
            ts,
            purpose: "commit".into(),
            model: "deepseek-chat".into(),
            endpoint_host: "api.deepseek.com".into(),
            prompt_tokens: 120,
            completion_tokens: 30,
            estimated: false,
            duration_ms: 850,
            ok,
            error: if ok { None } else { Some("超时".into()) },
        }
    }

    #[test]
    fn record_persists_and_reloads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        usage.record(sample(1_000, true)).expect("record");
        usage.record(sample(2_000, false)).expect("record");

        let reopened = Usage::load(dir.path());
        let got = reopened.list();
        assert_eq!(got.len(), 2, "重启后记录还在");
        assert_eq!(got[0].ts, 1_000);
        assert!(got[0].ok);
        assert!(!got[1].ok);
        assert_eq!(got[1].error.as_deref(), Some("超时"));
    }

    #[test]
    fn corrupt_line_is_skipped_without_losing_the_rest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        usage.record(sample(1_000, true)).expect("record");
        let path = dir.path().join(USAGE_FILE);
        let raw = std::fs::read_to_string(&path).expect("read");
        std::fs::write(&path, format!("{raw}{{这不是 JSON\n")).expect("append");
        usage.record(sample(2_000, true)).expect("record");

        let reopened = Usage::load(dir.path());
        assert_eq!(reopened.list().len(), 2, "坏行丢掉，其余保留");
    }

    #[test]
    fn list_is_capped_to_max_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(USAGE_FILE);
        let mut body = String::new();
        for i in 0..(MAX_RECORDS + 5) {
            body.push_str(&serde_json::to_string(&sample(i as u64, true)).expect("json"));
            body.push('\n');
        }
        std::fs::write(&path, body).expect("write");

        let usage = Usage::load(dir.path());
        let got = usage.list();
        assert_eq!(got.len(), MAX_RECORDS);
        assert_eq!(got[0].ts, 5, "丢的是最旧的几条");
    }

    #[test]
    fn clear_removes_file_and_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        usage.record(sample(1_000, true)).expect("record");
        usage.clear().expect("clear");
        assert!(usage.list().is_empty());
        assert!(!dir.path().join(USAGE_FILE).exists());
        // 再清一次不报错
        usage.clear().expect("clear again");
    }

    #[test]
    fn error_text_is_truncated_by_chars() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        let mut record = sample(1_000, false);
        record.error = Some("错".repeat(MAX_ERROR_CHARS + 20));
        usage.record(record).expect("record");
        let got = usage.list();
        let err = got[0].error.as_deref().unwrap_or("");
        assert_eq!(err.chars().count(), MAX_ERROR_CHARS + 1, "截断后带省略号");
        assert!(err.ends_with('…'));
    }
}
