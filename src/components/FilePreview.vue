<script setup lang="ts">
import { computed, ref } from "vue";
import { NAlert, NButton, NPopconfirm, NSpin, NSwitch, NTag, useMessage } from "naive-ui";
import DiffView from "@/components/DiffView.vue";
import { filesDiscard } from "@/api/write";
import { formatBytes } from "@/format";
import { useDetailStore } from "@/stores/detail";
import { usePreviewStore } from "@/stores/preview";
import { wrapError } from "@/api/client";
import { runMergetool } from "@/api/tools";
import { useExternalEditor } from "@/composables/useExternalEditor";
import { useReposStore } from "@/stores/repos";
import { useWriteStore } from "@/stores/write";

/**
 * 提交页中间的差异栏：左栏点中的那个文件，画它属于哪一列的那一半改动。
 *
 * 取数是 `usePreviewStore` 按侧别分派的（已暂存 = HEAD → 索引，变更 = 索引 → 工作区），
 * 这里只负责画。标题上那句提示是这一栏存在的理由本身——提交页里最要紧的疑问就是
 * "我现在看的这一份，到底会不会被提交"。
 *
 * 「分段暂存」也挂在这一栏的标题上：它的输入正是这里画着的这份未暂存差异，
 * 摆在旁边比挤在文件名后面更说得通，顺带把列表行整整齐齐地只剩勾选框、标签和路径。
 */
defineProps<{
  /** 当前这个文件能不能分段（看的必须是未暂存那一半，且不是未跟踪 / 冲突） */
  canPartial: boolean;
  /** 分段面板是不是正开着 */
  partialOpen: boolean;
  /** 正在看的这个文件是不是冲突文件：是的话摆出「合并工具」入口 */
  conflict?: boolean;
}>();

const emit = defineEmits<{ togglePartial: []; close: [] }>();

const preview = usePreviewStore();
const repos = useReposStore();
const detail = useDetailStore();
const writes = useWriteStore();
const message = useMessage();
const { editorConfigured, open: openInEditor } = useExternalEditor();

/** mergetool 会等到合并工具关闭才返回，期间按钮转圈并挡住重复点击 */
const merging = ref(false);
const discarding = ref(false);

async function discardCurrent() {
  const id = repos.currentId;
  const path = preview.path;
  if (id === null || path === null || discarding.value) return;
  discarding.value = true;
  try {
    const res = await filesDiscard(id, [path]);
    repos.workingFiles = res.files;
    detail.close();
    message.success("已丢弃工作区改动，已暂存的内容保留");
  } catch (err) {
    message.error(wrapError(err).message);
  } finally {
    discarding.value = false;
  }
}

function openInCurrentEditor() {
  if (preview.path === null) return;
  void openInEditor(preview.path);
}

async function resolveWithMergetool() {
  const id = repos.currentId;
  const path = preview.path;
  if (id === null || path === null || merging.value) return;
  merging.value = true;
  try {
    await runMergetool(id, path);
    // 合并工具关闭后文件可能已经被标成已解决：重读工作区与冲突清单，预览随 workingFiles 自动同步
    await repos.refreshAll();
    await writes.loadConflicts();
    message.success("合并工具已关闭；确认结果后记得把文件暂存");
  } catch (err) {
    message.error(wrapError(err).message);
  } finally {
    merging.value = false;
  }
}

const SIDE_LABEL = { staged: "已暂存", worktree: "变更" } as const;

/**
 * 标题上那句提示。
 *
 * 按侧别说清"这一份算不算数"；而未跟踪文件走的是正文预览（没有可比的另一侧），
 * 那时该说的是"为什么这里不是差异"。
 */
const hint = computed(() => {
  if (preview.kind === "content") return "还没 git add：下面是它现在的全文";
  return preview.side === "staged"
    ? "这一份就是「提交」要落盘的改动"
    : "这一份还没 git add，不会被提交";
});

/**
 * 正文那一档要画的东西，**在脚本里算好**。
 *
 * 不在模板里逐项写 `preview.content?.x`：prop 是 `FileContent | null`，而"这一段只在
 * 非 null 时才渲染"这件事模板条件表达不出来（DiffView 顶部那条注释讲的是同一件事）。
 */
