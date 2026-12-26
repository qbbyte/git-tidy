<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import dayjs from "dayjs";
import { NAlert, NButton, NEmpty, NSelect, NSpin, NTab, NTabs, useMessage } from "naive-ui";
import FileTree from "@/components/FileTree.vue";
import BlameView from "@/components/BlameView.vue";
import { useBrowseStore } from "@/stores/browse";
import { useDetailStore } from "@/stores/detail";
import { useReposStore } from "@/stores/repos";
import { formatBytes } from "@/format";
import { usePaneDivider } from "@/composables/usePaneDivider";
import { useExternalEditor } from "@/composables/useExternalEditor";
import { wrapError } from "@/api/client";
import { lfsPull, lfsStatus, type LfsStatus } from "@/api/lfs";
import type { TreeEntry } from "@/api/file";

/**
 * 「文件」页（§7.6）：左边是某个修订的文件树，右边是选中文件的三种看法。
 *
 * 整页只读浏览，不碰工作区也不碰索引——所以 browse（treeless）仓库同样能用，
 * 缺 blob 时 git 会按需向远程取（§4 的那条例外）。
 */
const repos = useReposStore();
const browse = useBrowseStore();
const detail = useDetailStore();
const router = useRouter();
const { editorConfigured, open: openInEditor } = useExternalEditor();

const repoId = computed(() => repos.currentId);

/**
 * 文件树栏的宽度，单位是像素而不是比例。
 *
 * 导航栏不该跟着窗口一起变宽：宽屏上把它拉长只会让文件名那一列凭空多出几百像素空白，
 * 而文件正文才是要宽的那一个。
 */
const split = ref<HTMLElement | null>(null);
const divider = usePaneDivider({
  container: split,
  storageKey: "git-tidy:files:split",
  fallback: 320,
  min: 220,
  max: 520,
  unit: "px",
});
const tab = ref<"content" | "blame" | "history">("content");

/** rev 补全：HEAD 加全部引用（分支、远程跟踪分支、标签） */
const revOptions = computed(() => [
  { label: "HEAD（当前提交）", value: "HEAD" },
  ...repos.refs.map((ref) => ({
    label: `${
      ref.kind === "tag" ? "标签" : ref.kind === "remote" ? "远程" : "分支"
    } ${ref.name}`,
    value: ref.name,
  })),
]);

const file = computed(() => browse.entry);
const message = useMessage();

/** Git LFS 概况：只在仓库用了 LFS 时才出现顶部提示条 */
const lfs = ref<LfsStatus | null>(null);
const lfsPulling = ref(false);
let lfsSeq = 0;

async function loadLfs(id: number) {
  const mine = ++lfsSeq;
  try {
    const got = await lfsStatus(id);
    if (mine === lfsSeq) lfs.value = got;
  } catch {
    // 概况只是提示条：读不到就不显示，不该让文件页主体跟着报错
    if (mine === lfsSeq) lfs.value = null;
  }
}

/** 提示条上的那句话：按「有没有装 git-lfs / 缺不缺对象」分支 */
const lfsSummary = computed(() => {
  const s = lfs.value;
  if (s === null || !s.usesLfs) return "";
  if (!s.installed) {
    return s.tracked > 0
      ? `此仓库使用了 Git LFS（HEAD 中有 ${s.tracked} 个受管文件），但本机未检测到 git-lfs：仓库里保存的是指针文本，缺失对象无法拉取，工作区里的指针也无法还原。`
      : "此仓库配置了 Git LFS 跟踪规则，但本机未检测到 git-lfs：仓库里保存的是指针文本，无法拉取或还原。";
  }
  if (s.tracked === 0) return "此仓库配置了 Git LFS 跟踪规则，当前修订里还没有受管文件。";
  if (s.missing > 0) {
    return `HEAD 中有 ${s.tracked} 个 LFS 文件，其中 ${s.missing} 个对象本地缺失（工作区里可能还是指针文本）。`;
  }
  return `HEAD 中有 ${s.tracked} 个 LFS 文件，本地对象齐全。`;
});

/** 当前选中文件的正文是一份 LFS 指针时，给提示卡用的信息 */
const contentLfs = computed(() => browse.content?.lfs ?? null);
const canPullLfs = computed(
  () =>
    lfs.value?.installed === true &&
    lfs.value.missing > 0 &&
    lfs.value.usesLfs &&
    repos.current?.kind === "worktree",
);

