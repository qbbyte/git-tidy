<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { NAlert, NButton, NCard, NEmpty, NInput, NSpace, useDialog, useMessage } from "naive-ui";
import { save } from "@tauri-apps/plugin-dialog";
import { GitTidyError } from "@/api/client";
import {
  changelogBuild,
  changelogPreviousTag,
  changelogReadTarget,
  changelogWrite,
  type AppendResult,
  type Changelog,
  type TargetPreview,
} from "@/api/changelog";
import { useReposStore } from "@/stores/repos";
import { usePrefsStore } from "@/stores/prefs";
import { useWriteStore } from "@/stores/write";
import { requestReleaseNotes } from "@/api/ai";
import { openUrl } from "@tauri-apps/plugin-opener";

/**
 * CHANGELOG 生成与导出（需求 6.5）。
 *
 * 三条硬约束决定了这个页面的形状：
 * 1. 区间默认 `<上一个 tag>..HEAD`，没有 tag 才让人手填起点；
 * 2. 不合规提交不进日志，但必须单独计数并给出跳符合率报告的入口；
 * 3. 写文件前先展示"上面已有 / 下面新增"，路径走系统 dialog 授权。
 */
const repos = useReposStore();
const prefsStore = usePrefsStore();
const writes = useWriteStore();
const message = useMessage();
const dialog = useDialog();

const repoId = computed(() => repos.currentId);
/** 写文件要落进工作区，只读浏览仓库没有工作区，写了也无处可循 */
const canWrite = computed(() => repos.canCommit);

const changelog = ref<Changelog | null>(null);
const from = ref<string | null>(null);
const previousTag = ref<string | null>(null);
const manualFrom = ref("");
const loading = ref(false);
const error = ref<GitTidyError | null>(null);
const copied = ref(false);
/** 写入前的目标文件预览；null 表示还没选路径 */
const preview = ref<TargetPreview | null>(null);
const written = ref<AppendResult | null>(null);

const stats = computed(() => {
  const current = changelog.value;
  if (!current) return "";
  const parts = [`区间 ${current.scanned} 条`, `收录 ${current.included} 条`];
  if (current.skipped.nonConformant > 0) {
    parts.push(`不合规未收录 ${current.skipped.nonConformant} 条`);
  }
  if (current.skipped.merges > 0) {
    parts.push(`排除合并 ${current.skipped.merges} 条`);
  }
  return parts.join(" · ");
});

async function load() {
  if (repoId.value === null) return;
  loading.value = true;
  error.value = null;
  copied.value = false;
  preview.value = null;
  written.value = null;
  try {
    const tag = await changelogPreviousTag(repoId.value);
    previousTag.value = tag;
    // 有上一个 tag 就默认用它；没有就把手填框打开，让人自己挑起点
    from.value = tag;
    await build();
  } catch (err) {
    error.value = asError(err);
  } finally {
    loading.value = false;
  }
}

async function build() {
  if (repoId.value === null) return;
  loading.value = true;
  error.value = null;
  try {
    const start = manualFrom.value.trim() || from.value || undefined;
    changelog.value = await changelogBuild(repoId.value, start ?? undefined);
  } catch (err) {
    error.value = asError(err);
  } finally {
    loading.value = false;
  }
}

async function copy() {
  if (!changelog.value) return;
  try {
    await navigator.clipboard.writeText(changelog.value.markdown);
    copied.value = true;
  } catch (err) {
    error.value = asError(err);
  }
}

/** 导出：同样是写文件，所以走同一条"先预览再落盘"的流程 */
async function chooseTarget(defaultName: string) {
  if (repoId.value === null) return;
  error.value = null;
  const picked = await save({
    defaultPath: defaultName,
    filters: [{ name: "Markdown", extensions: ["md"] }],
  });
  if (!picked) return;
  try {
    preview.value = await changelogReadTarget(picked);
  } catch (err) {
    error.value = asError(err);
  }
}

