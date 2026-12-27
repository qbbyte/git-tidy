<script setup lang="ts">
import { ref, computed, watch, nextTick } from "vue";
import dayjs from "dayjs";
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
import { pickaxeSearch, type PickaxeHit } from "@/api/pickaxe";
import { useReposStore } from "@/stores/repos";
import { useDetailStore } from "@/stores/detail";
import { wrapError } from "@/api/client";
import { useExternalEditor } from "@/composables/useExternalEditor";
import ExternalLink from "@vicons/tabler/es/ExternalLink";
import { useRouter } from "vue-router";

const repos = useReposStore();
const detail = useDetailStore();
const router = useRouter();
const message = useMessage();
const { editorConfigured, open: openInEditor } = useExternalEditor();

/** 在外部编辑器里打开命中的那一行：搜索之后最顺手的下一步 */
function openHit(file: string, line: number, column: number) {
  void openInEditor(file, line, column);
}

const pattern = ref("");
const ignoreCase = ref(false);
const fixed = ref(false);
const scope = ref<GrepScope | "history">("worktree");
const rev = ref("");
const pathFilter = ref("");

const files = ref<GrepFile[]>([]);
const hits = ref<PickaxeHit[]>([]);
const truncated = ref(false);
const loading = ref(false);
const searched = ref(false);
const collapsed = ref<Set<string>>(new Set());

const repoId = computed(() => repos.currentId);
const hasRepo = computed(() => repoId.value != null);
const isHistory = computed(() => scope.value === "history");
const totalHits = computed(() => files.value.reduce((n, f) => n + f.hits.length, 0));

const scopeOptions = [
  { label: "工作区", value: "worktree" },
  { label: "索引（已暂存）", value: "index" },
  { label: "指定提交", value: "rev" },
  { label: "提交历史（内容变更）", value: "history" },
];

/**
 * 每次搜索的序号：结果回来时只有"最近一次发起"的才允许落地。
 * 慢请求（大仓库 grep）后发先至时，旧结果不能把新结果盖掉。
 */
let runSeq = 0;

/** 清空结果并作废在途请求：切仓库、切 scope 时调用，否则旧仓库/旧范围的命中会挂在新页面里 */
function resetResults() {
  runSeq += 1;
  loading.value = false;
  files.value = [];
  hits.value = [];
  truncated.value = false;
  searched.value = false;
  collapsed.value = new Set();
}

watch(scope, resetResults);
// 切仓库后不保留上一个仓库的结果：之前只有 scope 的 watch，切仓库会把旧命中留着
watch(repoId, resetResults);

function formatTime(ts: number) {
  return dayjs(ts * 1000).format("YYYY-MM-DD HH:mm");
}

async function openCommit(hit: PickaxeHit) {
  if (repoId.value == null) return;
  await router.push({ name: "history" });
  await nextTick();
  void detail.open(repoId.value, hit.id, hit);
}

async function run() {
  if (!pattern.value.trim()) {
    message.warning("请输入搜索内容");
    return;
  }
  // 正在搜索时忽略重复触发：连按回车不该并发发两次同样的请求
  if (!hasRepo.value || loading.value) return;
  const id = repoId.value as number;
  const mine = ++runSeq;
  loading.value = true;
  searched.value = true;
  try {
    if (isHistory.value) {
      const res = await pickaxeSearch(id, {
        pattern: pattern.value,
        ignoreCase: ignoreCase.value,
        fixed: fixed.value,
        rev: rev.value || undefined,
        pathFilter: pathFilter.value || undefined,
      });
      if (mine !== runSeq) return;
      hits.value = res.hits;
      truncated.value = res.truncated;
    } else {
      const res = await grepSearch(id, {
        pattern: pattern.value,
        ignoreCase: ignoreCase.value,
        fixed: fixed.value,
        scope: scope.value as GrepScope,
        rev: scope.value === "rev" ? rev.value : undefined,
        pathFilter: pathFilter.value || undefined,
      });
      if (mine !== runSeq) return;
      files.value = res.files;
      truncated.value = res.truncated;
      collapsed.value = new Set();
    }
  } catch (err) {
    // 已经被切仓库 / 切范围作废的请求，失败也不该弹提示
    if (mine !== runSeq) return;
    const e = wrapError(err);
    message.error(e.message);
    files.value = [];
    hits.value = [];
  } finally {
    if (mine === runSeq) loading.value = false;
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
          :placeholder="
            isHistory
              ? '搜索引入或删除这段内容的提交（默认正则 -G，字面量 -S）'
              : '搜索代码内容（默认正则，勾选“字面量匹配”按原文搜）'
          "
          clearable
          @keyup.enter="onEnter"
        >
          <template #prefix>
            <span class="muted">{{ isHistory ? "log" : "grep" }}</span>
          </template>
        </n-input>
        <n-button type="primary" :loading="loading" @click="run">搜索</n-button>
      </div>
      <div class="grep-opts">
        <n-checkbox v-model:checked="ignoreCase">忽略大小写</n-checkbox>
        <n-checkbox v-model:checked="fixed">
          {{ isHistory ? "字面量匹配（-S）" : "字面量匹配" }}
        </n-checkbox>
        <n-select v-model:value="scope" :options="scopeOptions" size="small" class="scope" />
        <n-input
          v-if="scope === 'rev' || isHistory"
          v-model:value="rev"
          size="small"
          :placeholder="isHistory ? '提交范围，如 HEAD / main / a..b' : '提交引用，如 HEAD~1 / main'"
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
      <div
        v-if="searched && !loading && (isHistory ? !hits.length : !files.length)"
        class="empty-hint"
      >
        <n-empty description="没有匹配结果" />
      </div>

      <div v-else-if="isHistory && hits.length" class="results">
        <div class="result-meta muted">
          共 {{ hits.length }} 条提交
          <n-tag v-if="truncated" size="small" type="warning" :bordered="false">
            只显示前 {{ hits.length }} 条
          </n-tag>
        </div>
        <div v-for="hit in hits" :key="hit.id" class="commit">
          <div class="commit-head">
            <span class="sha">{{ hit.id.slice(0, 8) }}</span>
            <span class="commit-subject">{{ hit.subject }}</span>
            <n-button size="tiny" quaternary @click="openCommit(hit)">查看详情</n-button>
          </div>
          <div class="commit-meta muted">{{ formatTime(hit.time) }} · {{ hit.authorName }}</div>
          <div v-if="hit.files.length" class="commit-files">
            <span v-for="file in hit.files" :key="file">{{ file }}</span>
          </div>
        </div>
      </div>

      <div v-else-if="!isHistory && files.length" class="results">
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
.commit {
  border: 1px solid var(--border);
  border-radius: 6px;
  margin-bottom: 8px;
  padding: 8px 10px;
}
.commit-head {
  display: flex;
  align-items: center;
  gap: 10px;
}
.sha {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 12px;
  color: var(--accent);
  flex: none;
}
.commit-subject {
  font-size: 13px;
  color: var(--text-1);
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.commit-meta {
  font-size: 11px;
  margin-top: 4px;
}
.commit-files {
  margin-top: 6px;
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: 11px;
  color: var(--text-2);
}
.commit-files span {
  display: inline-block;
  margin-right: 12px;
}
.muted {
  color: var(--text-2);
}
</style>
