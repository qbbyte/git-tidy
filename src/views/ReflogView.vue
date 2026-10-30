<script setup lang="ts">
import { ref, computed, onMounted, watch } from "vue";
import {
  NButton,
  NSpin,
  NEmpty,
  NTag,
  useMessage,
  useDialog,
} from "naive-ui";
import { reflogList, reflogReset, type ReflogEntry } from "@/api/reflog";
import { useReposStore } from "@/stores/repos";
import { wrapError } from "@/api/client";

const repos = useReposStore();
const message = useMessage();
const dialog = useDialog();

const entries = ref<ReflogEntry[]>([]);
const loading = ref(false);
const hasLoaded = ref(false);
const rev = ref("");
const redoSha = ref<string | null>(null);

const repoId = computed(() => repos.currentId);
const hasRepo = computed(() => repoId.value != null);

/** 当前 HEAD 一定在 reflog 最顶（HEAD@{0}） */
const currentHead = computed(() => entries.value[0]?.hash ?? null);
/** 撤销一步 = 回退到比当前旧一条（HEAD@{1}） */
const undoTarget = computed(() => entries.value[1] ?? null);
const canUndo = computed(() => undoTarget.value != null);
const canRedo = computed(() => redoSha.value != null);

async function load() {
  if (!hasRepo.value) return;
  loading.value = true;
  hasLoaded.value = true;
  try {
    entries.value = await reflogList(repoId.value as number, rev.value || undefined, 100);
    redoSha.value = null;
  } catch (err) {
    const e = wrapError(err);
    message.error(e.message);
    entries.value = [];
  } finally {
    loading.value = false;
  }
}

/** 把 HEAD 硬重置到 target。isRedo 决定 redoSha 的记账方向。 */
async function doReset(hash: string, label: string, isRedo: boolean) {
  if (!hash) return;
  const expected = currentHead.value ?? undefined;
  dialog.warning({
    title: "回退到该提交？",
    content: `将通过 reset --hard 把 HEAD 与当前分支指向 ${label}。工作区里未提交的改动会被丢弃，且这一步可以被日志里的还原点找回。`,
    positiveText: "回退",
    negativeText: "取消",
    onPositiveClick: async () => {
      try {
        await reflogReset(repoId.value as number, hash, expected ?? undefined);
        if (isRedo) redoSha.value = null;
        else redoSha.value = expected ?? null;
        message.success(`已回退到 ${label}`);
        await load();
        void repos.refreshAll();
      } catch (err) {
        const e = wrapError(err);
        message.error(e.message);
      }
    },
  });
}

function undo() {
  if (!undoTarget.value) return;
  const t = undoTarget.value;
  doReset(t.hash, `${t.shortHash}（${t.subject}）`, false);
}

function redo() {
  if (!redoSha.value) return;
  const sha = redoSha.value;
  doReset(sha, `${sha.slice(0, 8)}`, true);
}

function resetToEntry(entry: ReflogEntry) {
  if (entry.hash === currentHead.value) return;
  doReset(entry.hash, `${entry.shortHash}（${entry.subject}）`, false);
}

onMounted(load);
watch(repoId, () => {
  if (repos.current) void load();
});
</script>

<template>
  <div class="reflog">
    <div class="reflog-bar">
      <div class="reflog-title">Reflog 浏览器</div>
      <div class="reflog-actions">
        <n-button size="small" :disabled="!canUndo" @click="undo">撤销一步</n-button>
        <n-button size="small" :disabled="!canRedo" @click="redo">重做一步</n-button>
        <n-button size="small" :disabled="loading" @click="load">刷新</n-button>
      </div>
    </div>

    <div v-if="!hasRepo" class="empty-hint muted">
      先在左侧打开一个仓库，再浏览它的 reflog。
    </div>

    <n-spin v-else :show="loading">
      <div v-if="hasLoaded && !entries.length && !loading" class="empty-hint">
        <n-empty description="这个仓库还没有 reflog（至少先有一次提交）" />
      </div>

      <div v-else-if="entries.length" class="entries">
        <div class="entries-meta muted">共 {{ entries.length }} 条记录，最新在最上方</div>
        <div
          v-for="entry in entries"
          :key="entry.hash + entry.selector"
          class="entry"
          :class="{ current: entry.hash === currentHead }"
        >
          <span class="entry-selector">{{ entry.selector }}</span>
          <span class="entry-subject">{{ entry.subject }}</span>
          <span class="entry-hash muted">{{ entry.shortHash }}</span>
          <n-tag v-if="entry.hash === currentHead" size="small" type="success" :bordered="false" class="tag-current">
            当前
          </n-tag>
          <n-button
            v-else
            size="small"
            tertiary
            type="primary"
            class="entry-reset"
            @click="resetToEntry(entry)"
          >
            回退到此
          </n-button>
        </div>
      </div>
    </n-spin>
  </div>
</template>

<style scoped>
.reflog {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
}
.reflog-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex: none;
}
.reflog-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
}
.reflog-actions {
  display: flex;
  gap: 8px;
}
.empty-hint {
  padding: 24px 0;
}
.entries {
  flex: 1;
  min-height: 0;
  overflow: auto;
}
.entries-meta {
  margin-bottom: 8px;
}
.entry {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  border: 1px solid var(--border);
  border-radius: 6px;
  margin-bottom: 6px;
}
.entry.current {
  border-color: var(--accent);
  background: var(--surface-hover);
}
.entry-selector {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12px;
  color: var(--accent);
  flex: none;
  width: 70px;
}
.entry-subject {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  color: var(--text-1);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.entry-hash {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12px;
  flex: none;
}
.entry-reset {
  flex: none;
}
.tag-current {
  flex: none;
}
.muted {
  color: var(--text-2);
}
</style>