function confirmWrite() {
  const current = changelog.value;
  const target = preview.value;
  if (!current || !target) return;
  dialog.warning({
    title: "确认追加写入",
    content: `将把本次生成的 ${current.included} 条追加到：\n${target.path}\n\n${
      target.exists ? "文件已有内容会保留在上面。" : "文件不存在，将新建。"
    }`,
    positiveText: "写入",
    negativeText: "取消",
    onPositiveClick: () => write(target),
  });
}

async function write(target: TargetPreview) {
  if (repoId.value === null || !changelog.value) return;
  loading.value = true;
  error.value = null;
  try {
    written.value = await changelogWrite(
      repoId.value,
      target.path,
      changelog.value.markdown,
      // 指纹取自选路径那一刻的预览内容：中途被别人改过就拒写
      target.digest,
    );
    preview.value = null;
    message.success("已写入 " + written.value.path);
  } catch (err) {
    error.value = asError(err);
  } finally {
    loading.value = false;
  }
}

function asError(err: unknown) {
  return err instanceof GitTidyError ? err : new GitTidyError("unknown", String(err));
}

// ---------------------------------------------------------------- 发布

/** 标签指向的提交。发布的是"现在这个 HEAD"，不是区间里的某个中间提交 */
const headSha = computed(() => repos.info?.headCommit ?? null);
const remoteName = computed(
  () => repos.refs.filter((item) => item.kind === "remote")[0]?.name.split("/")[0] ?? "origin",
);

/**
 * 版本号建议：按这一区间里最"重"的那条提交升位。
 *
 * 有 BREAKING → 主版本；有 feat → 次版本；其余只走修订号。建议只是建议，
 * 输入框可改——版本号是用户的决定，工具不该替他拍板。
 */
const suggestedVersion = computed(() => {
  const prev = /^([vV]?)(\d+)\.(\d+)\.(\d+)/.exec(previousTag.value ?? "");
  if (!prev) return "v0.1.0";
  const prefix = prev[1];
  let major = Number(prev[2]);
  let minor = Number(prev[3]);
  let patch = Number(prev[4]);
  const breaking = (changelog.value?.breaking.length ?? 0) > 0;
  const feature =
    changelog.value?.sections.some((section) =>
      section.entries.some((entry) => entry.commitType === "feat"),
    ) ?? false;
  if (breaking) {
    major += 1;
    minor = 0;
    patch = 0;
  } else if (feature) {
    minor += 1;
    patch = 0;
  } else {
    patch += 1;
  }
  return `${prefix}${major}.${minor}.${patch}`;
});

const version = ref("");
const tagMessage = ref("");
/** 用户动过这两个输入框就不再自动改写——自动填的值被手改过之后还要被覆盖是很烦的 */
let versionTouched = false;
let messageTouched = false;

watch(suggestedVersion, (next) => {
  if (!versionTouched) version.value = next;
});
watch(changelog, (current) => {
  if (!current) return;
  // 默认值只在用户没动过的时候补：手改过的版本号与说明不该被下一次生成覆盖
  if (!versionTouched) version.value = suggestedVersion.value;
  if (!messageTouched) tagMessage.value = current.markdown.slice(0, 4000);
});

function onVersionInput(value: string) {
  version.value = value;
  versionTouched = true;
}

function onTagMessageInput(value: string) {
  tagMessage.value = value;
  messageTouched = true;
}

// ---------------------------------------------------------------- 标签说明：AI 生成

const aiConfig = computed(() => prefsStore.prefs?.ai);
/** 只查 endpoint + model：key 不随 prefs_get 返回，缺 key 时由请求自己报错 */
const aiEnabled = computed(() => {
  const ai = aiConfig.value;
  return !!ai && !!ai.endpoint.trim() && !!ai.model.trim();
});

const aiBusy = ref(false);
const aiError = ref<string | null>(null);

