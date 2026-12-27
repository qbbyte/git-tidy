use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::error::GitError;

/// 用量记录文件名：与 `preferences.json` / `.ai_key` 同目录，跟着存储根走。
const USAGE_FILE: &str = "ai_usage.jsonl";
/// 累计汇总文件名：明细超过上限被裁掉时，累计数不能跟着缩水。
const TOTALS_FILE: &str = "ai_usage_totals.json";
/// 最多保留这么多条：一次请求一条，2000 条够回看很久；超出时丢最旧的。
pub const MAX_RECORDS: usize = 2000;
/// `by_day` 只服务界面的 1/7/30 天窗口，留 60 天余量；再旧的日期桶直接丢掉，
/// 否则累计文件会随天数无限变大、每次记录都要重写整份。
const MAX_TOTAL_DAYS: usize = 60;
/// 失败原因只留一小段：它是给人看的线索，不是完整日志。
const MAX_ERROR_CHARS: usize = 300;
/// `by_purpose` / `by_model` 最多保留这么多个键；再多就归并到 `OTHER_TOTAL_KEY`。
/// 模型名写错或频繁切换时，否则累计文件会随键数一直变大、每次记录都要重写整份。
const MAX_TOTAL_KEYS: usize = 64;
/// 超出键数上限后的归并桶（保留总次数与 token，只是不再区分具体名称）。
const OTHER_TOTAL_KEY: &str = "（其它）";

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
    /// 本地日期 `YYYY-MM-DD`（前端按本地时区生成，用于按天汇总）
    pub day: String,
    /// 失败但服务端明确回了 usage 的请求：token 仍计入消耗（实际已计费）
    pub billed: bool,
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
            day: String::new(),
            billed: false,
            duration_ms: 0,
            ok: true,
            error: None,
        }
    }
}

/// 单个维度（某用途 / 某模型）的累计用量。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageBucket {
    pub requests: u64,
    pub failed: u64,
    /// 失败但服务端回了 usage（已计费）的请求数；与 failed 有重叠，用于把 token 消耗对平
    pub billed: u64,
    pub estimated: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl UsageBucket {
    fn add(&mut self, record: &UsageRecord) {
        self.requests += 1;
        if !record.ok {
            self.failed += 1;
            if record.billed {
                self.billed += 1;
            }
        }
        // 失败且没有服务端 usage 的请求不计 token；billed 的失败请求按返回的 usage 计
        if !(record.ok || record.billed) {
            return;
        }
        if record.estimated {
            self.estimated += 1;
        }
        self.prompt_tokens += record.prompt_tokens as u64;
        self.completion_tokens += record.completion_tokens as u64;
    }
}

/// 全部历史（不受明细上限影响）的累计用量与分维度汇总。
///
/// `by_day` 再套一份同样的结构按天分桶（历史每天一条，量很小），
/// 这样「近 7 天 / 近 30 天」不再依赖最多 2000 条明细，也能按模型算费用。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageTotals {
    pub requests: u64,
    pub failed: u64,
    pub estimated: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub by_purpose: BTreeMap<String, UsageBucket>,
    pub by_model: BTreeMap<String, UsageBucket>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_day: BTreeMap<String, UsageTotals>,
}

impl UsageTotals {
    /// 只累加总计数与用途 / 模型分桶，不再递归写 `by_day`。
    fn add_plain(&mut self, record: &UsageRecord) {
        self.requests += 1;
        if !record.ok {
            self.failed += 1;
        }
        if record.ok || record.billed {
            if record.estimated {
                self.estimated += 1;
            }
            self.prompt_tokens += record.prompt_tokens as u64;
            self.completion_tokens += record.completion_tokens as u64;
        }
        let purpose_key = bucket_key(&self.by_purpose, &record.purpose);
        self.by_purpose.entry(purpose_key).or_default().add(record);
        let model_key = bucket_key(&self.by_model, &record.model);
        self.by_model.entry(model_key).or_default().add(record);
    }

    fn add(&mut self, record: &UsageRecord) {
        self.add_plain(record);
        if !record.day.is_empty() {
            self.by_day
                .entry(record.day.clone())
                .or_default()
                .add_plain(record);
        }
    }

    /// 日期桶超过上限时丢最早的（key 是 `YYYY-MM-DD`，字典序即时间序）。
    /// 只动 `by_day`，顶层累计与用途 / 模型分桶不受影响。
    fn prune_days(&mut self) {
        while self.by_day.len() > MAX_TOTAL_DAYS {
            self.by_day.pop_first();
        }
    }
}