const contentView = computed(() => {
  const got = preview.content;
  if (got === null) return null;
  // 内容是一份 LFS 指针（缺对象、还没被 smudge 的工作区文件）：不把三行指针当正文画
  if (got.lfs) {
    return { lfs: got.lfs, text: "", hasText: false, notice: "" };
  }
  return {
    lfs: null,
    text: got.text ?? "",
    hasText: got.text !== undefined,
    notice: got.binary
      ? `二进制内容，不能按行看（${formatBytes(got.size)}）。`
      : got.truncated
        ? `文件超过一次显示的闸门，只给前一段（共 ${formatBytes(got.size)}）。`
        : "",
  };
});
</script>

<template>
  <div class="preview">
    <div v-if="preview.path === null" class="placeholder">
      <div class="empty-state">
        <span class="empty-title">还没有选中文件</span>
        <span class="empty-hint">点左边的文件，看它改了什么</span>
      </div>
    </div>

    <template v-else>
      <header class="head">
        <!-- 左边是"在看什么"，右边是"能对它做什么"：窄下来时右边整组换行，不会把路径挤碎 -->
        <div class="id">
          <code class="path" :title="preview.path">{{ preview.path }}</code>
          <n-tag
            size="small"
            :bordered="false"
            :type="preview.side === 'staged' ? 'success' : 'info'"
          >
            {{ SIDE_LABEL[preview.side] }}
          </n-tag>
          <span class="hint">{{ hint }}</span>
        </div>

        <div class="ops">
          <!-- 冲突文件优先给合并工具：比在编辑器里手工删冲突标记省事，也由 git 自己标已解决 -->
          <n-button
            v-if="conflict"
            size="small"
            quaternary
            :loading="merging"
            title="用 git mergetool 打开这个冲突文件（关闭合并工具后才返回）"
            @click="resolveWithMergetool"
          >
            合并工具
          </n-button>
          <n-button
            v-if="editorConfigured && preview.path"
            size="small"
            quaternary
            title="用外部编辑器打开工作区里的这个文件"
            @click="openInCurrentEditor"
          >
            在编辑器中打开
          </n-button>
          <n-button v-if="canPartial" size="small" quaternary @click="emit('togglePartial')">
            {{ partialOpen ? "收起分段" : "分段暂存" }}
          </n-button>
          <n-popconfirm
            v-if="!conflict && preview.side === 'worktree' && writes.canWrite"
            positive-text="丢弃"
            negative-text="算了"
            :positive-button-props="{ loading: discarding }"
            @positive-click="discardCurrent"
          >
            <template #trigger>
              <n-button size="small" quaternary :disabled="writes.busy || discarding" title="丢弃这个文件的工作区改动（保留已暂存内容）">
                丢弃改动
              </n-button>
            </template>
            <div class="pop-text">
              丢弃 <b>{{ preview.path }}</b> 的工作区改动？
              <div class="pop-hint">已暂存的内容会保留，丢弃的改动无法撤销。</div>
            </div>
          </n-popconfirm>
          <!-- 忽略空白改的是 git 的比较方式，对"整份正文"没有意义，所以那一档不摆它 -->
          <label v-if="preview.kind === 'diff'" class="ws">
            <n-switch
              size="small"
              :value="preview.ignoreWhiteSpace"
              @update:value="preview.setIgnoreWhiteSpace"
            />
            忽略空白
          </label>
          <!-- 收起整个底部面板：和 Esc、再点一次选中行是同一条退路，摆在面板标题上顺手 -->
          <n-button size="small" quaternary title="收起预览（Esc）" @click="emit('close')">✕</n-button>
        </div>
      </header>

      <div class="body">
        <!--
          取不到差异时只说原因，不把空的 diff 交给 DiffView：那一栏会把"没有逐行差异"
          画成结论，而这里的情况是"根本没法比"，两件事不一样。
        -->
        <div v-if="preview.blocked" class="notice">{{ preview.blocked }}</div>

        <!--
          未跟踪文件：没有可比的另一侧，所以给正文而不是差异。勾选暂存之后它会走回
          下面那条正常的差异预览，所以这里只说清"现在为什么不是差异"。
        -->
        <template v-else-if="preview.kind === 'content'">
          <div v-if="preview.loading" class="waiting">
            <n-spin size="small" />
            <span>正在读这个文件的正文…</span>
          </div>
          <n-alert
            v-else-if="preview.error"
            type="error"
            :title="preview.error.message"
            class="block"
          >
            <div>错误码：{{ preview.error.code }}</div>
            <pre v-if="preview.error.detail" class="raw-output">{{ preview.error.detail }}</pre>
            <n-button size="small" @click="preview.reopen">重试</n-button>
          </n-alert>
          <template v-else-if="contentView">
            <div class="notice">
              {{
                contentView.lfs
                  ? "未跟踪文件没有可比的另一侧；这个文件目前是一份 Git LFS 指针，真实内容还没有下载。"
                  : "未跟踪文件没有可比的另一侧，所以给的是正文。勾选暂存之后，这里会换成「新增这一份」的逐行差异。"
              }}
            </div>
            <div v-if="contentView.lfs" class="lfs-card">
              <div class="lfs-card-head">
                <span class="lfs-card-title">由 Git LFS 管理</span>
                <span class="muted">{{ formatBytes(contentView.lfs.size) }}</span>
              </div>
              <div class="lfs-field">
                <span class="lfs-k">对象</span>
                <code class="lfs-oid">sha256:{{ contentView.lfs.oid }}</code>
              </div>
              <div class="lfs-field">
                <span class="lfs-k">本地</span>
                <span class="lfs-v">
                  {{
                    contentView.lfs.downloaded
                      ? "对象已下载到 .git/lfs/objects，但工作区里这个文件目前还是指针文本"
                      : "对象尚未下载，本地还没有真实内容；拉取缺失对象后才会还原"
                  }}
                </span>
              </div>
            </div>
            <div v-if="contentView.notice" class="notice">{{ contentView.notice }}</div>
            <pre v-if="contentView.hasText" class="content">{{ contentView.text }}</pre>
          </template>
        </template>

        <diff-view
          v-else
          :diff="preview.diff"
          :loading="preview.loading"
          :error="preview.error"
          @retry="preview.reopen"
        />
      </div>
    </template>
  </div>
