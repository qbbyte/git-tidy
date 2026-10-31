<script setup lang="ts">
import { computed, ref, watch } from "vue";
import {
  NAlert,
  NAutoComplete,
  NButton,
  NCard,
  NIcon,
  NInput,
  NModal,
  NSelect,
  NSpace,
  NSpin,
  NTag,
} from "naive-ui";
import CircleCheckIcon from "@vicons/tabler/es/CircleCheck";
import { wrapError, type GitTidyError } from "@/api/client";
import { messageCheck, type Draft, type Spec, type Violation } from "@/api/spec";
import {
  commitSplit,
  splitContext,
  type SplitContext,
  type SplitReport,
} from "@/api/split";
import type { WorkingFile } from "@/api/status";
import { requestCommitGroups, type GeneratedGroup } from "@/api/ai";
import { GROUP_MAX_DIFF_CHARS, shrinkDiff, type ShrunkDiff } from "@/lib/ai";
import { usePrefsStore } from "@/stores/prefs";

/**
 * AI 拆分提交的预览与编辑。
 *
 * 这里只负责"让用户看清并改对"：分组、描述、文件归属都必须在提交前摊开。
 * 合规判定仍由 Rust 侧 `message_check` 给出，真正的落库由 `commit_split` 一次性完成；
 * 任何一组失败，后端会整批回退，工作区里的改动原地不动。
 */
const props = defineProps<{
  repoId: number;
  spec: Spec | null;
  scopes: string[];
  show: boolean;
  locked: boolean;
}>();
const emit = defineEmits<{
  (event: "update:show", value: boolean): void;
  (event: "committed"): void;
}>();

interface EditableGroup {
  key: number;
  type: string | null;
  scope: string;
  description: string;
  body: string;
  footer: string;
  paths: string[];
}

const prefsStore = usePrefsStore();

/** 输入停顿后再发 IPC：每组一次校验，逐字符发会变成一串无关紧要的请求 */
const CHECK_DELAY_MS = 250;

const loading = ref(false);
const aiLoading = ref(false);
const submitting = ref(false);
const checking = ref(false);
const context = ref<SplitContext | null>(null);
const groups = ref<EditableGroup[]>([]);
const checks = ref<Record<number, { conformant: boolean; violations: Violation[] }>>({});
const error = ref<GitTidyError | null>(null);
const aiError = ref<string | null>(null);
const shrink = ref<ShrunkDiff | null>(null);
const success = ref<SplitReport | null>(null);
const unknownFromAi = ref<string[]>([]);
const duplicateFromAi = ref<string[]>([]);

let nextKey = 1;
let checkTimer: ReturnType<typeof setTimeout> | undefined;
let checkSeq = 0;
/**
 * 每次重新加载自增。AI 分组最长要等 90 秒（且是"多久没有新数据"而不是总时长），
 * 期间用户可能关掉再打开、或切到别的仓库：在途请求回来时必须能认出自己已经过期，
 * 否则旧仓库的分组会盖在新界面上。
 */
let session = 0;

const typeOptions = computed(() =>
  (props.spec?.types ?? []).map((value) => ({ label: value, value })),
);
const scopeOptions = computed(() => props.scopes);

const filesByPath = computed(() => {
  const map = new Map<string, WorkingFile>();
  for (const file of context.value?.files ?? []) map.set(file.path, file);
  return map;
});

const assigned = computed(() => {
  const set = new Set<string>();
  for (const group of groups.value) for (const path of group.paths) set.add(path);
  return set;
});

const unassigned = computed(() =>
  (context.value?.files ?? []).filter((file) => !assigned.value.has(file.path)),
);

const omitted = computed(() => context.value?.omitted ?? []);

/** 同一文件既有已暂存又有未暂存改动：拆分按工作区整文件提交，暂存那一半会被一起带上 */
const partiallyStaged = computed(
  () =>
    (context.value?.files ?? []).filter(
      (file) => file.staged && !file.untracked && file.worktreeStatus !== " ",
    ).length,
);

const groupOptions = computed(() =>
  groups.value.map((group, index) => ({
    label: `第 ${index + 1} 组：${group.description.trim() || "未命名"}`,
    value: group.key,
  })),
);