/// 键数没到上限、或键已存在时用原键；否则归并到「其它」桶。
/// 首次插入「其它」桶时可能临时到 `MAX_TOTAL_KEYS + 1`，之后再满也不会继续增长。
fn bucket_key(map: &BTreeMap<String, UsageBucket>, key: &str) -> String {
    if map.contains_key(key) || map.len() < MAX_TOTAL_KEYS {
        key.to_string()
    } else {
        OTHER_TOTAL_KEY.to_string()
    }
}

struct UsageState {
    records: Vec<UsageRecord>,
    totals: UsageTotals,
}

/// 本机 AI 用量存储：内存里一份（明细 + 累计），磁盘上明细 JSONL + 累计 JSON。
///
/// 为什么不用 localStorage：换 webview / 清缓存就把账清空了；而这是要跨月看的累计数。
/// 为什么用 JSONL 而不是 SQLite：数据量很小（请求频率低），纯文本坏一行只丢一行，
/// 也方便用户自己打开核对。
pub struct Usage {
    path: PathBuf,
    totals_path: PathBuf,
    state: RwLock<UsageState>,
}

impl Usage {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(USAGE_FILE);
        let totals_path = dir.join(TOTALS_FILE);
        let mut records: Vec<UsageRecord> = match std::fs::read_to_string(&path) {
            Ok(raw) => raw
                .lines()
                .filter(|line| !line.trim().is_empty())
                .filter_map(|line| serde_json::from_str::<UsageRecord>(line).ok())
                .collect(),
            Err(_) => Vec::new(),
        };
        // 并发请求落盘顺序可能与时间戳不一致：稳定排序，不改变同毫秒记录的相对顺序
        records.sort_by_key(|record| record.ts);

        // 累计文件存在就信它；不存在（老版本 / 首次升级）就从现有明细重算一份基线。
        // 注意这里先按完整未裁剪的明细算，再裁记录，首次升级不会把累计数先缩水一次。
        let mut totals = match std::fs::read_to_string(&totals_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<UsageTotals>(&raw).ok())
        {
            Some(totals) => totals,
            None => {
                let mut computed = UsageTotals::default();
                for record in &records {
                    computed.add(record);
                }
                computed
            }
        };
        // 老版本写下的累计文件可能已经攒了很多天，读进来顺手裁到上限
        totals.prune_days();

