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
import {
  submoduleList,
  submoduleRun,
  type SubmoduleEntry,
  type SubmoduleState,
} from "@/api/submodule";
import { useReposStore } from "@/stores/repos";
import { wrapError } from "@/api/client";

const repos = useReposStore();
const message = useMessage();
const dialog = useDialog();

const entries = ref<SubmoduleEntry[]>([]);
const loading = ref(false);
const hasLoaded = ref(false);

const repoId = computed(() => repos.currentId);
const hasRepo = computed(() => repoId.value != null);

const STATE_LABEL: Record<SubmoduleState, string> = {
  initialized: "已初始化",
  modified: "有改动",
  uninitialized: "未初始化",
  conflict: "冲突",
};
const STATE_TYPE: Record<SubmoduleState, "success" | "warning" | "default" | "error"> = {
  initialized: "success",
  modified: "warning",
  uninitialized: "default",
  conflict: "error",
};

function stateLabel(s: SubmoduleState) {
  return STATE_LABEL[s];
}
function stateType(s: SubmoduleState) {
  return STATE_TYPE[s];
}
function short(sha: string | null) {
  return sha ? sha.slice(0, 8) : "—";
}

async function load() {
  if (!hasRepo.value) return;
  loading.value = true;
  hasLoaded.value = true;
  try {
    entries.value = await submoduleList(repoId.value as number);
  } catch (err) {
    const e = wrapError(err);
    message.error(e.message);
    entries.value = [];
  } finally {
    loading.value = false;
  }
}

/** 对单个子模块执行操作。deinit 需要二次确认。 */
function runOnEntry(entry: SubmoduleEntry, action: "init" | "update" | "sync" | "deinit") {
  const apply = async () => {
    try {
      await submoduleRun(repoId.value as number, action, entry.path);
      message.success(`已对 ${entry.path} 执行 ${action}`);
      await load();
      void repos.refreshAll();
    } catch (err) {
      const e = wrapError(err);
      message.error(e.message);
    }
  };

  if (action === "deinit") {
    dialog.warning({
      title: "移除子模块？",
      content: `将执行 git submodule deinit -f ${entry.path}，本地子模块工作区会被清空（父仓库里记录的指向不变）。这一步可被日志里的还原点找回，但还原点不会重新拉取代码。`,
      positiveText: "移除",
      negativeText: "取消",
      onPositiveClick: apply,
    });
  } else {
    void apply();
  }
}

/** 对全部子模块执行操作（不传 path）。deinit 不提供批量入口，避免误删。 */
function runAll(action: "init" | "update" | "sync") {
  void (async () => {
    try {
      await submoduleRun(repoId.value as number, action);
      message.success(`已对全部子模块执行 ${action}`);
      await load();
      void repos.refreshAll();
    } catch (err) {
      const e = wrapError(err);
      message.error(e.message);
    }
  })();
}

onMounted(load);
watch(repoId, () => {
  if (repos.current) void load();
});
</script>

<template>
  <div class="submodule">
    <div class="bar">
      <div class="title">子模块管理</div>
      <div class="actions">
        <n-button size="small" :disabled="loading || !entries.length" @click="runAll('init')">
          全部初始化
        </n-button>
        <n-button size="small" :disabled="loading || !entries.length" @click="runAll('update')">
          全部更新
        </n-button>
        <n-button size="small" :disabled="loading || !entries.length" @click="runAll('sync')">
          全部同步
        </n-button>
        <n-button size="small" :disabled="loading" @click="load">刷新</n-button>
      </div>
    </div>

    <div v-if="!hasRepo" class="empty-hint muted">
      先在左侧打开一个仓库，再管理它的子模块。
    </div>

    <n-spin v-else :show="loading">
      <div v-if="hasLoaded && !entries.length && !loading" class="empty-hint">
        <n-empty description="这个仓库没有子模块（没有 .gitmodules）" />
      </div>

      <div v-else-if="entries.length" class="list">
        <div v-for="e in entries" :key="e.path" class="row">
          <div class="row-main">
            <div class="row-name">{{ e.name }}</div>
            <div class="row-meta muted">
              <span class="path">{{ e.path }}</span>
              <span v-if="e.url" class="url">{{ e.url }}</span>
              <span v-if="e.branch" class="branch">@{{ e.branch }}</span>
            </div>
            <div class="row-commit muted">
              <span>commit {{ short(e.currentCommit) }}</span>
              <span v-if="e.describe" class="describe">{{ e.describe }}</span>
            </div>
          </div>
          <div class="row-side">
            <n-tag :type="stateType(e.state)" :bordered="false" size="small">
              {{ stateLabel(e.state) }}
            </n-tag>
            <div class="row-actions">
              <n-button
                v-if="e.state === 'uninitialized'"
                size="small"
                type="primary"
                tertiary
                @click="runOnEntry(e, 'init')"
              >
                初始化
              </n-button>
              <n-button size="small" tertiary @click="runOnEntry(e, 'update')">更新</n-button>
              <n-button size="small" tertiary @click="runOnEntry(e, 'sync')">同步</n-button>
              <n-button
                v-if="e.state !== 'uninitialized'"
                size="small"
                tertiary
                type="error"
                @click="runOnEntry(e, 'deinit')"
              >
                移除
              </n-button>
            </div>
          </div>
        </div>
      </div>
    </n-spin>
  </div>
</template>

<style scoped>
.submodule {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
}
.bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex: none;
}
.title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
}
.actions {
  display: flex;
  gap: 8px;
}
.empty-hint {
  padding: 24px 0;
}
.list {
  flex: 1;
  min-height: 0;
  overflow: auto;
}
.row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  margin-bottom: 8px;
}
.row-main {
  min-width: 0;
  flex: 1;
}
.row-name {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-1);
}
.row-meta {
  margin-top: 2px;
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  font-size: 12px;
}
.row-meta .url {
  color: var(--accent);
  word-break: break-all;
}
.row-meta .branch {
  color: var(--text-2);
}
.row-commit {
  margin-top: 4px;
  display: flex;
  gap: 8px;
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12px;
}
.row-side {
  flex: none;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 8px;
}
.row-actions {
  display: flex;
  gap: 6px;
}
.muted {
  color: var(--text-2);
}
</style>