const aiConfig = computed(() => prefsStore.prefs?.ai);
const aiEnabled = computed(() => {
  const ai = aiConfig.value;
  return !!ai && !!ai.endpoint.trim() && !!ai.model.trim();
});

const shrinkHint = computed(() => {
  const result = shrink.value;
  if (!result?.truncated) return "";
  const parts: string[] = [];
  if (result.clippedFiles > 0) parts.push(`${result.clippedFiles} 个文件的正文只保留了开头`);
  if (result.foldedFiles > 0) parts.push(`${result.foldedFiles} 个锁文件 / 生成物只保留了增删统计`);
  if (result.skippedFiles > 0) parts.push(`${result.skippedFiles} 个文件的 diff 整个没纳入`);
  return `改动超过预算，已按文件分配额度：${parts.join("，") || "正文已按额度截短"}。文件清单是完整的，分组不会因此漏文件。`;
});

function subjectOf(group: EditableGroup): string {
  const description = group.description.trim();
  if (!group.type) return description;
  const scope = group.scope.trim() ? `(${group.scope.trim()})` : "";
  return `${group.type}${scope}: ${description}`;
}

function draftOf(group: EditableGroup): Draft {
  return {
    subject: subjectOf(group),
    body: group.body,
    footer: group.footer,
  };
}

function fileState(file: WorkingFile | undefined): string {
  if (!file) return "已不在列表里";
  if (file.fromPath) return `重命名自 ${file.fromPath}`;
  if (file.untracked) return "未跟踪（新文件）";
  const pair = `${file.indexStatus}${file.worktreeStatus}`.trim();
  if (!pair) return "有改动";
  return pair;
}

function blockersOf(group: EditableGroup): Violation[] {
  return checks.value[group.key]?.violations.filter((item) => item.blocking) ?? [];
}

const allConformant = computed(
  () =>
    groups.value.length > 0 &&
    groups.value.every((group) => checks.value[group.key]?.conformant === true),
);

const canSubmit = computed(
  () =>
    !loading.value &&
    !aiLoading.value &&
    !checking.value &&
    !submitting.value &&
    !props.locked &&
    allConformant.value &&
    unassigned.value.length === 0 &&
    groups.value.every((group) => group.paths.length > 0),
);

function scheduleChecks() {
  if (checkTimer !== undefined) clearTimeout(checkTimer);
  checkTimer = setTimeout(runChecks, CHECK_DELAY_MS);
}

async function runChecks() {
  const seq = ++checkSeq;
  const snapshot = groups.value.map((group) => ({ key: group.key, draft: draftOf(group) }));
  if (snapshot.length === 0) {
    checks.value = {};
    checking.value = false;
    return;
  }
  checking.value = true;
  try {
    const results = await Promise.all(
      snapshot.map((item) => messageCheck(props.repoId, item.draft)),
    );
    if (seq !== checkSeq) return;
    const next: Record<number, { conformant: boolean; violations: Violation[] }> = {};
    snapshot.forEach((item, index) => {
      next[item.key] = {
        conformant: results[index].conformant,
        violations: results[index].violations,
      };
    });
    checks.value = next;
  } catch (err) {
    if (seq === checkSeq) error.value = wrapError(err);
  } finally {
    if (seq === checkSeq) checking.value = false;
  }
}

function resetState() {
  session++;
  context.value = null;
  groups.value = [];
  checks.value = {};
  error.value = null;
  aiError.value = null;
  shrink.value = null;
  success.value = null;
  unknownFromAi.value = [];
  duplicateFromAi.value = [];
  // 上一轮的请求可能还在路上；它回来时会被 session 挡掉，就不会再复位这几个标志
  loading.value = false;
  aiLoading.value = false;
  checking.value = false;
  checkSeq++;
  if (checkTimer !== undefined) clearTimeout(checkTimer);
}

async function load() {
  const repoId = props.repoId;
  resetState();
  const seq = session;
  loading.value = true;
  try {
    const loaded = await splitContext(repoId);
    if (seq !== session || repoId !== props.repoId || !props.show) return;
    context.value = loaded;
    await generate(loaded, seq);
  } catch (err) {
    if (seq === session) error.value = wrapError(err);
  } finally {
    if (seq === session) loading.value = false;
  }
}

