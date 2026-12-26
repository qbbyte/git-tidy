<script setup lang="ts">
import { computed, ref, watch } from "vue";
import {
  NAlert,
  NButton,
  NCheckbox,
  NIcon,
  NInput,
  NModal,
  NRadioButton,
  NRadioGroup,
  NSelect,
  NSpace,
  useMessage,
} from "naive-ui";
import FolderIcon from "@vicons/tabler/es/Folder";
import { open } from "@tauri-apps/plugin-dialog";
import { addWorktree, type WorktreeAddMode, type WorktreeEntry } from "@/api/worktree";
import { wrapError } from "@/api/client";
import { useReposStore } from "@/stores/repos";

/**
 * 新建工作树弹窗。
 *
 * 三种方式合在一个表单里：新建分支（默认）、检出已有本地分支、游离 HEAD。
 * 目录必须由用户指定（绝对路径）：可以是尚不存在的路径，也可以是空目录；
 * 已存在且非空 / 已经被别的仓库占用的目录由 Rust 侧提前拒绝并给出原因。
 * 创建成功后由页面决定是否同时加入左侧仓库列表。
 */
const props = defineProps<{
  show: boolean;
  /** 当前仓库已有的工作树：用来标出哪些分支已经被检出，避免选到必败的项 */
  worktrees: WorktreeEntry[];
}>();

const emit = defineEmits<{
  (e: "update:show", value: boolean): void;
  (e: "created", payload: { path: string; register: boolean }): void;
}>();

const repos = useReposStore();
const message = useMessage();

const visible = computed({
  get: () => props.show,
  set: (value: boolean) => emit("update:show", value),
});

const mode = ref<WorktreeAddMode>("new_branch");
const branch = ref("");
const existingBranch = ref<string | null>(null);
const startPoint = ref("");
const targetPath = ref("");
const register = ref(true);
const busy = ref(false);
const error = ref<{ message: string; code: string } | null>(null);

/** 已被某个工作树检出的分支名（同一分支不能在两处同时检出） */
const occupied = computed(() => {
  const names = new Set<string>();
  for (const wt of props.worktrees) {
    if (wt.branch) names.add(wt.branch);
  }
  return names;
});

const branchOptions = computed(() =>
  repos.refs
    .filter((item) => item.kind === "branch")
    .map((item) => ({
      label: occupied.value.has(item.name) ? `${item.name}（已在工作树中检出）` : item.name,
      value: item.name,
      disabled: occupied.value.has(item.name),
    })),
);

const canSubmit = computed(() => {
  if (busy.value) return false;
  if (!targetPath.value.trim()) return false;
  if (mode.value === "new_branch") return branch.value.trim().length > 0;
  if (mode.value === "existing_branch") return !!existingBranch.value;
  return true;
});

const pathPlaceholder = computed(() => {
  const base = repos.current?.path?.replace(/[\\/]+$/, "") ?? "";
  return base ? `${base}-feat（绝对路径）` : "绝对路径，例如 D:\\projects\\repo-feat";
});

const startLabel = computed(() =>
  mode.value === "new_branch" ? "起始点（留空则从当前 HEAD 创建）" : "提交（留空则用当前 HEAD）",
);

function reset() {
  mode.value = "new_branch";
  branch.value = "";
  existingBranch.value = null;
  startPoint.value = "";
  targetPath.value = "";
  register.value = true;
  error.value = null;
  busy.value = false;
}

watch(
  () => props.show,
  (value) => {
    if (value) reset();
  },
);

async function pickDir() {
  try {
    const picked = await open({ directory: true, multiple: false, title: "选择工作树目录" });
    if (typeof picked === "string" && picked) targetPath.value = picked;
  } catch (err) {
    message.error(wrapError(err).message);
  }
}

async function submit() {
  if (!canSubmit.value) return;
  const repoId = repos.currentId;
  if (repoId === null) return;
  busy.value = true;
  error.value = null;
  const path = targetPath.value.trim();
  try {
    await addWorktree(repoId, {
      path,
      mode: mode.value,
      branch:
        mode.value === "new_branch"
          ? branch.value.trim()
          : mode.value === "existing_branch"
            ? (existingBranch.value ?? undefined)
            : undefined,
      startPoint: mode.value === "existing_branch" ? undefined : startPoint.value.trim() || undefined,
    });
    emit("created", { path, register: register.value });
  } catch (err) {
    const e = wrapError(err);
    error.value = { message: e.message, code: e.code };
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <n-modal
    v-model:show="visible"
    preset="card"
    title="新建工作树"
    class="new-worktree-modal"
    :bordered="false"
  >
    <n-space vertical size="medium">
      <div class="field">
        <div class="label">方式</div>
        <n-radio-group v-model:value="mode" size="small">
          <n-radio-button value="new_branch">新建分支</n-radio-button>
          <n-radio-button value="existing_branch">检出已有分支</n-radio-button>
          <n-radio-button value="detached">游离 HEAD</n-radio-button>
        </n-radio-group>
      </div>

      <div v-if="mode === 'new_branch'" class="field">
        <div class="label">分支名</div>
        <n-input
          v-model:value="branch"
          placeholder="例如 feature/login-page"
          :disabled="busy"
          @keyup.enter="submit"
        />
      </div>

      <div v-else-if="mode === 'existing_branch'" class="field">
        <div class="label">本地分支</div>
        <n-select
          v-model:value="existingBranch"
          :options="branchOptions"
          :disabled="busy"
          filterable
          placeholder="选择一个尚未在其它工作树中检出的分支"
        />
      </div>

      <div v-if="mode !== 'existing_branch'" class="field">
        <div class="label">{{ startLabel }}</div>
        <n-input
          v-model:value="startPoint"
          placeholder="分支名、标签或提交号；留空 = 当前 HEAD"
          :disabled="busy"
          clearable
          @keyup.enter="submit"
        />
      </div>

      <div class="field">
        <div class="label">目录</div>
        <div class="path-row">
          <n-input
            v-model:value="targetPath"
            :placeholder="pathPlaceholder"
            :disabled="busy"
            @keyup.enter="submit"
          />
          <n-button :disabled="busy" @click="pickDir">
            <template #icon><n-icon :component="FolderIcon" /></template>
            浏览
          </n-button>
        </div>
        <div class="hint">目录需为绝对路径，且尚不存在或为空目录；git 不会覆盖已有文件。</div>
      </div>

      <n-checkbox v-model:checked="register" :disabled="busy">
        创建后加入左侧仓库列表
      </n-checkbox>

      <n-alert v-if="error" type="error" :title="error.message" :bordered="false">
        <div class="error-code">错误码：{{ error.code }}</div>
      </n-alert>

      <n-space justify="end" size="small">
        <n-button size="small" :disabled="busy" @click="visible = false">取消</n-button>
        <n-button size="small" type="primary" :disabled="!canSubmit" :loading="busy" @click="submit">
          创建工作树
        </n-button>
      </n-space>
    </n-space>
  </n-modal>
</template>

<style scoped>
.field {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.label {
  font-size: 12px;
  color: var(--text-3);
}

.path-row {
  display: flex;
  gap: 8px;
  align-items: center;
}

.path-row > :first-child {
  flex: 1;
  min-width: 0;
}

.hint {
  font-size: 11px;
  color: var(--text-3);
  line-height: 1.5;
}

.error-code {
  font-size: 11px;
  opacity: 0.75;
  margin-top: 2px;
}
</style>

<style>
/* 弹窗卡片在 body 里，scoped 样式盖不到，宽度在全局里定 */
.n-card.new-worktree-modal {
  width: 520px;
  max-width: 90vw;
}
</style>