/** 把已经分组好的变更清单交给模型，写成一段发布说明 */
async function generateNotes() {
  const config = aiConfig.value;
  const current = changelog.value;
  if (!config || !current || aiBusy.value) return;
  aiBusy.value = true;
  aiError.value = null;
  try {
    const text = await requestReleaseNotes(config, {
      version: version.value.trim(),
      from: current.from,
      breaking: current.breaking.map((entry) => ({
        description: entry.description,
        scope: entry.scope,
      })),
      sections: current.sections.map((section) => ({
        heading: section.heading,
        entries: section.entries.map((entry) => ({
          description: entry.description,
          scope: entry.scope,
        })),
      })),
    });
    // 生成的是草稿：直接填进去，并且标记成"用户已动过"，免得下一次生成覆盖掉它
    tagMessage.value = text;
    messageTouched = true;
  } catch (err) {
    aiError.value = err instanceof Error ? err.message : String(err);
  } finally {
    aiBusy.value = false;
  }
}

const publishing = ref(false);
/** 发布结果。`pushed === false` 是"标签建好了、没推上去"，必须能重试 */
const published = ref<{ tag: string; pushed: boolean } | null>(null);

/** 从远端地址推网页地址。推不出来（比如本地路径做远端）就给 null，界面不摆死链 */
function webUrlFrom(remote: string | null): string | null {
  if (!remote) return null;
  const ssh = /^[\w.-]+@([^:/]+)[:/](.+?)(?:\.git)?$/.exec(remote.trim());
  if (ssh) return `https://${ssh[1]}/${ssh[2]}`;
  const http = /^https?:\/\/([^/]+)\/(.+?)(?:\.git)?$/.exec(remote.trim());
  if (http) return `https://${http[1]}/${http[2]}`;
  return null;
}

const repoWebUrl = computed(() => webUrlFrom(repos.current?.remoteUrl ?? null));
const actionsUrl = computed(() => (repoWebUrl.value ? `${repoWebUrl.value}/actions` : null));
const releasesUrl = computed(() => (repoWebUrl.value ? `${repoWebUrl.value}/releases` : null));

const canPublish = computed(
  () => canWrite.value && headSha.value !== null && !publishing.value && version.value.trim() !== "",
);

/**
 * 按钮为什么是灰的。
 *
 * 之前只绑了 `:disabled`，条件不满足时按钮就是一块点不动的色块，点下去毫无反馈，
 * 用的人只会以为是坏了。把原因写出来，比留一个沉默的禁用态好。
 */
const publishBlocked = computed(() => {
  if (publishing.value) return "";
  if (!canWrite.value) return "只读仓库不能发布：需要工作区才能建标签";
  if (headSha.value === null) return "还没有提交可以打标签";
  if (version.value.trim() === "") return "先填版本号";
  return "";
});

/** 发布自己的错误就地显示：页面顶部的错误条在滚到这张卡时看不见 */
const publishError = ref<string | null>(null);

function confirmPublish() {
  const name = version.value.trim();
  if (!name) return;
  const short = headSha.value?.slice(0, 7) ?? "HEAD";
  dialog.warning({
    title: `发布 ${name}`,
    content:
      `将创建附注标签 ${name} → 指向 ${short}，并推送到 ${remoteName.value}。\n\n` +
      `推上去之后 CI 会按这个标签打包；如果 ${short} 本身还没推，会连这些提交一起推上去。\n` +
      `远端已经有同名标签时会被拒绝（标签不覆盖）。`,
    positiveText: "发布",
    negativeText: "取消",
    onPositiveClick: () => publish(name),
  });
}