/** 向模型要分组。失败不阻塞界面：文件仍可手动分组。 */
async function generate(loaded: SplitContext, seq: number) {
  if (seq !== session) return;
  const config = aiConfig.value;
  if (!config || !aiEnabled.value) {
    aiError.value = "AI 模型未配置，可以手动添加分组，或在设置里填好 Base URL / Key / 模型后再来";
    scheduleChecks();
    return;
  }
  aiLoading.value = true;
  aiError.value = null;
  unknownFromAi.value = [];
  duplicateFromAi.value = [];
  try {
    shrink.value = shrinkDiff(loaded.diff, GROUP_MAX_DIFF_CHARS);
    const files = loaded.files.map((file) => ({
      path: file.path,
      indexStatus: file.indexStatus,
      worktreeStatus: file.worktreeStatus,
      fromPath: file.fromPath,
      untracked: file.untracked,
    }));
    const generated = await requestCommitGroups(
      config,
      files,
      loaded.diff,
      props.spec?.types ?? [],
      loaded.omitted,
    );
    if (seq !== session) return;
    applyGenerated(generated.groups, loaded.files);
  } catch (err) {
    if (seq === session) aiError.value = err instanceof Error ? err.message : String(err);
  } finally {
    if (seq === session) {
      aiLoading.value = false;
      scheduleChecks();
    }
  }
}

function applyGenerated(generated: GeneratedGroup[], files: WorkingFile[]) {
  const alias = new Map<string, string>();
  for (const file of files) {
    alias.set(file.path, file.path);
    if (file.fromPath) alias.set(file.fromPath, file.path);
  }

  const used = new Set<string>();
  const unknown: string[] = [];
  const duplicate: string[] = [];
  const next: EditableGroup[] = [];
  for (const item of generated) {
    const paths: string[] = [];
    for (const raw of item.files) {
      const path = alias.get(raw);
      if (!path) {
        unknown.push(raw);
        continue;
      }
      if (used.has(path)) {
        duplicate.push(path);
        continue;
      }
      used.add(path);
      paths.push(path);
    }
    if (paths.length === 0) continue;
    next.push({
      key: nextKey++,
      type: item.type,
      scope: item.scope,
      description: item.description,
      body: item.body,
      footer: "",
      paths,
    });
  }

  groups.value = next;
  unknownFromAi.value = [...new Set(unknown)];
  duplicateFromAi.value = [...new Set(duplicate)];
  scheduleChecks();
}

function addGroup() {
  groups.value.push({
    key: nextKey++,
    type: null,
    scope: "",
    description: "",
    body: "",
    footer: "",
    paths: [],
  });
  scheduleChecks();
}

function deleteGroup(group: EditableGroup) {
  groups.value = groups.value.filter((item) => item.key !== group.key);
  scheduleChecks();
}

function removeFile(group: EditableGroup, path: string) {
  group.paths = group.paths.filter((item) => item !== path);
}

function assignFile(path: string, groupKey: number) {
  for (const group of groups.value) {
    group.paths = group.paths.filter((item) => item !== path);
  }
  const target = groups.value.find((group) => group.key === groupKey);
  if (target) target.paths.push(path);
}

async function submit() {
  if (!canSubmit.value || !context.value) return;
  const repoId = props.repoId;
  const expectedHead = context.value.head;
  const seq = session;
  const payload = groups.value.map((group) => ({
    subject: subjectOf(group),
    body: group.body,
    footer: group.footer,
    paths: group.paths,
  }));
  submitting.value = true;
  error.value = null;
  try {
    const report = await commitSplit(repoId, payload, expectedHead);
    // 提交已经发生，界面必须刷新；但预览结果只在还停在同一次会话里时才画出来
    emit("committed");
    if (seq === session) success.value = report;
  } catch (err) {
    // 后端在 batch 作用域里已整体回退；这里只需把原因和组号如实摆出来
    if (seq === session) error.value = wrapError(err);
  } finally {
    submitting.value = false;
  }
}

function retryAi() {
  if (!context.value) {
    void load();
    return;
  }
  if (aiLoading.value) return;
  void generate(context.value, session);
}

function close() {
  emit("update:show", false);
}

watch(
  () => props.show,
  (value) => {
    if (value) void load();
  },
);
watch(
  () => props.repoId,
  () => {
    if (props.show) void load();
  },
);
watch(groups, scheduleChecks, { deep: true });
</script>

