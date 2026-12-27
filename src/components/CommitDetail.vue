<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from "vue";
import { openUrl } from "@tauri-apps/plugin-opener";
import dayjs from "dayjs";
import {
  NAlert,
  NButton,
  NEmpty,
  NSpin,
  NSwitch,
  NTag,
} from "naive-ui";
import DiffView from "@/components/DiffView.vue";
import { forgeUrls, type ForgeUrls } from "@/api/forge";
import { formatBytes, formatDelta } from "@/format";
import type { Change, ChangeStatus } from "@/api/detail";
import type { Commit } from "@/api/commit";
import { useDetailStore } from "@/stores/detail";

/**
 * 「历史」页底部面板：选中提交的信息 + 它改了哪些文件 + 其中一个文件的差异。
 * 面板横向占满内容区：左侧一列是文件清单，右侧是差异正文，两边各自滚动。
 * 清单和差异都是现取的，行数据本身仍来自上方的列表（`commit`），这里不重复取一次提交。
 */
const props = defineProps<{
  repoId: number | null;
  commit: Commit | null;
}>();

const store = useDetailStore();
const emit = defineEmits<{ verify: [sha: string]; close: [] }>();

const STATUS_LETTER: Record<ChangeStatus, string> = {
  add: "A",
  modify: "M",
  delete: "D",
  rename: "R",
  copy: "C",
  typechange: "T",
};

const STATUS_CLASS: Record<ChangeStatus, string> = {
  add: "s-add",
  modify: "s-modify",
  delete: "s-delete",
  rename: "s-rename",
  copy: "s-rename",
  typechange: "s-modify",
};

const selectedPath = computed(() => store.file?.path ?? null);
const forgeLinks = ref<ForgeUrls | null>(null);

watch(
  () => [props.repoId, props.commit?.id] as const,
  async ([id, sha]) => {
    forgeLinks.value = null;
    if (id == null || !sha) return;
    try {
      forgeLinks.value = await forgeUrls(id, { sha });
    } catch {
      // 外链只是便利入口：解析不到 remote 时不该让提交详情报错
    }
  },
  { immediate: true },
);

/** 提交正文默认折成一行，长正文展开才占高度，避免把下方的文件/差异区挤没 */
const bodyOpen = ref(false);
const bodyLong = computed(() => {
  const body = props.commit?.body.trim() ?? "";
  // 阈值压低到 32 字：窄窗口里 40 多字也已经被省略号截断，再高就不给展开入口了
  return body.length > 32 || body.includes("\n");
});
watch(
  () => props.commit?.id,
  () => {
    bodyOpen.value = false;
  },
);

/* ---- 左栏文件清单宽度：可拖拽、可双击复位、按本地偏好记忆 ---- */
const FILES_MIN = 160;
const FILES_MAX = 460;
const FILES_DEFAULT = 260;
const DIFF_MIN = 300;
const FILES_WIDTH_KEY = "git-tidy:history:files-width";

function readFilesWidth(): number {
  try {
    const raw = localStorage.getItem(FILES_WIDTH_KEY);
    const parsed = raw === null ? Number.NaN : Number(raw);
    if (!Number.isFinite(parsed)) return FILES_DEFAULT;
    return Math.min(Math.max(parsed, FILES_MIN), FILES_MAX);
  } catch {
    return FILES_DEFAULT;
  }
}

function persistFilesWidth(value: number) {
  try {
    localStorage.setItem(FILES_WIDTH_KEY, String(value));
  } catch {
    // 存不下只是下次打开回到默认宽度，不值得打断拖拽
  }
}

const workspaceEl = ref<HTMLElement | null>(null);
const filesWidth = ref(readFilesWidth());
const filesDragging = ref(false);
let stopFilesDrag: (() => void) | null = null;

