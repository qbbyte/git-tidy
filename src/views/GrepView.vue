<script setup lang="ts">
import { ref, computed } from "vue";
import {
  NInput,
  NCheckbox,
  NSelect,
  NButton,
  NEmpty,
  NIcon,
  NSpin,
  useMessage,
  NTag,
} from "naive-ui";
import { grepSearch, type GrepFile, type GrepScope } from "@/api/grep";
import { useReposStore } from "@/stores/repos";
import { wrapError } from "@/api/client";
import { useExternalEditor } from "@/composables/useExternalEditor";
import ExternalLink from "@vicons/tabler/es/ExternalLink";

const repos = useReposStore();
const message = useMessage();
const { editorConfigured, open: openInEditor } = useExternalEditor();

/** 在外部编辑器里打开命中的那一行：搜索之后最顺手的下一步 */
function openHit(file: string, line: number, column: number) {
  void openInEditor(file, line, column);
}

const pattern = ref("");
const ignoreCase = ref(false);
const fixed = ref(false);
const scope = ref<GrepScope>("worktree");
const rev = ref("");
const pathFilter = ref("");

const files = ref<GrepFile[]>([]);
const truncated = ref(false);
const loading = ref(false);
const searched = ref(false);
const collapsed = ref<Set<string>>(new Set());

const repoId = computed(() => repos.currentId);
const hasRepo = computed(() => repoId.value != null);
const totalHits = computed(() => files.value.reduce((n, f) => n + f.hits.length, 0));

const scopeOptions = [
  { label: "工作区", value: "worktree" },
  { label: "索引（已暂存）", value: "index" },
  { label: "指定提交", value: "rev" },
];

async function run() {
  if (!pattern.value.trim()) {
    message.warning("请输入搜索内容");
    return;
  }
  if (!hasRepo.value) return;
  loading.value = true;
  searched.value = true;
  try {
    const res = await grepSearch(repoId.value as number, {
      pattern: pattern.value,
      ignoreCase: ignoreCase.value,
      fixed: fixed.value,
      scope: scope.value,
      rev: scope.value === "rev" ? rev.value : undefined,
      pathFilter: pathFilter.value || undefined,
    });
    files.value = res.files;
    truncated.value = res.truncated;
    collapsed.value = new Set();
  } catch (err) {
    const e = wrapError(err);
    message.error(e.message);
    files.value = [];
  } finally {
    loading.value = false;
  }
}

function toggle(path: string) {
  const next = new Set(collapsed.value);
  if (next.has(path)) next.delete(path);
  else next.add(path);
  collapsed.value = next;
}

async function copyLocation(file: string, line: number) {
  const text = `${file}:${line}`;
  try {
    await navigator.clipboard.writeText(text);
    message.success(`已复制 ${text}`);
  } catch {
    message.error("复制失败");
  }
}

function onEnter() {
  run();
}
</script>