<template>
  <n-modal
    :show="show"
    preset="card"
    title="AI 拆分提交"
    :class="success ? 'split-modal split-modal--done' : 'split-modal'"
    :bordered="false"
    :mask-closable="false"
    :close-on-esc="false"
    @update:show="(value: boolean) => !value && close()"
  >
    <n-spin :show="loading || aiLoading">
      <div class="split-body">
        <div v-if="success" class="done">
          <div class="done-head">
            <n-icon :component="CircleCheckIcon" size="18" class="done-check" />
            <span class="done-title">已按分组提交 {{ success.commits.length }} 条</span>
          </div>

          <div v-for="commit in success.commits" :key="commit.id" class="commit-row">
            <code>{{ commit.id.slice(0, 8) }}</code>
            <span :title="commit.subject">{{ commit.subject }}</span>
          </div>

          <div class="done-note">
            <template v-if="success.headBefore">
              整批提交已记入操作日志；还原点 <code>{{ success.backupRef }}</code> 指向提交前的位置。
            </template>
            <template v-else>
              这是仓库的第一批提交。提交前没有 HEAD，历史无法软回退，操作日志里记有本次拆分。
            </template>
          </div>

          <n-space justify="end">
            <n-button type="primary" size="small" @click="close">完成</n-button>
          </n-space>
        </div>

        <n-space v-else vertical size="medium">
          <n-alert v-if="locked" type="warning" :bordered="false">
            仓库卡在合并 / 变基等操作中间，先完成或中止它，才能拆分提交。
          </n-alert>

          <n-alert v-if="shrinkHint" type="warning" :bordered="false">
            {{ shrinkHint }}
          </n-alert>

          <n-alert v-if="partiallyStaged > 0" type="info" :bordered="false">
            有 {{ partiallyStaged }} 个文件同时有已暂存与未暂存改动。拆分提交按
            <strong>工作区内容整文件</strong>提交，这些文件的暂存那一半会一起进入对应组的提交。
          </n-alert>

          <n-alert
            v-if="omitted.length"
            type="warning"
            :bordered="false"
            :title="`${omitted.length} 个未跟踪文件读不到正文，AI 只能按文件名分组`"
          >
            <div class="path-list">{{ omitted.join("、") }}</div>
          </n-alert>

          <n-alert
            v-if="unknownFromAi.length"
            type="warning"
            :bordered="false"
            :title="`AI 给出了 ${unknownFromAi.length} 个不在当前改动里的路径，已忽略`"
          >
            <div class="path-list">{{ unknownFromAi.join("、") }}</div>
          </n-alert>

          <n-alert
            v-if="duplicateFromAi.length"
            type="warning"
            :bordered="false"
            :title="`AI 把 ${duplicateFromAi.length} 个文件分到了多组，只保留了第一组`"
          >
            <div class="path-list">{{ duplicateFromAi.join("、") }}</div>
          </n-alert>

          <n-alert v-if="aiError" type="warning" :bordered="false" title="AI 分组不可用">
            <div>{{ aiError }}</div>
            <n-space justify="end" style="margin-top: 8px">
              <n-button size="small" :loading="aiLoading" @click="retryAi">重试</n-button>
            </n-space>
          </n-alert>

          <n-alert
            v-if="unassigned.length"
            type="warning"
            :bordered="false"
            :title="`还有 ${unassigned.length} 个文件没有分组`"
          >
            每个文件都必须且只能属于一组，全部分完才能提交。
          </n-alert>

          <n-card
            v-for="(group, index) in groups"
            :key="group.key"
            size="small"
            :title="`第 ${index + 1} 组`"
          >
            <template #header-extra>
              <n-button text type="error" size="small" @click="deleteGroup(group)">
                删除这一组
              </n-button>
            </template>

            <n-space vertical size="small">
              <n-space align="center" size="small" :wrap="true">
                <n-select
                  v-model:value="group.type"
                  :options="typeOptions"
                  placeholder="type"
                  style="width: 130px"
                  filterable
                  :tag="typeOptions.length === 0"
                />
                <n-auto-complete
                  v-model:value="group.scope"
                  :options="scopeOptions"
                  placeholder="scope（可选）"
                  style="width: 150px"
                  clearable
                />
                <n-input
                  v-model:value="group.description"
                  placeholder="描述这一组的改动"
                  style="min-width: 320px; flex: 1"
                />
              </n-space>

              <div class="counter">
                标题 {{ [...subjectOf(group)].length }} / {{ spec?.subjectMaxLength ?? 72 }} 字符
              </div>

              <n-input
                v-model:value="group.body"
                type="textarea"
                placeholder="正文（可选）：一行一个要点，如 1. 修复导出列错位"
                :autosize="{ minRows: 2, maxRows: 6 }"
              />
              <n-input
                v-model:value="group.footer"
                size="small"
                placeholder="脚注（可选）：Refs: #123"
              />

              <div v-if="group.paths.length" class="file-tags">
                <n-tag
                  v-for="path in group.paths"
                  :key="path"
                  size="small"
                  closable
                  @close="removeFile(group, path)"
                >
                  {{ path }}
                  <span class="file-state">{{ fileState(filesByPath.get(path)) }}</span>
                </n-tag>
              </div>
              <div v-else class="muted">这一组还没有文件，从未分组列表里加进来</div>

              <div v-if="blockersOf(group).length" class="violations">
                <div v-for="item in blockersOf(group)" :key="item.reason" class="violation">
                  <n-tag type="error" size="small" :bordered="false">
                    {{ item.title }}
                  </n-tag>
                  <span class="muted">{{ item.hint }}</span>
                </div>
              </div>
            </n-space>
          </n-card>

          <n-button dashed @click="addGroup">+ 添加一组</n-button>

          <n-card v-if="unassigned.length" size="small" title="未分组文件">
            <div v-for="file in unassigned" :key="file.path" class="unassigned-row">
              <div class="unassigned-name">
                <span class="path">{{ file.path }}</span>
                <span class="muted">{{ fileState(file) }}</span>
              </div>
              <n-select
                size="small"
                placeholder="加入哪一组"
                :options="groupOptions"
                style="width: 200px"
                @update:value="(key: string | number | null) => typeof key === 'number' && assignFile(file.path, key)"
              />
            </div>
          </n-card>

          <n-alert v-if="error" type="error" :title="error.message">
            <div>错误码：{{ error.code }}</div>
            <div v-if="error.code === 'split_failed'" class="muted">
              本次拆分已整体回退，工作区里的改动都还在；按照上面的组号与原因修改后再试。
            </div>
            <pre v-if="error.detail" class="raw-output">{{ error.detail }}</pre>
          </n-alert>

          <n-space justify="end" align="center">
            <span v-if="checking" class="muted">校验分组信息中…</span>
            <n-button :disabled="submitting" @click="close">取消</n-button>
            <n-button
              type="primary"
              :loading="submitting"
              :disabled="!canSubmit"
              @click="submit"
            >
              提交 {{ groups.length }} 组
            </n-button>
          </n-space>
        </n-space>
      </div>
    </n-spin>
  </n-modal>