function startFilesResize(event: PointerEvent) {
  if (event.button !== 0) return;
  const el = workspaceEl.value;
  if (!el) return;
  const rect = el.getBoundingClientRect();
  // 工作区左边框 + 分隔条本身占掉一点；右栏至少留 DIFF_MIN，窗口窄时不能把 diff 挤没
  const left = rect.left + 1;
  const max = Math.min(FILES_MAX, Math.max(FILES_MIN, rect.width - DIFF_MIN - 3));
  const previousUserSelect = document.body.style.userSelect;
  filesDragging.value = true;
  document.body.style.userSelect = "none";
  const onMove = (move: PointerEvent) => {
    const next = Math.min(Math.max(move.clientX - left, FILES_MIN), max);
    filesWidth.value = Math.round(next);
  };
  const onUp = () => {
    filesDragging.value = false;
    document.body.style.userSelect = previousUserSelect;
    persistFilesWidth(filesWidth.value);
    stopFilesDrag?.();
  };
  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", onUp);
  window.addEventListener("blur", onUp);
  stopFilesDrag = () => {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("blur", onUp);
    stopFilesDrag = null;
  };
}

function resetFilesWidth() {
  filesWidth.value = FILES_DEFAULT;
  persistFilesWidth(FILES_DEFAULT);
}

onBeforeUnmount(() => stopFilesDrag?.());

/**
 * 一次提交总共改了多少。Rust 侧从完整的 numstat 汇总好带过来：清单超过闸门被截断时，
 * 前端手里的 changes 只是前缀，自己汇总会把总数报少
 */
const totals = computed(() => ({
  added: store.detail?.addedTotal ?? 0,
  deleted: store.detail?.deletedTotal ?? 0,
}));

/** 清单被闸门截断了：文件数照真实总数报，并写明只列了前一段 */
const changesTruncated = computed(
  () => (store.detail?.totalChanges ?? 0) > (store.detail?.changes.length ?? 0),
);

function pick(change: Change) {
  // 子模块指针那两个号是提交号不是 blob，点开只会得到一个查不到的对象（§7.4）
  if (props.repoId === null || change.gitlink) return;
  store.pickFile(props.repoId, change);
}

function countsOf(change: Change): string {
  if (change.gitlink) {
    // 全 40 位在这一栏摆不下也没必要：认前 8 位足够跳到子仓库里去找那一条
    const from = change.oldOid?.slice(0, 8) ?? "新增";
    const to = change.newOid?.slice(0, 8) ?? "移除";
    return `子模块指针 ${from} → ${to}`;
  }
  if (change.modeOnly) {
    return `仅权限 ${(change.oldMode ?? "?").slice(-3)} → ${(change.newMode ?? "?").slice(-3)}`;
  }
  if (change.lfs) {
    return `LFS · ${formatBytes(change.lfs.size)}`;
  }
  if (change.binary) {
    const sizes = formatDelta(change.oldSize, change.newSize);
    return sizes === "" ? "二进制文件" : `二进制 ${sizes}`;
  }
  return `+${change.added ?? 0} −${change.deleted ?? 0}`;
}

function toggleWhiteSpace(value: boolean) {
  if (props.repoId === null) return;
  store.setIgnoreWhiteSpace(props.repoId, value);
}

function retry() {
  if (props.repoId === null) return;
  store.retryDiff(props.repoId);
}

/**
 * 文件清单按目录树显示。
 *
 * 平铺路径（`subPackages/mine/distribution/index.vue`）在两个文件同属一个目录时毫无体现，
 * 一屏里全是重复前缀，真正不同的只有最后一段。按目录聚合之后，目录名只出现一次，
 * 同目录的改动自然挨在一起——IDEA 的 commit 面板就是这么排的。
 */
type DirNode = {
  kind: "dir";
  name: string;
  /** 完整路径，同时用作折叠状态的 key */
  path: string;
  children: TreeNode[];
  files: number;
  added: number;
  deleted: number;
};
type FileNode = { kind: "file"; change: Change; name: string; key: string };
type TreeNode = DirNode | FileNode;