</template>

<style scoped>
.preview {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
}

.placeholder {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: 1;
}

/*
 * 空态只给两行字。
 *
 * 这一栏空着时本来就没别的可做，一个大号空图标既不提供信息，又会在三栏同时
 * 空着时和左右两个空图标凑成三份一样的"空盒子"——比"没有内容"本身更抢眼。
 */
.empty-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 3px;
  text-align: center;
}

.empty-title {
  font-size: 13px;
  color: var(--text-2);
}

.empty-hint {
  font-size: 12px;
  color: var(--text-3);
}

.head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 4px 8px;
  padding: 6px 8px;
  border-bottom: 1px solid var(--border);
  font-size: 12px;
}

.id {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 1;
  min-width: 0;
}

.ops {
  display: flex;
  align-items: center;
  gap: 10px;
  flex: none;
}

.path {
  flex: 0 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.hint {
  flex: 1;
  min-width: 90px;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ws {
  flex: none;
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--text-2);
  cursor: pointer;
}

/* 正文自己滚：这一栏的高度跟着窗口走，不能让整页因此长出滚动条 */
.body {
  flex: 1;
  min-height: 0;
  overflow: auto;
}

.notice {
  padding: 12px 16px;
  font-size: 12px;
  line-height: 1.7;
  color: var(--text-2);
}

.block {
  margin: 8px;
}

.waiting {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 16px;
  font-size: 12px;
  color: var(--text-2);
}

/* 正文与 diff 用同一套等宽字体与行高：两者在同一个位置切换，字形跳一下很显眼 */
.content {
  margin: 0;
  padding: 4px 16px 12px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 18px;
  white-space: pre-wrap;
  word-break: break-all;
}

.raw-output {
  margin: 8px 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}

/* LFS 指针占位卡：与文件页的 LFS 卡同一套观感 */
.lfs-card {
  margin: 8px 16px;
  padding: 12px 14px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--surface-sunken);
  display: flex;
  flex-direction: column;
  gap: 8px;
  font-size: 12px;
  line-height: 1.6;
}

.lfs-card-head {
  display: flex;
  align-items: baseline;
  gap: 10px;
}

.lfs-card-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-1);
}

.lfs-field {
  display: flex;
  gap: 10px;
  align-items: baseline;
}

.lfs-k {
  flex: none;
  width: 32px;
  color: var(--text-3);
}

.lfs-v {
  min-width: 0;
  color: var(--text-1);
}

.lfs-oid {
  min-width: 0;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-1);
  word-break: break-all;
  user-select: text;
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
</style>