/** 拉取缺失对象：git lfs pull 会出网，并把工作区里缺对象的指针文件还原成真实内容 */
async function pullLfs() {
  const id = repoId.value;
  if (id === null || lfsPulling.value) return;
  lfsPulling.value = true;
  try {
    const got = await lfsPull(id);
    if (repoId.value !== id) return;
    lfs.value = got;
    message.success(
      got.missing === 0
        ? "LFS 对象已拉取，缺失已补齐"
        : `LFS 对象已拉取，仍有 ${got.missing} 个缺失`,
    );
    // 工作区文件可能已被还原成真实内容：重读文件树与当前文件的预览
    await browse.loadTree(id);
    const current = browse.entry;
    if (current !== null) {
      const updated = browse.entries.find((entry) => entry.path === current.path);
      if (updated) void browse.openFile(id, updated);
    }
    void repos.refreshAll();
  } catch (err) {
    message.error(wrapError(err).message);
  } finally {
    lfsPulling.value = false;
  }
}

/** 打开的是工作区里的那个文件，不是上面所选修订里的快照（只在有工作区的仓库摆这个入口） */
function openCurrentInEditor() {
  if (file.value === null) return;
  void openInEditor(file.value.path);
}

/** 子模块指针没有正文与归属，LFS 文件只有指针、归属没有意义，页签就别摆出能点的样子 */
const tabs = computed(() => {
  if (file.value === null) return [];
  if (file.value.kind === "commit") return [{ name: "history", label: "历史" }];
  if (file.value.lfs) {
    return [
      { name: "content", label: "内容" },
      { name: "history", label: "历史" },
    ];
  }
  return [
    { name: "content", label: "内容" },
    { name: "blame", label: "归属" },
    { name: "history", label: "历史" },
  ];
});

function pick(entry: TreeEntry) {
  if (repoId.value === null) return;
  // 再点一次同一个文件就收起来：右半边不该由一次误点长期占着
  if (browse.path === entry.path) {
    browse.closeFile();
    return;
  }
  void browse.openFile(repoId.value, entry);
}

function changeRev(value: string) {
  if (repoId.value === null) return;
  void browse.setRev(repoId.value, value);
}

function retryBlame() {
  if (repoId.value === null || file.value === null) return;
  void browse.openFile(repoId.value, file.value);
}

/**
 * 跳到那条提交的详情。
 *
 * 走详情状态而不是自己渲染：改动清单与逐行差异已经在那一栏里实现了（§7.4/§7.5），
 * 这一页再做一份就是两套渲染。行数据不在这页的列表里，所以详情那边会自己取一次。
 */
function jumpToCommit(sha: string) {
  const id = repoId.value;
  if (id === null) return;
  void detail.open(id, sha, null);
  void router.push({ name: "history" });
}

onMounted(async () => {
  if (repos.repos.length === 0) await repos.load();
  if (repoId.value !== null) {
    await browse.loadTree(repoId.value);
    void loadLfs(repoId.value);
  }
});

watch(repoId, (id) => {
  browse.closeFile();
  lfs.value = null;
  if (id !== null) {
    void browse.loadTree(id);
    void loadLfs(id);
  }
});

watch(
  () => file.value?.path,
  () => {
    tab.value = "content";
  },
);
</script>