</template>

<style scoped>
.split-body {
  max-height: 70vh;
  overflow-y: auto;
  padding-right: 4px;
}

.counter {
  font-size: 12px;
  opacity: 0.7;
}

.muted {
  font-size: 12px;
  opacity: 0.7;
}

.path-list {
  margin-top: 4px;
  font-size: 12px;
  word-break: break-all;
}

.file-tags {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.file-state {
  margin-left: 6px;
  font-size: 11px;
  opacity: 0.65;
}

.violations {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.violation {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}

.unassigned-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 4px 0;
}

.unassigned-name {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.path {
  font-size: 12px;
  word-break: break-all;
}

/* 成功态：一行结论 + 每条提交一行 + 灰字还原点，不再用大图标居中那套 */
.done {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.done-head {
  display: flex;
  align-items: center;
  gap: 8px;
}

.done-check {
  color: var(--ok-text);
}

.done-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-1);
}

.commit-row {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 13px;
  min-width: 0;
}

.commit-row code {
  flex: none;
}

/* 标题不折行：长描述省略号收尾，完整内容在 title 里 */
.commit-row span {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.done-note {
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-3);
}

.raw-output {
  margin: 8px 0 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}
</style>

<style>
.n-card.split-modal {
  width: 880px;
  max-width: 94vw;
}

/* 成功态只有一列短行，880 的编辑宽度会让它看起来像坏了的对话框 */
.n-card.split-modal--done {
  width: 520px;
}
</style>