const tree = computed<DirNode>(() => {
  const root: DirNode = {
    kind: "dir",
    name: "",
    path: "",
    children: [],
    files: 0,
    added: 0,
    deleted: 0,
  };
  for (const change of store.detail?.changes ?? []) {
    const parts = change.path.split("/");
    let dir = root;
    for (let index = 0; index < parts.length - 1; index += 1) {
      const name = parts[index];
      const path = parts.slice(0, index + 1).join("/");
      let next = dir.children.find(
        (node): node is DirNode => node.kind === "dir" && node.name === name,
      );
      if (!next) {
        next = { kind: "dir", name, path, children: [], files: 0, added: 0, deleted: 0 };
        dir.children.push(next);
      }
      dir = next;
    }
    dir.children.push({
      kind: "file",
      change,
      name: parts[parts.length - 1],
      key: `${change.path}:${change.oldPath ?? ""}`,
    });
  }

  // 目录在前、文件在后，各按名字排：树的顺序稳定，翻来翻去才不会重新找位置
  const finish = (node: DirNode) => {
    node.children.sort((a, b) => {
      if (a.kind !== b.kind) return a.kind === "dir" ? -1 : 1;
      return a.name.localeCompare(b.name, "zh");
    });
    for (const child of node.children) {
      if (child.kind !== "dir") continue;
      finish(child);
      node.files += child.files;
      node.added += child.added;
      node.deleted += child.deleted;
    }
    for (const child of node.children) {
      if (child.kind !== "file") continue;
      node.files += 1;
      node.added += child.change.added ?? 0;
      node.deleted += child.change.deleted ?? 0;
    }
  };
  finish(root);

  // 单链目录压成一行：`api/merchant` 这种只有一条子路径的中间层，展开与否都不带信息，
  // 一级一行只会把清单撑高、把真正的文件名挤到下面去。
  const compress = (node: DirNode) => {
    while (node.children.length === 1 && node.children[0].kind === "dir") {
      const only = node.children[0];
      node.name = node.name === "" ? only.name : `${node.name}/${only.name}`;
      node.path = only.path;
      node.children = only.children;
      node.files = only.files;
      node.added = only.added;
      node.deleted = only.deleted;
    }
    for (const child of node.children) if (child.kind === "dir") compress(child);
  };
  compress(root);
  return root;
});

/** 收起的目录。默认全展开：多数提交只改几个文件，收起来反倒要多点一次 */
const collapsed = reactive(new Set<string>());
// 换一条提交要清空：同名目录在另一条提交里可能就该展开，继承上一条的折叠状态像莫名少文件
watch(
  () => props.commit?.id,
  () => {
    collapsed.clear();
  },
);

function toggleDir(path: string) {
  if (collapsed.has(path)) collapsed.delete(path);
  else collapsed.add(path);
}

/** 把树摊成一行行：折叠掉的子树不进这个数组，模板只管顺序渲染 */
const visibleRows = computed(() => {
  const rows: { node: TreeNode; depth: number }[] = [];
  const walk = (nodes: TreeNode[], depth: number) => {
    for (const node of nodes) {
      rows.push({ node, depth });
      if (node.kind === "dir" && !collapsed.has(node.path)) walk(node.children, depth + 1);
    }
  };
  walk(tree.value.children, 0);
  return rows;
});

/** 复制成功后在按钮旁亮一下，代替一条 toast */
const copied = ref<"sha" | "message" | null>(null);

async function copy(text: string, which: "sha" | "message") {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // WebView 拒绝写剪贴板（没焦点等）时不改变提示，免得说了"已复制"其实没复制
    return;
  }
  copied.value = which;
  window.setTimeout(() => {
    if (copied.value === which) copied.value = null;
  }, 1200);
}

function copyMessage() {
  const row = props.commit;
  if (row === null) return;
  const body = row.body.trim();
  void copy(body === "" ? row.subject : `${row.subject}\n\n${body}`, "message");
}

</script>