<template>
  <div class="page">
    <n-empty v-if="repoId === null" description="在左侧添加或打开一个仓库" class="placeholder" />

    <template v-else>
      <div class="bar">
        <n-select
          :value="browse.rev"
          :options="revOptions"
          size="small"
          filterable
          tag
          class="rev"
          @update:value="changeRev"
        />
        <span class="muted">共 {{ browse.entries.length }} 个文件</span>
        <span v-if="browse.treeLoading" class="muted">读取中…</span>
      </div>

      <div v-if="lfs && lfs.usesLfs" class="lfs-bar">
        <span class="lfs-mark">Git LFS</span>
        <span class="lfs-text">{{ lfsSummary }}</span>
        <span v-if="lfs.installed && lfs.version" class="muted lfs-ver">
          git-lfs {{ lfs.version }}
        </span>
        <n-button
          v-if="canPullLfs"
          size="small"
          quaternary
          :loading="lfsPulling"
          title="运行 git lfs pull：下载缺失对象，并把工作区里的指针文件还原成真实内容（需要联网）"
          @click="pullLfs"
        >
          拉取缺失对象
        </n-button>
        <span v-else-if="lfs.installed && lfs.missing > 0" class="muted">
          只读浏览仓库没有工作区，无法拉取
        </span>
      </div>

      <div ref="split" class="split" :class="{ resizing: divider.dragging.value }">
        <section class="pane" :style="{ width: `${divider.size.value}px` }">
          <n-alert v-if="browse.treeError" type="error" :title="browse.treeError.message">
            <div>错误码：{{ browse.treeError.code }}</div>
            <pre v-if="browse.treeError.detail" class="raw-output">{{ browse.treeError.detail }}</pre>
          </n-alert>
          <file-tree
            v-else
            :entries="browse.entries"
            :loading="browse.treeLoading"
            :selected="browse.path"
            @pick="pick"
          />
        </section>

        <div
          class="divider"
          role="separator"
          aria-orientation="vertical"
          :aria-valuenow="Math.round(divider.size.value)"
          title="拖动调宽窄，双击恢复默认"
          @pointerdown="divider.onPointerDown"
          @dblclick="divider.reset"
        />

        <section class="detail">
          <n-empty v-if="file === null" description="点左边的一个文件" class="placeholder" />

          <template v-else>
            <div class="head">
              <span class="path">{{ file.path }}</span>
              <span class="muted">{{ file.mode }}</span>
              <span v-if="file.size !== undefined" class="muted">{{ formatBytes(file.size) }}</span>
              <span
                v-if="file.lfs"
                class="lfs-tag"
                :title="
                  file.lfs.downloaded
                    ? 'Git LFS 文件：Git 里保存的是指针，大小按指针里的真实内容算'
                    : 'Git LFS 文件：本地对象尚未下载，大小按指针里的真实内容算'
                "
              >
                LFS{{ file.lfs.downloaded ? "" : " · 未下载" }}
              </span>
              <n-button
                v-if="editorConfigured && repos.canCommit && file.kind !== 'commit'"
                class="open-editor"
                size="small"
                quaternary
                title="用外部编辑器打开工作区里的这个文件（不是上面所选修订里的快照）"
                @click="openCurrentInEditor"
              >
                在编辑器中打开
              </n-button>
            </div>

            <n-tabs v-model:value="tab" type="line" size="small" class="tabs">
              <n-tab v-for="item in tabs" :key="item.name" :name="item.name">
                {{ item.label }}
              </n-tab>
            </n-tabs>

            <div class="body">
              <template v-if="tab === 'content'">
                <div v-if="browse.contentLoading" class="waiting">
                  <n-spin size="small" />
                  <span class="muted">正在读这个修订里的内容…</span>
                </div>
                <n-alert
                  v-else-if="browse.contentError"
                  type="error"
                  :title="browse.contentError.message"
                  class="block"
                >
                  <div>错误码：{{ browse.contentError.code }}</div>
                </n-alert>
                <div v-else-if="contentLfs" class="lfs-card">
                  <div class="lfs-card-head">
                    <span class="lfs-card-title">由 Git LFS 管理</span>
                    <span class="muted">{{ formatBytes(contentLfs.size) }}</span>
                  </div>
                  <p class="lfs-card-note">
                    Git 里保存的是下面这段指针，真实内容在 LFS 对象存储里。逐行归属对指针文本没有意义，
                    所以这个文件不提供归属视图。
                  </p>
                  <div class="lfs-field">
                    <span class="lfs-k">对象</span>
                    <code class="lfs-oid">sha256:{{ contentLfs.oid }}</code>
                  </div>
                  <div class="lfs-field">
                    <span class="lfs-k">本地</span>
                    <span class="lfs-v">
                      {{
                        contentLfs.downloaded
                          ? "对象已下载到 .git/lfs/objects"
                          : "对象尚未下载，本地还没有真实内容"
                      }}
                    </span>
                  </div>
                </div>
                <div v-else-if="browse.content?.binary" class="notice muted">
                  二进制内容，不能按行看（{{ formatBytes(browse.content.size) }}）。
                </div>
                <template v-else-if="browse.content">
                  <div v-if="browse.content.truncated" class="notice">
                    文件超过一次显示的闸门，只给前一段（共 {{ formatBytes(browse.content.size) }}）。
                  </div>
                  <pre class="text">{{ browse.content.text }}</pre>
                </template>
              </template>

              <blame-view
                v-else-if="tab === 'blame'"
                :blame="browse.blame"
                :loading="browse.blameLoading"
                :error="browse.blameError"
                @pick="jumpToCommit"
                @retry="retryBlame"
              />

              <div v-else class="history">
                <div v-if="browse.historyLoading" class="waiting">
                  <n-spin size="small" />
                  <span class="muted">正在读这个文件的全部改动…</span>
                </div>
                <n-alert
                  v-else-if="browse.historyError"
                  type="error"
                  :title="browse.historyError.message"
                  class="block"
                >
                  <div>错误码：{{ browse.historyError.code }}</div>
                </n-alert>
                <n-empty v-else-if="browse.history.length === 0" description="没有改动记录" />
                <div v-for="commit in browse.history" :key="commit.id" class="commit">
                  <code class="sha">{{ commit.id.slice(0, 8) }}</code>
                  <span class="subject" :title="commit.subject">{{ commit.subject }}</span>
                  <span class="muted">{{ commit.authorName }}</span>
                  <span class="muted">{{ dayjs(commit.time * 1000).format("YYYY-MM-DD") }}</span>
                  <n-button size="small" quaternary @click="jumpToCommit(commit.id)">查看</n-button>
                </div>
                <div class="muted">历史跟着改名走（git log --follow），改名之前的改动也在其中。</div>
              </div>
            </div>
          </template>
        </section>
      </div>
    </template>
  </div>
