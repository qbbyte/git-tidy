<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { NAlert, NButton, NCheckbox, NEmpty, NPopconfirm, NSpin } from "naive-ui";
import { useDetailStore } from "@/stores/detail";
import { useReposStore } from "@/stores/repos";
import { useWriteStore } from "@/stores/write";
import {
  filePartialSupport,
  filesDiscardHunks,
  filesStageHunks,
  worktreeFileDiff,
  type HunkSelection,
  type PartialSupport,
} from "@/api/write";
import type { Diff } from "@/api/detail";
import type { WorkingFile } from "@/api/status";

/**
 * 分块暂存（§7.8）。
 *
 * 三条硬边界都在这里落地，而且**界面不给不能做的入口**（§3 的期边界）：
 * - 未跟踪文件没有暂存区版本可比 → 只给整文件暂存，并说清原因；
 * - 受 `.gitattributes` eol 规则约束的文件 → 暂存区与工作区的行尾本来就不同，
 *   行号对不上，出来的补丁会改错内容 → 明确禁用；
 * - 二进制与超阈值文件 → 只给整文件操作。
 *
 * 勾选以**段**为单位：勾哪段暂存哪段，行只读展示。行级裁剪 Rust 侧仍支持
 * （`HunkSelection.lines`），但界面不摆逐行复选框——一屏几十个勾的繁琐配不上
 * 它的使用频率，真要行级精确暂存的人会去用 `git add -p`。
 * 补丁由 Rust 侧从 git 自己的 diff 原文里裁：让前端拼补丁文本等于让它自己算行号，
 * 而行号错一位就是暂存错内容，且不会报错。
 */
const repos = useReposStore();
const detail = useDetailStore();
const writes = useWriteStore();

const props = defineProps<{ file: WorkingFile }>();

/**
 * 收起这一栏、回到普通差异视图。按钮必须摆在这里：「收起分段」原来只存在于
 * FilePreview 的头部，而进入分段模式后它被本组件整个替换掉——那条退路也跟着
 * 消失了，只剩 Esc 还能回去。入口跟着谁显示，就得由谁负责给退路。
 */
const emit = defineEmits<{ close: [] }>();

const diff = ref<Diff | null>(null);
const support = ref<PartialSupport | null>(null);
const loading = ref(false);
const discarding = ref(false);
const error = ref<string | null>(null);
/** 选中的段号集合 */
const picked = ref<Set<number>>(new Set());

const repoId = computed(() => repos.currentId);
/** 二进制 / 超阈值的 diff 仍然读得出来，只是没有可勾的段——那种情况下整块不可勾 */
const hunkCount = computed(() => diff.value?.hunks.length ?? 0);

function toggleHunk(hunk: number, checked: boolean) {
  const next = new Set(picked.value);
  if (checked) next.add(hunk);
  else next.delete(hunk);
  picked.value = next;
}

const selection = computed<HunkSelection[]>(() =>
  [...picked.value]
    .sort((a, b) => a - b)
    .map((hunk) => ({ hunk, lines: [] })),
);

async function load() {
  const id = repoId.value;
  if (id === null) return;
  loading.value = true;
  error.value = null;
  picked.value = new Set();
  diff.value = null;
  try {
    // 先问能不能分段暂存：不能做时连 diff 都不必取
    support.value = await filePartialSupport(id, props.file.path);
    if (!support.value.supported) return;
    // 改名要把来源路径一起给，否则 git 配不成一对，改了一行的文件会画成整个新增
    diff.value = await worktreeFileDiff(id, props.file.path, props.file.fromPath);
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err);
  } finally {
    loading.value = false;
  }
}

async function stageSelected() {
  const id = repoId.value;
  if (id === null || selection.value.length === 0) return;
  loading.value = true;
  error.value = null;
  try {
    const staged = await filesStageHunks(id, props.file.path, selection.value);
    // 以 git 返回的整份列表为准：暂存之后索引变了，界面不自己猜
    repos.workingFiles = staged.files;
    detail.close();
    picked.value = new Set();
    /* 剩下的改动通常还要接着挑，所以重读一次而不是清空。清空之后这一栏会显示
       「这个文件没有未暂存的改动」，而刚暂存掉的往往只是其中几段——那句话是错的，
       而且正好错在用户最需要看清剩下什么的时候 */
    await load();
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err);
  } finally {
    loading.value = false;
  }
}

async function discardSelected() {
  const id = repoId.value;
  if (id === null || selection.value.length === 0 || discarding.value) return;
  discarding.value = true;
  error.value = null;
  try {
    const res = await filesDiscardHunks(id, props.file.path, selection.value);
    repos.workingFiles = res.files;
    detail.close();
    picked.value = new Set();
    await load();
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err);
  } finally {
    discarding.value = false;
  }
}