<template>
  <div class="detail">
    <n-empty v-if="commit === null" description="选一条提交看它改了什么" class="placeholder" />

    <template v-else>
      <div class="top">
        <div class="head">
          <code class="sha" :title="commit.id">{{ commit.id.slice(0, 10) }}</code>
          <span class="subject" :title="commit.subject">{{ commit.subject }}</span>
          <span class="head-actions">
            <n-button quaternary size="tiny" title="复制完整 SHA" @click="copy(commit.id, 'sha')">
              {{ copied === "sha" ? "已复制" : "SHA" }}
            </n-button>
            <n-button quaternary size="tiny" title="复制提交信息（标题 + 正文）" @click="copyMessage">
              {{ copied === "message" ? "已复制" : "信息" }}
            </n-button>
            <n-button
              v-if="forgeLinks?.commit"
              quaternary
              size="tiny"
              :title="`在 ${forgeLinks.host} 打开这条提交`"
              @click="openUrl(forgeLinks.commit)"
            >
              {{ forgeLinks.host }}
            </n-button>
          </span>
          <n-button
            quaternary
            size="tiny"
            title="关闭详情（Esc）"
            class="head-close"
            @click="emit('close')"
          >
            ✕
          </n-button>
        </div>

        <div class="meta muted">
          {{ commit.authorName }} &lt;{{ commit.authorEmail }}&gt; ·
          {{ dayjs(commit.time * 1000).format("YYYY-MM-DD HH:mm") }}
          <template v-if="commit.signature">
            · <span class="sign-label">{{ commit.signature.label }}</span>
            <span v-if="commit.signature.signer">（{{ commit.signature.signer }}）</span>
            <n-button quaternary size="tiny" @click="emit('verify', commit.id)">验签</n-button>
          </template>
          <span v-else>· 未签名</span>
        </div>
        <div v-if="commit.body" class="body-wrap">
          <pre class="body" :class="{ expanded: bodyOpen }" :title="bodyOpen ? undefined : commit.body">{{ commit.body }}</pre>
          <n-button
            v-if="bodyLong"
            quaternary
            size="tiny"
            class="body-toggle"
            :title="bodyOpen ? '收起提交正文' : '展开提交正文'"
            @click="bodyOpen = !bodyOpen"
          >
            {{ bodyOpen ? "收起" : "展开" }}
          </n-button>
        </div>
      </div>

      <n-alert
        v-if="store.error"
        type="error"
        :title="store.error.message"
        class="block"
      >
        <div>错误码：{{ store.error.code }}</div>
        <pre v-if="store.error.detail" class="raw-output">{{ store.error.detail }}</pre>
      </n-alert>

      <div v-else-if="store.loading" class="waiting">
        <n-spin size="small" />
        <span class="muted">正在读这条提交改了哪些文件…</span>
      </div>

      <div v-else-if="store.detail && store.detail.totalChanges === 0" class="no-change">
        <n-empty size="small" description="这次提交没有改动文件（例如空合并）" />
      </div>

      <div
        v-else-if="store.detail"
        ref="workspaceEl"
        class="workspace"
        :style="{ '--files-width': `${filesWidth}px` }"
      >
        <aside class="files-pane">
          <div class="files">
            <div class="files-line muted">
              <!-- 文件数照 Rust 报的真实总数：清单超过闸门被截断时 changes.length 会少 -->
              <span>{{ store.detail.totalChanges }} 个文件</span>
              <span>+{{ totals.added }} −{{ totals.deleted }}</span>
              <span v-if="changesTruncated" class="truncated-note">
                改动文件太多，只列了前 {{ store.detail.changes.length }} 个
              </span>
              <!--
                合并提交给的是对**第一父**的差集（Rust 侧显式 diff <sha>^1 <sha>），
                不写这一句，看到"只有一两个文件"会以为这次合并没带别的东西进来。
              -->
              <span v-if="store.detail.merge" class="merge-note">
                合并提交：相对第一父 {{ store.detail.parents[0]?.slice(0, 8) }}
              </span>
            </div>

            <template v-for="row in visibleRows" :key="row.node.kind === 'dir' ? `d:${row.node.path}` : row.node.key">
              <div
                v-if="row.node.kind === 'dir'"
                class="dir"
                :style="{ paddingLeft: `${8 + row.depth * 14}px` }"
                :title="row.node.path"
                @click="toggleDir(row.node.path)"
              >
                <span class="caret" :class="{ closed: collapsed.has(row.node.path) }">▾</span>
                <span class="dir-name">{{ row.node.name }}</span>
                <span class="counts muted">{{ row.node.files }} 个</span>
                <span class="counts muted delta">+{{ row.node.added }} −{{ row.node.deleted }}</span>
              </div>
              <div
                v-else
                class="file"
                :class="{ picked: row.node.change.path === selectedPath, plain: row.node.change.gitlink }"
                :style="{ paddingLeft: `${8 + row.depth * 14}px` }"
                @click="pick(row.node.change)"
              >
                <span class="letter" :class="STATUS_CLASS[row.node.change.status]">
                  {{ STATUS_LETTER[row.node.change.status] }}
                </span>
                <span
                  class="path"
                  :title="
                    row.node.change.oldPath
                      ? `${row.node.change.oldPath} → ${row.node.change.path}`
                      : row.node.change.path
                  "
                >
                  {{ row.node.name }}
                  <span v-if="row.node.change.oldPath" class="muted">（原 {{ row.node.change.oldPath }}）</span>
                </span>
                <span class="counts muted">{{ countsOf(row.node.change) }}</span>
                <n-tag
                  v-if="row.node.change.score !== null && row.node.change.score < 100"
                  size="small"
                  :bordered="false"
                >
                  {{ row.node.change.score }}%
                </n-tag>
              </div>
            </template>
          </div>
        </aside>

        <div
          class="files-divider"
          :class="{ dragging: filesDragging }"
          title="拖动调整文件清单宽度，双击恢复默认"
          @pointerdown="startFilesResize"
          @dblclick="resetFilesWidth"
        ></div>

        <section class="diff-pane">
          <div class="diff-line">
            <span class="file-title">{{ store.file?.path ?? "" }}</span>
            <label class="ws muted">
              <n-switch size="small" :value="store.ignoreWhiteSpace" @update:value="toggleWhiteSpace" />
              忽略空白
            </label>
          </div>

          <diff-view :diff="store.diff" :loading="store.diffLoading" :error="store.diffError" @retry="retry" />
        </section>
      </div>
    </template>
  </div>
