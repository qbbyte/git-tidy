<script setup lang="ts">
import { computed, h, onMounted, ref, watch, type Component } from "vue";
import { useRouter } from "vue-router";
import {
  NButton,
  NDropdown,
  NEmpty,
  NIcon,
  NSpin,
  NTag,
  useDialog,
  useMessage,
  type DropdownOption,
} from "naive-ui";
import PlusIcon from "@vicons/tabler/es/Plus";
import DotsIcon from "@vicons/tabler/es/Dots";
import GitBranchIcon from "@vicons/tabler/es/GitBranch";
import TrashIcon from "@vicons/tabler/es/Trash";
import NewWorktreeModal from "@/components/NewWorktreeModal.vue";
import {
  listWorktrees,
  pruneWorktrees,
  removeWorktree,
  type WorktreeEntry,
} from "@/api/worktree";
import { addLocalRepo, type Repo } from "@/api/repo";
import { openTerminal } from "@/api/prefs";
import { wrapError } from "@/api/client";
import { useReposStore } from "@/stores/repos";
import { revealItemInDir } from "@tauri-apps/plugin-opener";

/**
 * 工作树管理。
 *
 * 与「子模块」同一类页面：一个仓库下可能挂着多个检出目录（主工作区 + 关联工作树）。
 * 这里只做四件事：看列表、新建、移除（带脏工作区二次确认）、清理目录已缺失的失效登记。
 * 新建/移除都不走写日志的还原点体系——目录的增删没法靠还原 ref 找回，所以靠
 * 明确的范围校验与确认文案，而不是假装能撤销。
 */
const repos = useReposStore();
const router = useRouter();
const dialog = useDialog();
const message = useMessage();

const entries = ref<WorktreeEntry[]>([]);
const loading = ref(false);
const loaded = ref(false);
const modalVisible = ref(false);
/** 正在移除或注册中的目录：禁用对应行的按钮，避免重复点 */
const busyPath = ref<string | null>(null);

const repoId = computed(() => repos.currentId);
/** 只读浏览仓库没有工作区，不能管理 worktree */
const canManage = computed(() => repoId.value !== null && repos.current?.kind === "worktree");
const prunable = computed(() => entries.value.filter((entry) => entry.prunable !== null));