// 换文件就重读。**刻意不往外暴露 reload**：暂存之后这一栏自己会重读（见 stageSelected），
// 而外部没有任何调用点——留一个没人用的出口，下次改动会以为它在被谁用着
watch(() => props.file.path, load, { immediate: true });
</script>

<template>
  <div class="partial">
    <div class="head">
      <span class="muted">分段暂存</span>
      <span class="head-ops">
        <n-button size="small" quaternary :loading="loading" :disabled="writes.busy" @click="load">
          重读
        </n-button>
        <n-button size="small" quaternary title="回到普通差异视图（Esc）" @click="emit('close')">
          返回差异
        </n-button>
      </span>
    </div>

    <n-alert v-if="error" type="error" :title="error" class="block" />

    <div v-else-if="loading" class="waiting">
      <n-spin size="small" />
      <span class="muted">正在读这个文件的未暂存改动…</span>
    </div>

    <template v-else-if="support && !support.supported">
      <!-- 不能分段暂存时不给开关，只说原因：给了再报错是设计缺陷 -->
      <div class="muted reason">{{ support.reason }}。用左侧的整文件勾选暂存。</div>
    </template>

    <n-empty v-else-if="hunkCount === 0" size="small" description="这个文件没有未暂存的改动" />

    <template v-else>
      <div v-for="(hunk, index) in diff?.hunks ?? []" :key="`${hunk.oldStart}-${hunk.newStart}`" class="hunk" :class="{ picked: picked.has(index) }">
        <div class="hunk-head">
          <n-checkbox
            :checked="picked.has(index)"
            :disabled="writes.busy"
            @update:checked="(checked) => toggleHunk(index, checked)"
          >
            第 {{ index + 1 }} 段 · 旧 {{ hunk.oldStart }} → 新 {{ hunk.newStart }}
          </n-checkbox>
        </div>
        <!-- 行只读：勾选的单位是段，一屏几十个行级复选框只会让人不知道从哪勾起 -->
        <div
          v-for="(line, lineIndex) in hunk.lines"
          :key="lineIndex"
          class="line"
          :class="line.kind"
        >
          <span class="no">{{ (line.kind === "delete" ? line.oldNo : line.newNo) ?? "" }}</span>
          <span class="text">{{ line.text }}</span>
        </div>
      </div>

      <div class="ops">
        <n-button
          size="small"
          type="primary"
          :disabled="selection.length === 0 || writes.busy || discarding"
          :loading="loading"
          @click="stageSelected"
        >
          暂存选中的 {{ selection.length }} 段
        </n-button>
        <n-popconfirm
          positive-text="丢弃"
          negative-text="算了"
          :positive-button-props="{ loading: discarding }"
          @positive-click="discardSelected"
        >
          <template #trigger>
            <n-button
              size="small"
              quaternary
              :disabled="selection.length === 0 || writes.busy || discarding"
            >
              丢弃选中的 {{ selection.length }} 段
            </n-button>
          </template>
          <div class="pop-text">
            丢弃选中的 {{ selection.length }} 段工作区改动？
            <div class="pop-hint">已暂存的内容不受影响，丢弃后无法撤销。</div>
          </div>
        </n-popconfirm>
      </div>
      <div class="muted">
        勾哪段就暂存或丢弃哪段，上下文行会自动带上（<code>git apply</code> 靠它定位）。
        整块预验不通过时一动不动，不会出现"半个 hunk"。
      </div>
    </template>
  </div>
</template>

<style scoped>
.partial {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 6px 8px;
  background: var(--surface-app);
  border-top: 1px solid var(--border-soft);
}

.head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  font-weight: 600;
  color: var(--text-3);
}

.head-ops,
.ops {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.pop-text {
  font-size: 12px;
  color: var(--text-1);
}

.pop-hint {
  margin-top: 4px;
  font-size: 11px;
  color: var(--text-2);
}

.hunk {
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
  background: var(--surface);
}

/* 勾中的段给一条主色边：段头的勾很小，"哪几段会暂存"要一眼扫得出来 */
.hunk.picked {
  border-color: var(--accent);
}

.hunk-head {
  padding: 2px 6px;
  background: var(--surface-sunken);
  border-bottom: 1px solid var(--border-soft);
  font-size: 11px;
}

.line {
  display: flex;
  align-items: flex-start;
  gap: 4px;
  padding: 0 4px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 18px;
}

.line.add {
  background: var(--ok-bg);
}

.line.delete {
  background: var(--error-bg);
}

.no {
  flex: none;
  width: 30px;
  text-align: right;
  color: var(--text-3);
  user-select: none;
}

.text {
  white-space: pre-wrap;
  word-break: break-all;
  padding-right: 4px;
}

.waiting {
  display: flex;
  align-items: center;
  gap: 8px;
}

.reason {
  line-height: 1.6;
}

.muted {
  font-size: 11px;
  opacity: 0.75;
}
</style>