async function publish(name: string) {
  publishing.value = true;
  published.value = null;
  publishError.value = null;
  try {
    const result = await writes.publishTag(remoteName.value, name, tagMessage.value.trim());
    if (result === null) {
      const failure = writes.error ?? new GitTidyError("publish", "发布失败");
      error.value = failure;
      publishError.value = failure.message;
      message.error(failure.message);
      return;
    }
    published.value = { tag: result.tag, pushed: result.pushed };
    if (result.pushed) {
      message.success(`已发布 ${result.tag}`);
    } else {
      const failure = writes.error ?? new GitTidyError("publish", "标签已建好，但推送失败");
      error.value = failure;
      publishError.value = `标签 ${result.tag} 已建好，但没推上去：${failure.message}`;
      message.error(`标签已建好，推送失败`);
    }
  } catch (err) {
    // publishTag 自己会兜错，走到这里说明是意料之外的异常；不吞掉，摆出来
    publishError.value = err instanceof Error ? err.message : String(err);
    message.error(publishError.value);
  } finally {
    publishing.value = false;
  }
}

/** 推送失败的补救：标签已经在本地了，只补推送 */
async function retryPush() {
  const tag = published.value?.tag;
  if (!tag) return;
  publishing.value = true;
  try {
    const report = await writes.pushTag(remoteName.value, tag);
    if (report) {
      published.value = { tag, pushed: true };
      error.value = null;
      message.success(`已推送 ${tag}`);
    } else {
      error.value = writes.error ?? new GitTidyError("publish", "推送失败");
    }
  } finally {
    publishing.value = false;
  }
}

onMounted(load);
watch(repoId, load);
</script>