        if records.len() > MAX_RECORDS {
            let cut = records.len() - MAX_RECORDS;
            records.drain(0..cut);
        }
        Self {
            path,
            totals_path,
            state: RwLock::new(UsageState { records, totals }),
        }
    }

    pub fn list(&self) -> Vec<UsageRecord> {
        self.state
            .read()
            .map(|guard| guard.records.clone())
            .unwrap_or_default()
    }

    pub fn totals(&self) -> UsageTotals {
        self.state
            .read()
            .map(|guard| guard.totals.clone())
            .unwrap_or_default()
    }

    /// 追加一条并落盘。先写盘、成功后再换内存里的那份：
    /// 落盘失败时内存不留下盘上没有的记录，界面与磁盘不会对不上。
    pub fn record(&self, mut record: UsageRecord) -> Result<(), GitError> {
        record.purpose = record.purpose.trim().to_string();
        record.model = record.model.trim().to_string();
        record.endpoint_host = record.endpoint_host.trim().to_string();
        record.day = record.day.trim().to_string();
        record.error = record
            .error
            .map(|text| truncate_chars(text.trim(), MAX_ERROR_CHARS))
            .filter(|text| !text.is_empty());
        if !record.ok {
            if record.billed {
                // 服务端明确回了 usage：实际已经计费，token 按返回数值保留
                record.estimated = false;
            } else {
                // 失败且没有 usage：只记次数、耗时与原因，token 对账不该把没生成内容的尝试算进去
                record.prompt_tokens = 0;
                record.completion_tokens = 0;
                record.estimated = false;
            }
        }

        // 整个过程拿着写锁：两条请求并发记录时，不能各自基于旧数组落盘后互相覆盖
        let mut guard = self
            .state
            .write()
            .map_err(|_| GitError::Internal("AI 用量记录被占用，无法写入".into()))?;
        // 系统时钟回拨时不让新记录的 ts 倒退：否则会按时间排进历史中间，
        // 「最近请求」不置顶，按时间的稳定排序也会把新记录挤走
        if let Some(last) = guard.records.last() {
            if record.ts < last.ts {
                record.ts = last.ts;
                // 日期桶要跟着对齐后的 ts 走：上一条就是在 last.ts 记下的，
                // 它的 day 正是那个时刻的本地日期；不覆盖的话 by_day 会多出一个"过去"的桶
                if !last.day.is_empty() {
                    record.day = last.day.clone();
                }
            }
        }
        let mut next_records = guard.records.clone();
        next_records.push(record.clone());
        next_records.sort_by_key(|item| item.ts);
        if next_records.len() > MAX_RECORDS {
            let cut = next_records.len() - MAX_RECORDS;
            next_records.drain(0..cut);
        }
        let mut next_totals = guard.totals.clone();
        next_totals.add(&record);
        next_totals.prune_days();

        self.persist_records(&next_records)?;
        if let Err(err) = self.persist_totals(&next_totals) {
            // 累计写入失败时把明细文件恢复成写入前的内容：
            // 不能让磁盘上明细多一条、累计却没算，重启后两边对不上
            let _ = self.persist_records(&guard.records);
            return Err(err);
        }
        guard.records = next_records;
        guard.totals = next_totals;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), GitError> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GitError::Internal("AI 用量记录被占用，无法清空".into()))?;
        // 先删累计再删明细：若第二步失败，磁盘上只剩明细，下次启动会从明细重建累计，
        // 与内存里的状态一致；反过来会留下"明细空、累计在"的错账
        for path in [&self.totals_path, &self.path] {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(GitError::Internal(format!(
                        "无法清空 AI 用量记录 {}：{err}",
                        path.display()
                    )))
                }
            }
        }
        guard.records.clear();
        guard.totals = UsageTotals::default();
        Ok(())
    }

    fn persist_records(&self, records: &[UsageRecord]) -> Result<(), GitError> {
        let mut body = String::new();
        for record in records {
            let line = serde_json::to_string(record).map_err(GitError::internal)?;
            body.push_str(&line);
            body.push('\n');
        }
        write_atomic(&self.path, &body)
    }

    fn persist_totals(&self, totals: &UsageTotals) -> Result<(), GitError> {
        // 机器自己读写的累计文件用紧凑 JSON：每次记录都要整份重写，省掉缩进空白
        let body = serde_json::to_string(totals).map_err(GitError::internal)?;
        write_atomic(&self.totals_path, &body)
    }
}