<template>
  <div class="grep">
    <div class="grep-bar">
      <div class="grep-row">
        <n-input
          v-model:value="pattern"
          placeholder="搜索代码内容（默认正则，勾选“字面量匹配”按原文搜）"
          clearable
          @keyup.enter="onEnter"
        >
          <template #prefix>
            <span class="muted">grep</span>
          </template>
        </n-input>
        <n-button type="primary" :loading="loading" @click="run">搜索</n-button>
      </div>
      <div class="grep-opts">
        <n-checkbox v-model:checked="ignoreCase">忽略大小写</n-checkbox>
        <n-checkbox v-model:checked="fixed">字面量匹配</n-checkbox>
        <n-select v-model:value="scope" :options="scopeOptions" size="small" class="scope" />
        <n-input
          v-if="scope === 'rev'"
          v-model:value="rev"
          size="small"
          placeholder="提交引用，如 HEAD~1 / main"
          class="rev"
        />
        <n-input
          v-model:value="pathFilter"
          size="small"
          placeholder="路径过滤，如 *.rs"
          class="path-filter"
        />
      </div>
    </div>

    <div v-if="!hasRepo" class="empty-hint muted">
      先在左侧打开一个仓库，再搜索代码内容。
    </div>

    <n-spin v-else :show="loading">
      <div v-if="searched && !files.length && !loading" class="empty-hint">
        <n-empty description="没有匹配结果" />
      </div>

      <div v-else-if="files.length" class="results">
        <div class="result-meta muted">
          共 {{ files.length }} 个文件、{{ totalHits }} 处命中
          <n-tag v-if="truncated" size="small" type="warning" :bordered="false">
            结果过多，已省略部分
          </n-tag>
        </div>

        <div v-for="file in files" :key="file.path" class="file">
          <div class="file-head" @click="toggle(file.path)">
            <span class="caret">{{ collapsed.has(file.path) ? "▸" : "▾" }}</span>
            <span class="file-path">{{ file.path }}</span>
            <span class="file-count muted">{{ file.hits.length }}</span>
          </div>
          <div v-show="!collapsed.has(file.path)" class="hits">
            <div
              v-for="(hit, i) in file.hits"
              :key="i"
              class="hit"
              @click="copyLocation(file.path, hit.line)"
              :title="`点击复制 ${file.path}:${hit.line}`"
            >
              <span class="hit-line">{{ hit.line }}:{{ hit.column }}</span>
              <span class="hit-text">{{ hit.text }}</span>
              <!-- 指定修订的命中不摆打开按钮：编辑器打开的是工作区里的文件，不一定对得上那个修订 -->
              <n-button
                v-if="editorConfigured && scope !== 'rev'"
                class="hit-open"
                size="tiny"
                quaternary
                circle
                title="在编辑器中打开这一行"
                aria-label="在编辑器中打开这一行"
                @click.stop="openHit(file.path, hit.line, hit.column)"
              >
                <template #icon><n-icon :component="ExternalLink" /></template>
              </n-button>
            </div>
          </div>
        </div>
      </div>
    </n-spin>
  </div>
</template>

<style scoped>
.grep {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
}
.grep-bar {
  display: flex;
  flex-direction: column;
  gap: 8px;
  flex: none;
}
.grep-row {
  display: flex;
  gap: 8px;
}
.grep-row .n-input {
  flex: 1;
}
.grep-opts {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}
.scope {
  width: 150px;
}
.rev {
  width: 200px;
}
.path-filter {
  width: 160px;
}
.empty-hint {
  padding: 24px 0;
}
.results {
  flex: 1;
  min-height: 0;
  overflow: auto;
}
.result-meta {
  margin-bottom: 8px;
  display: flex;
  align-items: center;
  gap: 8px;
}
.file {
  border: 1px solid var(--border);
  border-radius: 6px;
  margin-bottom: 8px;
  overflow: hidden;
}
.file-head {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 10px;
  background: var(--surface-hover);
  cursor: pointer;
  user-select: none;
}
.caret {
  color: var(--text-2);
  width: 12px;
}
.file-path {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12px;
  color: var(--text-1);
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.file-count {
  font-size: 11px;
}
.hits {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12px;
}
.hit {
  display: flex;
  gap: 10px;
  padding: 2px 10px 2px 28px;
  cursor: pointer;
}
.hit:hover {
  background: var(--surface-hover);
}
.hit-line {
  color: var(--accent);
  flex: none;
  width: 64px;
  text-align: right;
  user-select: none;
}
.hit-text {
  color: var(--text-1);
  white-space: pre-wrap;
  word-break: break-all;
  flex: 1;
}
/* 打开按钮平时淡出，悬停或键盘聚焦到这一行才显形：结果多时不给每行加噪音 */
.hit-open {
  flex: none;
  opacity: 0;
  transition: opacity 0.12s;
}
.hit:hover .hit-open,
.hit:focus-within .hit-open {
  opacity: 1;
}
.muted {
  color: var(--text-2);
}
</style>