</template>

<style scoped>
.page {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
}

.bar {
  display: flex;
  align-items: center;
  gap: 12px;
  flex: none;
}

.rev {
  width: 240px;
}

.split {
  display: flex;
  gap: 0;
  flex: 1;
  min-height: 0;
}

.split.resizing {
  cursor: col-resize;
  user-select: none;
}

.divider {
  position: relative;
  flex: none;
  width: 3px;
  margin: 0 4px;
  cursor: col-resize;
  border-radius: 2px;
  transition: background 120ms ease;
}

/* 热区扩到 15px，不占布局——理由见 CommitsView 里的同一条注释 */
.divider::after {
  content: "";
  position: absolute;
  inset: 0 -6px;
}

.divider:hover,
.split.resizing .divider {
  background: var(--accent);
}

.pane {
  /* 宽度由内联的 px 值给定，所以不能让它再被 flex 压缩：
     拖到 520px 而实际只剩 480px，用户会以为拖拽坏了 */
  flex: none;
  min-width: 0;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.detail {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 10px 12px;
  overflow: hidden;
}

.head {
  display: flex;
  align-items: baseline;
  gap: 10px;
  font-size: 13px;
}

/* 打开按钮靠右，不跟着路径长度移动 */
.open-editor {
  margin-left: auto;
  flex: none;
  align-self: center;
}

.path {
  font-family: var(--font-mono);
  font-weight: 600;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.tabs {
  flex: none;
}

.body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  display: flex;
  flex-direction: column;
}

.text {
  margin: 0;
  font-family: var(--font-mono);
  font-size: 12px;
  white-space: pre-wrap;
  word-break: break-all;
  line-height: 18px;
}

.history {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 12px;
}

.commit {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 3px 4px;
  border-bottom: 1px solid var(--surface-sunken);
}

.sha {
  flex: none;
  color: var(--text-3);
}

.subject {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.waiting,
.notice {
  display: flex;
  gap: 8px;
  padding: 12px 4px;
}

.placeholder {
  padding-top: 18vh;
}

.muted {
  font-size: 11px;
  opacity: 0.7;
}

.raw-output {
  margin: 8px 0 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}

/* Git LFS 概况条：夹在工具条与内容之间的一行说明，不抢主内容的层级 */
.lfs-bar {
  flex: none;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
  font-size: 12px;
  line-height: 1.5;
}

.lfs-mark {
  flex: none;
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 600;
  color: var(--accent-pressed);
}

.lfs-text {
  flex: 1;
  min-width: 0;
  color: var(--text-2);
}

.lfs-ver {
  flex: none;
}

.lfs-bar :deep(.n-button) {
  flex: none;
}

.lfs-tag {
  flex: none;
  font-size: 11px;
  color: var(--accent-pressed);
}

/* 正文区的 LFS 提示卡：替代指针文本，不给正文行 */
.lfs-card {
  margin: 8px 4px;
  padding: 12px 14px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface-sunken);
  display: flex;
  flex-direction: column;
  gap: 8px;
  font-size: 12px;
  line-height: 1.6;
}

.lfs-card-head {
  display: flex;
  align-items: baseline;
  gap: 10px;
}

.lfs-card-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-1);
}

.lfs-card-note {
  margin: 0;
  color: var(--text-2);
}

.lfs-field {
  display: flex;
  gap: 10px;
  align-items: baseline;
}

.lfs-k {
  flex: none;
  width: 32px;
  color: var(--text-3);
}

.lfs-v {
  min-width: 0;
  color: var(--text-1);
}

.lfs-oid {
  min-width: 0;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-1);
  word-break: break-all;
  user-select: text;
}
</style>