/// 同目录临时文件 + rename：写到一半断电不会留下半截文件。
pub(crate) fn write_atomic(path: &Path, body: &str) -> Result<(), GitError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(GitError::internal)?;
    }
    let temp = path.with_extension(format!(
        "{}tmp",
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| format!("{ext}."))
            .unwrap_or_default()
    ));
    std::fs::write(&temp, body).map_err(GitError::internal)?;
    if let Err(err) = std::fs::rename(&temp, path) {
        // 重命名失败（目标被占成目录等）别把临时文件留在数据目录里
        let _ = std::fs::remove_file(&temp);
        return Err(GitError::internal(err));
    }
    Ok(())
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
            day: "2026-12-27".into(),
            billed: false,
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
        let totals = reopened.totals();
        assert_eq!(totals.requests, 2);
        assert_eq!(totals.failed, 1);
        assert_eq!(totals.prompt_tokens, 120, "成功那条才算 token");
        assert_eq!(totals.completion_tokens, 30);
    }

    #[test]
    fn failed_record_tokens_are_zeroed_and_excluded_from_totals() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        let mut failed = sample(1_000, false);
        failed.prompt_tokens = 999;
        failed.completion_tokens = 888;
        failed.estimated = true;
        usage.record(failed).expect("record");

        let got = usage.list();
        assert_eq!(got[0].prompt_tokens, 0, "失败记录 token 归零");
        assert_eq!(got[0].completion_tokens, 0);
        assert!(!got[0].estimated, "失败的估算标记也清掉");
        let totals = usage.totals();
        assert_eq!(totals.requests, 1);
        assert_eq!(totals.failed, 1);
        assert_eq!(totals.prompt_tokens, 0);
        assert_eq!(totals.completion_tokens, 0);
        let bucket = totals.by_model.get("deepseek-chat").expect("model bucket");
        assert_eq!(bucket.requests, 1);
        assert_eq!(bucket.failed, 1);
        assert_eq!(bucket.prompt_tokens, 0);
    }

    #[test]
    fn totals_survive_record_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(USAGE_FILE);
        let mut body = String::new();
        for i in 0..MAX_RECORDS {
            body.push_str(&serde_json::to_string(&sample(i as u64, true)).expect("json"));
            body.push('\n');
        }
        std::fs::write(&path, body).expect("write");

        let usage = Usage::load(dir.path());
        assert_eq!(usage.list().len(), MAX_RECORDS);
        usage
            .record(sample(MAX_RECORDS as u64, true))
            .expect("record");

        let reopened = Usage::load(dir.path());
        assert_eq!(reopened.list().len(), MAX_RECORDS, "明细仍被裁剪");
        assert_eq!(reopened.list()[0].ts, 1, "最旧一条被丢掉");
        let totals = reopened.totals();
        assert_eq!(
            totals.requests as usize,
            MAX_RECORDS + 1,
            "累计不随明细裁剪缩水"
        );
        assert_eq!(totals.prompt_tokens as usize, (MAX_RECORDS + 1) * 120);
        let by_purpose = totals.by_purpose.get("commit").expect("purpose bucket");
        assert_eq!(by_purpose.requests as usize, MAX_RECORDS + 1);
    }

    #[test]
    fn legacy_file_without_totals_rebuilds_full_totals_before_trimming() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(USAGE_FILE);
        let mut body = String::new();
        for i in 0..(MAX_RECORDS + 5) {
            body.push_str(&serde_json::to_string(&sample(i as u64, true)).expect("json"));
            body.push('\n');
        }
        std::fs::write(&path, body).expect("write");

        let usage = Usage::load(dir.path());
        assert_eq!(usage.list().len(), MAX_RECORDS);
        assert_eq!(usage.totals().requests as usize, MAX_RECORDS + 5);
    }

    #[test]
    fn records_are_sorted_by_time_on_load() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(USAGE_FILE);
        let body = format!(
            "{}\n{}\n",
            serde_json::to_string(&sample(3_000, true)).expect("json"),
            serde_json::to_string(&sample(1_000, true)).expect("json")
        );
        std::fs::write(&path, body).expect("write");

        let usage = Usage::load(dir.path());
        let got = usage.list();
        assert_eq!(got[0].ts, 1_000);
        assert_eq!(got[1].ts, 3_000);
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
    fn clear_removes_files_and_totals() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        usage.record(sample(1_000, true)).expect("record");
        usage.clear().expect("clear");
        assert!(usage.list().is_empty());
        assert_eq!(usage.totals(), UsageTotals::default());
        assert!(!dir.path().join(USAGE_FILE).exists());
        assert!(!dir.path().join(TOTALS_FILE).exists());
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

    #[test]
    fn billed_failure_keeps_server_usage_tokens() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        let mut failed = sample(1_000, false);
        failed.prompt_tokens = 50;
        failed.completion_tokens = 10;
        failed.estimated = true;
        failed.billed = true;
        usage.record(failed).expect("record");

        let got = usage.list();
        assert_eq!(got[0].prompt_tokens, 50, "billed 失败保留服务端 usage");
        assert_eq!(got[0].completion_tokens, 10);
        assert!(!got[0].estimated, "服务端 usage 是准确值，不是估算");
        let totals = usage.totals();
        assert_eq!(totals.failed, 1);
        assert_eq!(totals.prompt_tokens, 50);
        assert_eq!(totals.completion_tokens, 10);
        let bucket = totals.by_model.get("deepseek-chat").expect("model bucket");
        assert_eq!(bucket.failed, 1);
        assert_eq!(bucket.billed, 1, "已计费的失败单独计数，用于未计价提示");
        assert_eq!(bucket.prompt_tokens, 50);
    }

    #[test]
    fn totals_track_daily_buckets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        let mut first = sample(1_000, true);
        first.day = "2026-12-26".into();
        usage.record(first).expect("record");
        let mut failed = sample(2_000, false);
        failed.day = "2026-12-27".into();
        usage.record(failed).expect("record");
        let mut third = sample(3_000, true);
        third.day = "2026-12-27".into();
        usage.record(third).expect("record");

        let reopened = Usage::load(dir.path());
        let totals = reopened.totals();
        let day26 = totals.by_day.get("2026-12-26").expect("day26 bucket");
        assert_eq!(day26.requests, 1);
        assert_eq!(day26.prompt_tokens, 120);
        let day27 = totals.by_day.get("2026-12-27").expect("day27 bucket");
        assert_eq!(day27.requests, 2);
        assert_eq!(day27.failed, 1);
        assert_eq!(day27.prompt_tokens, 120, "失败且未计费的那条不计 token");
        assert_eq!(
            day26.prompt_tokens + day27.prompt_tokens,
            totals.prompt_tokens
        );
    }

    #[test]
    fn record_time_does_not_go_backwards() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        let mut first = sample(5_000, true);
        first.day = "2026-12-28".into();
        usage.record(first).expect("record");
        let mut late = sample(1_000, true);
        late.model = "latest".into();
        late.day = "2026-12-27".into();
        usage.record(late).expect("record");

        let got = usage.list();
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].model, "latest", "时钟回拨时新记录仍排在最后");
        assert_eq!(got[1].ts, 5_000, "ts 被拉到不早于上一条");
        assert_eq!(got[1].day, "2026-12-28", "day 跟着对齐后的 ts 走");
        let totals = usage.totals();
        assert_eq!(totals.by_day.len(), 1, "不会多出一个过去日期的桶");
        let day = totals.by_day.get("2026-12-28").expect("day bucket");
        assert_eq!(day.requests, 2);
    }

    #[test]
    fn totals_write_failure_rolls_back_records_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        usage.record(sample(1_000, true)).expect("record");
        // 把累计文件路径占成目录：写入的临时文件 rename 不过去，制造累计落盘失败
        let totals_path = dir.path().join(TOTALS_FILE);
        std::fs::remove_file(&totals_path).expect("remove totals");
        std::fs::create_dir(&totals_path).expect("mkdir");

        assert!(
            usage.record(sample(2_000, true)).is_err(),
            "累计写不进去就整体失败"
        );
        assert_eq!(usage.list().len(), 1, "内存不更新");
        let reopened = Usage::load(dir.path());
        assert_eq!(reopened.list().len(), 1, "明细文件也回滚，不会多出一条");
        assert_eq!(reopened.list()[0].ts, 1_000);
    }

    #[test]
    fn daily_buckets_are_pruned_beyond_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        let day_of = |i: usize| format!("2026-{:02}-{:02}", i / 28 + 1, i % 28 + 1);
        let total = MAX_TOTAL_DAYS + 5;
        for i in 0..total {
            let mut record = sample((i + 1) as u64, true);
            record.day = day_of(i);
            usage.record(record).expect("record");
        }

        let totals = usage.totals();
        assert_eq!(totals.by_day.len(), MAX_TOTAL_DAYS, "日期桶被裁到上限");
        assert!(
            !totals.by_day.contains_key(&day_of(0)),
            "最早的日期桶被丢掉"
        );
        assert!(
            totals.by_day.contains_key(&day_of(total - 1)),
            "最新一天还在"
        );
        assert_eq!(totals.requests as usize, total, "顶层累计不受日期裁剪影响");
        assert_eq!(
            totals.prompt_tokens as usize,
            total * 120,
            "顶层 token 累计不受日期裁剪影响"
        );

        // 重启后重新读盘：累计文件里也只有上限那么多天
        let reopened = Usage::load(dir.path());
        assert_eq!(reopened.totals().by_day.len(), MAX_TOTAL_DAYS);
        assert_eq!(reopened.totals().requests as usize, total);
    }

    #[test]
    fn model_buckets_are_folded_beyond_key_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = Usage::load(dir.path());
        let total = MAX_TOTAL_KEYS + 10;
        for i in 0..total {
            let mut record = sample((i + 1) as u64, true);
            record.model = format!("model-{i}");
            usage.record(record).expect("record");
        }

        let totals = usage.totals();
        assert!(
            totals.by_model.len() <= MAX_TOTAL_KEYS + 1,
            "模型分桶数量被限制在上限附近"
        );
        let other = totals
            .by_model
            .get(OTHER_TOTAL_KEY)
            .expect("overflow bucket");
        assert_eq!(other.requests, 10, "超出上限的模型归并到其它桶");
        assert_eq!(other.prompt_tokens, 10 * 120);
        assert_eq!(totals.requests as usize, total, "顶层累计完整");
        assert_eq!(
            totals.by_model.values().map(|b| b.requests).sum::<u64>() as usize,
            total,
            "各桶合计与顶层一致，归并没有丢数"
        );
    }
}