<template>
  <div v-if="repoId === null" class="placeholder">
    <n-empty description="在左侧打开一个仓库" />
  </div>

  <div v-else class="page">
    <header class="head">
      <n-input
        v-model:value="manualFrom"
        size="small"
        style="width: 240px"
        placeholder="起点（tag / rev），留空用上一个 tag"
        clearable
      />
      <span v-if="previousTag" class="muted">上一个 tag：{{ previousTag }}</span>
      <span v-else class="muted">这个仓库还没有 tag，起点要自己填</span>
      <n-button size="small" type="primary" :loading="loading" @click="build">生成</n-button>
      <n-button size="small" :loading="loading" @click="load">按上一个 tag 重来</n-button>
    </header>

    <n-alert v-if="error" type="error" :title="error.message">
      <div>错误码：{{ error.code }}</div>
      <pre v-if="error.detail" class="raw">{{ error.detail }}</pre>
    </n-alert>

    <template v-if="changelog">
      <n-card size="small">
        <div class="head-line">
          <span class="stats">{{ stats }}</span>
          <n-space align="center" size="small">
            <n-button size="small" :disabled="changelog.included === 0" @click="copy">
              {{ copied ? "已复制" : "复制 Markdown" }}
            </n-button>
            <n-button
              size="small"
              :disabled="changelog.included === 0 || !canWrite"
              @click="chooseTarget('CHANGELOG.md')"
            >
              追加写入文件…
            </n-button>
          </n-space>
        </div>

        <n-alert v-if="changelog.truncated" type="warning" :bordered="false">
          区间历史超过统计上限，本次只覆盖最近 {{ changelog.scanned }} 条。想覆盖全量请缩小区间。
        </n-alert>

        <n-alert
          v-if="changelog.skipped.nonConformant > 0"
          type="info"
          :bordered="false"
        >
          有 {{ changelog.skipped.nonConformant }} 条提交不符合本仓库规范，没有进这份日志。
          规范提交才写得成发布说明——去「报告」页看它们卡在哪一条。
        </n-alert>

        <n-alert v-if="!canWrite" type="info" :bordered="false">
          只读浏览的仓库没有工作区，可以复制或导出，但不能写回文件。
        </n-alert>
      </n-card>

      <n-card v-if="preview" title="写入前预览" size="small">
        <n-space vertical size="small">
          <div class="muted">
            目标：{{ preview.path }}
            {{ preview.exists ? `（已存在 ${preview.bytes} 字节）` : "（不存在，将新建）" }}
          </div>
          <div class="split">
            <div class="pane old">
              <div class="pane-label">文件末尾（保留）</div>
              <pre class="code">{{ preview.tail || "（空文件）" }}</pre>
            </div>
            <div class="pane added">
              <div class="pane-label">本次追加</div>
              <pre class="code">{{ changelog.markdown }}</pre>
            </div>
          </div>
          <n-space>
            <n-button size="small" type="primary" :loading="loading" @click="confirmWrite">
              确认写入
            </n-button>
            <n-button size="small" quaternary @click="preview = null">取消</n-button>
          </n-space>
        </n-space>
      </n-card>

      <n-card v-if="written" size="small">
        <n-alert type="success" :bordered="false" :title="`已写入 ${written.path}`">
          <div>{{ written.undoHint }}</div>
          <div class="muted">还原点：{{ written.backupRef }}</div>
        </n-alert>
      </n-card>

      <n-card title="发布" size="small">
        <div class="publish-form">
          <span class="publish-label">版本号</span>
          <div class="publish-version">
            <n-input
              :value="version"
              size="small"
              class="version-input"
              placeholder="v1.2.0"
              @update:value="onVersionInput"
            />
            <span class="muted">建议 {{ suggestedVersion }}</span>
            <span class="publish-meta">
              推到 {{ remoteName }} · 指向 <code class="sha">{{ headSha ? headSha.slice(0, 7) : "—" }}</code>
            </span>
          </div>

          <span class="publish-label publish-label-top">标签说明</span>
          <div class="notes-field">
            <div class="notes-bar">
              <span v-if="!aiEnabled" class="muted">未配置 AI：去「设置 → AI 模型」填接口与模型</span>
              <span v-else-if="tagMessage" class="muted">{{ tagMessage.length }} 字符</span>
              <n-button
                size="tiny"
                secondary
                class="notes-ai"
                :loading="aiBusy"
                :disabled="!aiEnabled || !changelog"
                :title="aiEnabled ? '让模型按这份变更清单写一段发布说明' : '先在「设置 → AI 模型」里填好接口与模型'"
                @click="generateNotes"
              >
                {{ aiBusy ? "生成中…" : "AI 生成" }}
              </n-button>
            </div>
            <n-input
              :value="tagMessage"
              type="textarea"
              size="small"
              :autosize="{ minRows: 4, maxRows: 8 }"
              placeholder="写进附注标签的说明，默认取上面这份变更日志"
              @update:value="onTagMessageInput"
            />
            <n-alert v-if="aiError" type="error" :bordered="false" class="ai-error" :title="aiError" />
            <div class="publish-hint">
              建附注标签 → 推送到远端 → CI 按 <code>v*</code> 标签打包。
              远端已有同名标签会被拒绝，换一个版本号再发。
            </div>
          </div>

          <span />
          <div class="publish-foot">
            <n-alert v-if="publishError" type="error" :bordered="false" class="publish-error">
              {{ publishError }}
            </n-alert>
            <n-space align="center" class="publish-actions">
              <n-button
                type="primary"
                :disabled="!canPublish"
                :loading="publishing"
                @click="confirmPublish"
              >
                发布 {{ version.trim() || "…" }}
              </n-button>
              <n-button
                v-if="published && !published.pushed"
                :loading="publishing"
                @click="retryPush"
              >
                重试推送 {{ published.tag }}
              </n-button>
              <n-button v-if="actionsUrl" quaternary @click="openUrl(actionsUrl)">
                看 CI 进度
              </n-button>
              <n-button v-if="releasesUrl" quaternary @click="openUrl(releasesUrl)">
                Releases
              </n-button>
              <span v-if="publishBlocked" class="muted">{{ publishBlocked }}</span>
            </n-space>
          </div>
        </div>

        <n-alert v-if="published?.pushed" type="success" :bordered="false" class="publish-done">
          已推送 {{ published.tag }}。CI 会按这个标签产出安装包，跑完可以在 Releases 页面下载。
        </n-alert>
      </n-card>

      <n-card title="预览" size="small">
        <pre class="markdown">{{ changelog.markdown }}</pre>
      </n-card>

      <n-card v-if="changelog.skipped.samples.length" title="未收录的提交（前若干条）" size="small">
        <table class="table">
          <tbody>
            <tr v-for="item in changelog.skipped.samples" :key="item.sha">
              <td class="subject" :title="item.subject">{{ item.subject }}</td>
              <td class="author">{{ item.authorName }}</td>
            </tr>
          </tbody>
        </table>
      </n-card>
    </template>
  </div>