/** 路径比较口径与 Rust 侧一致：正斜杠、去尾斜杠、Windows 下小写 */
function normPath(path: string): string {
  return path.trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

const registeredByPath = computed(() => {
  const map = new Map<string, Repo>();
  for (const repo of repos.repos) map.set(normPath(repo.path), repo);
  return map;
});

function registeredOf(entry: WorktreeEntry): Repo | null {
  return registeredByPath.value.get(normPath(entry.path)) ?? null;
}

function shortSha(sha: string | null): string {
  return sha ? sha.slice(0, 8) : "—";
}

function branchLabel(entry: WorktreeEntry): string {
  if (entry.bare) return "裸仓库";
  if (entry.branch) return entry.branch;
  return "游离 HEAD";
}

function dirtyLabel(entry: WorktreeEntry): string {
  if (entry.prunable) return "目录已缺失";
  if (entry.bare) return "—";
  if (entry.dirty === null) return "状态未知";
  if (entry.dirty > 0) return `${entry.dirty} 处改动`;
  return "工作区干净";
}

function isDirty(entry: WorktreeEntry): boolean {
  return (entry.dirty ?? 0) > 0;
}

async function load() {
  if (!canManage.value || repoId.value === null) {
    entries.value = [];
    loaded.value = false;
    return;
  }
  loading.value = true;
  try {
    entries.value = await listWorktrees(repoId.value);
    loaded.value = true;
  } catch (err) {
    message.error(wrapError(err).message);
    entries.value = [];
  } finally {
    loading.value = false;
  }
}

onMounted(() => void load());
watch(
  () => [repos.currentId, repos.current?.kind] as const,
  () => void load(),
);

/* ---- 行内操作 ---- */

function menuOptions(entry: WorktreeEntry): DropdownOption[] {
  const reg = registeredOf(entry);
  return [
    { label: "复制路径", key: "copy" },
    { label: "在资源管理器中显示", key: "reveal", disabled: !!entry.prunable },
    { label: "在终端中打开", key: "terminal", disabled: !reg || !!entry.prunable },
  ];
}

async function copyPath(path: string) {
  try {
    await navigator.clipboard.writeText(path);
    message.success("已复制路径");
  } catch {
    message.error("复制失败");
  }
}

async function onMenu(key: string | number, entry: WorktreeEntry) {
  if (key === "copy") {
    await copyPath(entry.path);
    return;
  }
  if (key === "reveal") {
    try {
      await revealItemInDir(entry.path);
    } catch (err) {
      message.error(wrapError(err).message);
    }
    return;
  }
  if (key === "terminal") {
    const reg = registeredOf(entry);
    if (!reg) return;
    try {
      await openTerminal(reg.id);
    } catch (err) {
      message.error(wrapError(err).message);
    }
  }
}

async function openRegistered(entry: WorktreeEntry) {
  const reg = registeredOf(entry);
  if (!reg) return;
  await repos.select(reg.id);
  if (repos.error) {
    message.error(repos.error.message);
    return;
  }
  void router.push({ name: "history" });
}

async function registerEntry(entry: WorktreeEntry) {
  busyPath.value = entry.path;
  try {
    await addLocalRepo(entry.path);
    await repos.load();
    message.success("已加入仓库列表");
  } catch (err) {
    message.error(wrapError(err).message);
  } finally {
    busyPath.value = null;
  }
}

/* ---- 新建 ---- */

function openModal() {
  if (!canManage.value) return;
  modalVisible.value = true;
}

async function onCreated(payload: { path: string; register: boolean }) {
  modalVisible.value = false;
  if (payload.register) {
    try {
      await addLocalRepo(payload.path);
      await repos.load();
      message.success("工作树已创建并加入仓库列表");
    } catch (err) {
      message.warning(`工作树已创建，但加入仓库列表失败：${wrapError(err).message}`);
    }
  } else {
    message.success("工作树已创建");
  }
  await load();
  // 新建分支会多一条引用，侧栏的分支列表要跟着更新
  void repos.refreshRefs();
}

/* ---- 移除（两段确认：脏工作区必须显式确认强制移除） ---- */

function confirmRemove(entry: WorktreeEntry) {
  const label = branchLabel(entry);
  const dirty = entry.dirty ?? 0;
  const force = dirty > 0;
  dialog.warning({
    title: force ? "强制移除有改动的工作树？" : "移除工作树？",
    content: () =>
      h("div", { style: "line-height: 1.7" }, [
        h("div", entry.path),
        h(
          "div",
          force
            ? `${label} 的工作树里有 ${dirty} 处未提交改动（含未跟踪文件）。移除会连同这些文件一起删除，无法撤销；分支引用会保留。`
            : `将删除这个工作树目录（${label}）。分支引用会保留，主工作区不受影响。`,
        ),
      ]),
    positiveText: force ? "强制移除" : "移除",
    negativeText: "取消",
    onPositiveClick: () => doRemove(entry, force),
  });
}

async function doRemove(entry: WorktreeEntry, force: boolean) {
  const id = repoId.value;
  if (id === null) return;
  busyPath.value = entry.path;
  try {
    await removeWorktree(id, entry.path, force);
    // 若这个目录也在左侧仓库列表里登记过，把登记一并删掉（只删记录，磁盘已经没了）
    const reg = registeredOf(entry);
    if (reg) await repos.remove(reg.id);
    message.success("已移除工作树");
    await load();
    void repos.refreshRefs();
  } catch (err) {
    const e = wrapError(err);
    if (!force && e.code === "not_clean") {
      dialog.warning({
        title: "工作树里有未提交改动",
        content: "移除会连同未提交改动和未跟踪文件一起删除，无法撤销。分支引用会保留。仍要强制移除吗？",
        positiveText: "强制移除",
        negativeText: "取消",
        onPositiveClick: () => doRemove(entry, true),
      });
      return;
    }
    message.error(e.message);
  } finally {
    busyPath.value = null;
  }
}

/* ---- 清理失效登记 ---- */

function confirmPrune() {
  const list = prunable.value;
  if (!list.length) return;
  dialog.warning({
    title: "清理失效的工作树记录？",
    content: `以下工作树的目录已经不存在，只会删除 .git/worktrees 里的失效登记，不删除任何现存文件：${list
      .map((entry) => entry.path)
      .join("；")}`,
    positiveText: "清理",
    negativeText: "取消",
    onPositiveClick: async () => {
      const id = repoId.value;
      if (id === null) return;
      try {
        await pruneWorktrees(id);
        message.success("已清理失效记录");
        await load();
      } catch (err) {
        message.error(wrapError(err).message);
      }
    },
  });
}

/* 供模板使用：图标组件引用收在脚本里，模板里用 :component 传 */
const icons: Record<string, Component> = { gitBranch: GitBranchIcon };
</script>

<template>
  <div class="worktree">
    <div class="bar">
      <div class="bar-title">
        <span class="title">工作树</span>
        <span v-if="entries.length" class="count">{{ entries.length }} 个</span>
      </div>
      <div class="actions">
        <n-button
          v-if="prunable.length"
          size="small"
          tertiary
          type="warning"
          :disabled="loading"
          @click="confirmPrune"
        >
          清理失效记录 ({{ prunable.length }})
        </n-button>
        <n-button size="small" :loading="loading" :disabled="!canManage" @click="load">刷新</n-button>
        <n-button size="small" type="primary" :disabled="!canManage" @click="openModal">
          <template #icon><n-icon :component="PlusIcon" /></template>
          新建工作树
        </n-button>
      </div>
    </div>

    <div v-if="!repoId" class="empty-hint muted">
      先在左侧打开一个仓库，再管理它的工作树。
    </div>
    <div v-else-if="repos.current?.kind !== 'worktree'" class="empty-hint muted">
      当前仓库是只读浏览，没有工作区，不能管理它的工作树。
    </div>

    <n-spin v-else :show="loading">
      <div v-if="loaded && !entries.length && !loading" class="empty-hint">
        <n-empty description="这个仓库没有工作树记录" />
      </div>

      <div v-else-if="entries.length" class="list">
        <div
          v-for="entry in entries"
          :key="entry.path"
          class="wt-row"
          :class="{ current: entry.isCurrent, stale: !!entry.prunable }"
        >
          <div class="wt-main">
            <div class="wt-path-line">
              <span class="wt-path" :title="entry.path">{{ entry.path }}</span>
              <span class="wt-badges">
                <n-tag v-if="entry.isMain" size="small" :bordered="false">主工作区</n-tag>
                <n-tag v-if="entry.isCurrent" size="small" type="info" :bordered="false">当前</n-tag>
                <n-tag v-if="entry.detached && !entry.bare" size="small" :bordered="false">
                  游离 HEAD
                </n-tag>
                <n-tag v-if="entry.locked !== null" size="small" type="warning" :bordered="false">
                  已锁定
                </n-tag>
                <n-tag v-if="entry.prunable" size="small" type="error" :bordered="false">
                  目录缺失
                </n-tag>
              </span>
            </div>

            <div class="wt-meta">
              <span class="wt-branch">
                <n-icon v-if="!entry.bare" :component="icons.gitBranch" size="13" />
                {{ branchLabel(entry) }}
              </span>
              <span class="sep">·</span>
              <span class="wt-sha" :title="entry.head ?? ''">{{ shortSha(entry.head) }}</span>
              <span class="sep">·</span>
              <span class="wt-dirty" :class="{ warn: isDirty(entry), missing: !!entry.prunable }">
                {{ dirtyLabel(entry) }}
              </span>
            </div>
            <div v-if="entry.locked" class="wt-note" :title="entry.locked">
              锁定原因：{{ entry.locked }}
            </div>
            <div v-if="entry.prunable" class="wt-note">{{ entry.prunable }}</div>
          </div>

          <div class="wt-actions">
            <n-button
              v-if="registeredOf(entry) && !entry.prunable && !entry.bare"
              size="small"
              :disabled="busyPath === entry.path"
              @click="openRegistered(entry)"
            >
              打开仓库
            </n-button>
            <n-button
              v-else-if="!entry.prunable && !entry.bare"
              size="small"
              :loading="busyPath === entry.path"
              :disabled="!!busyPath"
              @click="registerEntry(entry)"
            >
              加入仓库列表
            </n-button>
            <n-dropdown
              trigger="click"
              placement="bottom-end"
              :options="menuOptions(entry)"
              @select="(key) => onMenu(key, entry)"
            >
              <n-button size="small" quaternary circle aria-label="更多操作">
                <template #icon><n-icon :component="DotsIcon" size="16" /></template>
              </n-button>
            </n-dropdown>
            <n-button
              v-if="!entry.isMain && !entry.isCurrent && !entry.prunable"
              size="small"
              tertiary
              type="error"
              :loading="busyPath === entry.path"
              :disabled="!!busyPath && busyPath !== entry.path"
              @click="confirmRemove(entry)"
            >
              <template #icon><n-icon :component="TrashIcon" size="14" /></template>
              移除
            </n-button>
          </div>
        </div>
      </div>
    </n-spin>

    <new-worktree-modal v-model:show="modalVisible" :worktrees="entries" @created="onCreated" />
  </div>
</template>

<style scoped>
.worktree {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
}

.bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex: none;
}