</template>

<style scoped>
.detail {
  display: flex;
  flex-direction: column;
  gap: 6px;
  height: 100%;
  box-sizing: border-box;
  padding: 8px 12px 10px;
  overflow: hidden;
  font-size: 13px;
}

/* 提交头：标题、元信息、正文压成一块；底下的 workspace 吃掉剩余高度 */
.top {
  flex: none;
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.head {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}






.sha {
  flex: none;
  color: var(--accent);
  font-size: 12px;
}

.subject {
  flex: 0 1 auto;
  min-width: 0;
  font-weight: 600;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.meta {
  font-size: 12px;
  line-height: 1.5;
}

.sign-label {
  color: var(--text-2);
}

.meta :deep(.n-button) {
  vertical-align: middle;
}

/* 复制按钮平时压得很淡：一天也用不上一次，不该跟提交信息抢视线 */
.head-actions {
  display: flex;
  align-items: center;
  gap: 2px;
  flex: none;
  margin-left: auto;
  margin-right: -4px;
  opacity: 0.45;
  transition: opacity 120ms ease;
}

.head:hover .head-actions {
  opacity: 1;
}

/* 关闭按钮常驻可见：面板标题那一行省掉之后，这是唯一明确的收起入口 */
.head-close {
  flex: none;
  margin-right: -4px;
}

.no-change {
  padding: 18px 0;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface);
}

/* 目录行：整行可点，用来折叠；比文件行轻，避免和"文件"抢注意力 */
.dir {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 3px 8px;
  border-bottom: 1px solid var(--surface-sunken);
  cursor: pointer;
  color: var(--text-2);
  font-size: 12px;
}

.dir:hover {
  background: var(--surface-hover);
}

.caret {
  flex: none;
  width: 10px;
  text-align: center;
  font-size: 10px;
  transition: transform 120ms ease;
}

.caret.closed {
  transform: rotate(-90deg);
}

.dir-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  font-family: var(--font-mono);
}