</template>

<style scoped>
.page {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.head,
.head-line {
  display: flex;
  align-items: center;
  gap: 10px;
}

/* 窄容器：头部允许换行，避免按钮被挤出屏幕 */
@media (max-width: 700px) {
  .head {
    flex-wrap: wrap;
  }
}

.head-line {
  justify-content: space-between;
  margin-bottom: 8px;
}

.stats {
  font-size: 12px;
  color: var(--text-2);
}

.split {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}

.pane-label {
  font-size: 11px;
  opacity: 0.65;
  margin-bottom: 4px;
}

.old {
  opacity: 0.8;
}

.code,
.markdown {
  margin: 0;
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface-sunken);
  font-size: 12px;
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 320px;
  overflow: auto;
}

.markdown {
  max-height: none;
}

.raw {
  margin: 8px 0 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}

.table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}

.table td {
  padding: 3px 6px;
  border-bottom: 1px solid var(--surface-sunken);
}

.subject {
  max-width: 460px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.author {
  width: 140px;
  opacity: 0.75;
}

.muted {
  font-size: 12px;
  opacity: 0.7;
}

/* 发布区：label 一列 + 内容一列的表单栅格。
   之前是若干 flex 行各排各的，版本号、说明、按钮三块的左边缘互相对不齐，
   label 又与相邻按钮贴在一起像是同一个控件。 */
.publish-form {
  display: grid;
  grid-template-columns: 56px minmax(0, 1fr);
  column-gap: 10px;
  row-gap: 12px;
  align-items: start;
}

.publish-label {
  font-size: 12px;
  color: var(--text-2);
  /* 与小号输入框同高，label 基线与框内文字对齐 */
  line-height: 28px;
}

/* 说明是多行块，它的 label 要贴顶，不要跟着框高居中 */
.publish-label-top {
  line-height: 20px;
  padding-top: 4px;
}

.publish-version {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  min-height: 28px;
}

.version-input {
  width: 160px;
  flex: none;
}

/* 右侧的次要信息：推到哪、指向谁。窗口窄时整块换行，不压扁左侧 */
.publish-meta {
  margin-left: auto;
  font-size: 12px;
  color: var(--text-2);
  opacity: 0.75;
  white-space: nowrap;
}

.publish-meta .sha {
  font-family: var(--font-mono);
  font-size: 11px;
  letter-spacing: 0.02em;
}

.notes-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

/* 输入框上方的工具条：右侧放 AI 生成，与输入框右边缘对齐 */
.notes-bar {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  min-height: 20px;
}

.notes-ai {
  flex: none;
}

/* 说明文字与按钮区之间留出呼吸，别再像之前那样紧贴按钮 */
.publish-hint {
  font-size: 12px;
  line-height: 1.7;
  color: var(--text-2);
  opacity: 0.8;
}

.publish-hint code {
  font-family: var(--font-mono);
  font-size: 11px;
}

.publish-actions {
  margin-top: 2px;
  flex-wrap: wrap;
  row-gap: 6px;
}

.publish-foot {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}

.publish-error {
  margin: 0;
}

.publish-done {
  margin-top: 12px;
}

.placeholder {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 60vh;
}
</style>