.bar-title {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}

.title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
}

.count {
  font-size: 12px;
  color: var(--text-3);
}

.actions {
  display: flex;
  gap: 8px;
  flex: none;
}

.empty-hint {
  padding: 24px 0;
}

.list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-bottom: 4px;
}

.wt-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface);
}

.wt-row.current {
  border-color: var(--border-strong);
}

.wt-row.stale {
  background: var(--surface-sunken);
}

.wt-main {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.wt-path-line {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  min-width: 0;
}

.wt-path {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-1);
  word-break: break-all;
  line-height: 1.4;
}

.wt-row.stale .wt-path {
  color: var(--text-2);
  font-weight: 500;
}

.wt-badges {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 4px;
}

.wt-meta {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  font-size: 12px;
  color: var(--text-2);
  line-height: 1.5;
}

.wt-branch {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--text-1);
}

.wt-sha {
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 11px;
  color: var(--text-3);
}

.sep {
  color: var(--text-3);
}

.wt-dirty.warn {
  color: var(--warn-text);
}

.wt-dirty.missing {
  color: var(--error-text);
}

.wt-note {
  font-size: 11px;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.wt-actions {
  flex: none;
  display: flex;
  align-items: center;
  gap: 6px;
}

.muted {
  color: var(--text-2);
}

@media (max-width: 760px) {
  .wt-row {
    flex-direction: column;
    align-items: stretch;
  }

  .wt-actions {
    justify-content: flex-end;
  }
}
</style>