.dir .delta {
  opacity: 0.75;
}

.body-wrap {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  min-width: 0;
  margin-top: 2px;
}

.body {
  flex: 1;
  min-width: 0;
  margin: 0;
  padding: 4px 8px;
  background: var(--surface-sunken);
  border-radius: 6px;
  /* 默认折成一行：长正文不占高度，要看全文点旁边的展开 */
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  font-family: inherit;
  font-size: 12px;
  line-height: 18px;
}

.body.expanded {
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 96px;
  overflow: auto;
}

.body-toggle {
  flex: none;
}

.block {
  margin-top: 0;
  /* 报错详情可能很长：面板高度有限，让它自己滚，不能被 .detail 的 overflow:hidden 裁掉 */
  flex: 0 1 auto;
  min-height: 0;
  overflow: auto;
}

.waiting {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 12px 4px;
}

/* ---- 宽面板工作区：左文件清单 / 右差异正文，中间一条可拖分隔条 ---- */
.workspace {
  flex: 1;
  min-height: 0;
  display: flex;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface);
  overflow: hidden;
}

.files-pane {
  flex: none;
  width: var(--files-width, 260px);
  min-width: 160px;
  /* 右栏至少留 300px：窗口变窄或用户把左栏拖太宽时由这里兜底 */
  max-width: calc(100% - 300px);
  min-height: 0;
  display: flex;
  overflow: hidden;
}

.files-divider {
  flex: none;
  width: 3px;
  cursor: col-resize;
  background: var(--border);
  position: relative;
  transition: background 120ms ease;
}

.files-divider:hover,
.files-divider.dragging {
  background: var(--accent);
}

.files-divider::after {
  content: "";
  position: absolute;
  display: block;
  inset: 0 -5px;
}

.diff-pane {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.files {
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow: auto;
}

.files-line {
  display: flex;
  flex-wrap: wrap;
  column-gap: 10px;
  row-gap: 2px;
  padding: 5px 8px;
  border-bottom: 1px solid var(--border-soft);
  font-size: 12px;
  background: var(--surface-sunken);
  position: sticky;
  top: 0;
  z-index: 1;
}

.merge-note {
  color: var(--warn-text);
}

/* 清单被闸门截断：与 merge-note 同一档警示色，但语义是"这份清单不完整" */
.truncated-note {
  color: var(--warn-text);
}

.file {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 8px;
  border-bottom: 1px solid var(--surface-sunken);
  cursor: pointer;
}

.file:hover {
  background: var(--surface-hover);
}

.file.picked {
  background: var(--surface-selected);
}

/* 子模块指针没有差异可看，就不该装作能点 */
.file.plain {
  cursor: default;
}

.letter {
  flex: none;
  width: 18px;
  height: 18px;
  line-height: 18px;
  text-align: center;
  border-radius: 4px;
  font-size: 11px;
  font-family: var(--font-mono);
  color: var(--surface);
}

.s-add {
  background: var(--ok-text);
}

.s-modify {
  background: var(--warn-text);
}

.s-delete {
  background: var(--error-text);
}

.s-rename {
  background: var(--status-rename-bg);
}

.path {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.counts {
  flex: none;
}

.diff-line {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 5px 8px;
  background: var(--surface-sunken);
  border-bottom: 1px solid var(--border-soft);
}

.diff-pane :deep(.diff) {
  flex: 1;
  min-height: 0;
}

.file-title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  font-family: var(--font-mono);
  font-size: 12px;
}

.ws {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}

.muted {
  font-size: 12px;
  opacity: 0.7;
}

.raw-output {
  margin: 8px 0 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}

.placeholder {
  padding-top: 18vh;
}
</style>
