<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { openUrl } from "@tauri-apps/plugin-opener";
import { NButton, NEmpty, NSelect, NSpin, NSwitch } from "naive-ui";
import DiffView from "@/components/DiffView.vue";
import { compareChanges, compareFileDiff, type CompareSummary } from "@/api/compare";
import { forgeUrls, type ForgeUrls } from "@/api/forge";
import { wrapError, type GitTidyError } from "@/api/client";
import type { Change, ChangeStatus, Diff } from "@/api/detail";
import { useReposStore } from "@/stores/repos";

const repos = useReposStore();

const from = ref("HEAD");
const to = ref("HEAD");
const ignoreWhiteSpace = ref(false);
const summary = ref<CompareSummary | null>(null);
const forgeLinks = ref<ForgeUrls | null>(null);
const loading = ref(false);
const error = ref<GitTidyError | null>(null);
const selected = ref<Change | null>(null);
const diff = ref<Diff | null>(null);
const diffLoading = ref(false);
const diffError = ref<GitTidyError | null>(null);
let seq = 0;
let diffSeq = 0;

const repoId = computed(() => repos.currentId);
const refOptions = computed(() => [
  { label: "HEAD", value: "HEAD" },
  ...repos.refs.map((item) => ({
    label: `${item.kind === "tag" ? "标签" : item.kind === "remote" ? "远程" : "分支"} ${item.name}`,
    value: item.name,
  })),
]);

const STATUS_LETTER: Record<ChangeStatus, string> = {
  add: "A",
  modify: "M",
  delete: "D",
  rename: "R",
  copy: "C",
  typechange: "T",
};

function statusLetter(status: ChangeStatus) {
  return STATUS_LETTER[status] ?? "M";
}

function delta(change: Change) {
  const parts: string[] = [];
  if (change.added !== null) parts.push(`+${change.added}`);
  if (change.deleted !== null) parts.push(`−${change.deleted}`);
  return parts.join(" ");
}

async function load() {
  const id = repoId.value;
  const mine = ++seq;
  if (id === null || !from.value.trim() || !to.value.trim()) return;
  loading.value = true;
  error.value = null;
  summary.value = null;
  forgeLinks.value = null;
  selected.value = null;
  diff.value = null;
  diffError.value = null;
  try {
    const got = await compareChanges(id, from.value.trim(), to.value.trim());
    if (mine !== seq) return;
    summary.value = got;
    if (got.changes.length > 0) void pick(got.changes[0]);
    try {
      forgeLinks.value = await forgeUrls(id, {
        from: from.value.trim(),
        to: to.value.trim(),
      });
    } catch {
      forgeLinks.value = null;
    }
  } catch (err) {
    if (mine !== seq) return;
    error.value = wrapError(err);
  } finally {
    if (mine === seq) loading.value = false;
  }
}

async function pick(change: Change) {
  const id = repoId.value;
  selected.value = change;
  const mine = ++diffSeq;
  if (id === null) return;
  diffLoading.value = true;
  diffError.value = null;
  diff.value = null;
  try {
    const got = await compareFileDiff(
      id,
      from.value.trim(),
      to.value.trim(),
      change.path,
      change.oldPath,
      ignoreWhiteSpace.value,
    );
    if (mine === diffSeq) diff.value = got;
  } catch (err) {
    if (mine === diffSeq) diffError.value = wrapError(err);
  } finally {
    if (mine === diffSeq) diffLoading.value = false;
  }
}

function swap() {
  const current = from.value;
  from.value = to.value;
  to.value = current;
}

watch([repoId, from, to], load, { immediate: true });
watch(ignoreWhiteSpace, () => {
  if (selected.value) void pick(selected.value);
});
</script>

<template>
  <div class="compare">
    <div class="bar">
      <span class="muted">基准</span>
      <n-select
        v-model:value="from"
        :options="refOptions"
        filterable
        tag
        size="small"
        class="ref"
        placeholder="分支 / 标签 / 提交号"
      />
      <n-button size="tiny" quaternary title="交换基准与目标" @click="swap">交换</n-button>
      <span class="muted">目标</span>
      <n-select
        v-model:value="to"
        :options="refOptions"
        filterable
        tag
        size="small"
        class="ref"
        placeholder="分支 / 标签 / 提交号"
      />
      <n-button
        v-if="forgeLinks?.compare"
        size="tiny"
        quaternary
        :title="`在 ${forgeLinks.host} 打开这两个修订的对比`"
        @click="openUrl(forgeLinks.compare)"
      >
        {{ forgeLinks.host }}
      </n-button>
      <label class="ws">
        <n-switch v-model:value="ignoreWhiteSpace" size="small" />
        忽略空白
      </label>
    </div>

    <n-alert v-if="error" type="error" :title="error.message" class="block">
      <div>错误码：{{ error.code }}</div>
      <pre v-if="error.detail" class="raw-output">{{ error.detail }}</pre>
    </n-alert>

    <div v-else-if="loading" class="waiting">
      <n-spin size="small" />
      <span class="muted">正在比较两个修订…</span>
    </div>

    <div v-else-if="summary" class="body">
      <div class="files">
        <div class="files-line muted">
          <span>{{ summary.totalChanges }} 个文件</span>
          <span>+{{ summary.addedTotal }} −{{ summary.deletedTotal }}</span>
          <span v-if="summary.totalChanges > summary.changes.length">
            只列了前 {{ summary.changes.length }} 个
          </span>
        </div>
        <n-empty
          v-if="summary.totalChanges === 0"
          size="small"
          description="这两个修订之间没有文件差异"
        />
        <div
          v-for="change in summary.changes"
          :key="change.path"
          class="file-row"
          :class="{ picked: selected?.path === change.path }"
          @click="pick(change)"
        >
          <span class="letter">{{ statusLetter(change.status) }}</span>
          <code class="path" :title="change.oldPath ? `${change.oldPath} → ${change.path}` : change.path">
            {{ change.path }}
          </code>
          <span class="delta">{{ delta(change) }}</span>
        </div>
      </div>
      <div class="diff-pane">
        <DiffView :diff="diff" :loading="diffLoading" :error="diffError" @retry="selected && pick(selected)" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.compare {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
}

.bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
  border-bottom: 1px solid var(--border-soft);
  background: var(--surface-app);
  flex: none;
  flex-wrap: wrap;
}

.ref {
  width: 220px;
}

.ws {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-left: auto;
  font-size: 11px;
  color: var(--text-2);
  white-space: nowrap;
}

.block {
  margin: 8px 12px;
  flex: none;
}

.waiting {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 16px;
  font-size: 12px;
}

.body {
  display: flex;
  min-height: 0;
  flex: 1;
}

.files {
  width: 300px;
  flex: none;
  border-right: 1px solid var(--border-soft);
  overflow: auto;
  background: var(--surface);
}

.files-line {
  display: flex;
  gap: 10px;
  padding: 6px 10px;
  font-size: 11px;
  border-bottom: 1px solid var(--border-soft);
}

.file-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  font-size: 12px;
  cursor: pointer;
}

.file-row:hover {
  background: var(--surface-sunken);
}

.file-row.picked {
  background: var(--ok-bg);
}

.letter {
  flex: none;
  width: 12px;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-2);
}

.path {
  min-width: 0;
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-1);
}

.delta {
  flex: none;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-3);
}

.diff-pane {
  min-width: 0;
  flex: 1;
  overflow: auto;
}
</style>
