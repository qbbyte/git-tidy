<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue";
import { NButton, NIcon, NSwitch } from "naive-ui";
import CloseIcon from "@vicons/tabler/es/X";
import { gitCallLog, gitCallLogClear, type GitCall } from "@/api/diag";
import { useReposStore } from "@/stores/repos";
import { useVirtualList } from "@/composables/useVirtualList";

/**
 * 底部 Git 命令日志（诊断用）。
 *
 * 不做成页签：它要在操作过程中被看着，独立成页就得离开当前界面。
 * 数据只存在 Rust 进程的内存里，关掉应用即消失，所以每次打开都从头拉一批。
 */
const emit = defineEmits<{ (e: "close"): void }>();

const repos = useReposStore();

/** 行高写死，与样式里的 `.row` 高度对齐（窗口化按它算） */
const ROW_HEIGHT = 24;
const KEEP = 2000;
/** 拉取间隔：600ms 已经算"实时"，又不至于每帧一次 IPC */
const POLL_MS = 600;

const entries = shallowRef<GitCall[]>([]);
const onlyCurrent = ref(true);
const follow = ref(true);
const paused = ref(false);
const selectedId = ref<number | null>(null);
const scroller = ref<HTMLElement | null>(null);
const stderrBox = ref<HTMLElement | null>(null);

const currentPath = computed(() => repos.current?.path ?? null);

function normalizePath(path: string) {
  return path.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

/**
 * 当前仓库过滤：命令的 cwd 是仓库根或其子目录，所以按前缀比。
 * 没开仓库时退回全量，否则空白首页里什么都看不到。
 */
const visible = computed(() => {
  const root = currentPath.value ? normalizePath(currentPath.value) : null;
  if (!onlyCurrent.value || root === null) return entries.value;
  return entries.value.filter((entry) => {
    if (entry.cwd === null) return false;
    const cwd = normalizePath(entry.cwd);
    return cwd === root || cwd.startsWith(`${root}/`);
  });
});

const list = useVirtualList(scroller, () => visible.value.length, ROW_HEIGHT);
const rows = computed(() => visible.value.slice(list.start.value, list.end.value));
const selected = computed(
  () => visible.value.find((entry) => entry.id === selectedId.value) ?? null,
);

let lastId = 0;
let pulling = false;
let timer: ReturnType<typeof setInterval> | null = null;

async function pull(initial = false) {
  // 上一批还没回来就跳过这一拍：并发两批会拿到同一段记录，列表里出现重复 id
  if (pulling || (paused.value && !initial)) return;
  pulling = true;
  try {
    const batch = await gitCallLog(initial ? 0 : lastId, initial ? KEEP : 300);
    if (!batch.length) return;
    // 游标只越过跑完的那些（见 api/diag.ts 的说明）：进行中的行 id 不再变，越过它就再也拿不到收尾那一版
    for (const item of batch) {
      if (!item.running && item.id > lastId) lastId = item.id;
    }
    const keepFollowing = follow.value;
    entries.value = merge(entries.value, batch);
    if (keepFollowing) await scrollToEnd();
  } catch {
    // 日志读不到不该打扰用户：它只是诊断材料
  } finally {
    pulling = false;
  }
}

/**
 * 同 id 就是同一条命令：进行中那一版会被它跑完后的那一版就地顶掉，而不是多出一行。
 *
 * 两侧都是 id 升序，所以"这批全是新行"看一眼两端就能判定（绝大多数批次），那时直接追加；
 * 只有在途的行会重复出现，那种批次才走一次 Map 去重。
 */
function merge(current: GitCall[], batch: GitCall[]): GitCall[] {
  const newest = current.length ? current[current.length - 1].id : 0;
  // 批次里最小的那个 id 都比屏幕上最新的行了，才敢说"这一批全是新行"
  let oldest = batch[0].id;
  for (const item of batch) if (item.id < oldest) oldest = item.id;
  if (oldest > newest) return [...current, ...batch].slice(-KEEP);
  const byId = new Map(current.map((item) => [item.id, item] as const));
  for (const item of batch) byId.set(item.id, item);
  return [...byId.values()].sort((a, b) => a.id - b.id).slice(-KEEP);
}

async function scrollToEnd() {
  await nextTick();
  const el = scroller.value;
  if (!el) return;
  el.scrollTop = el.scrollHeight;
  list.onScroll();
}

function onScroll() {
  const el = scroller.value;
  list.onScroll();
  if (!el) return;
  // 用户主动往上翻就停跟随；滚回底部自动接上
  follow.value = el.scrollHeight - el.scrollTop - el.clientHeight < ROW_HEIGHT;
}

function toggleRow(entry: GitCall) {
  selectedId.value = selectedId.value === entry.id ? null : entry.id;
}

async function clear() {
  try {
    await gitCallLogClear();
  } catch {
    return;
  }
  entries.value = [];
  lastId = 0;
  selectedId.value = null;
}

function clock(ms: number) {
  const date = new Date(ms);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

watch(onlyCurrent, () => {
  selectedId.value = null;
});

watch(follow, (on) => {
  if (on) void scrollToEnd();
});

// 右侧输出跟着在跑的那条往下走：一次 clone 有几百行，停在开头等于没给实时。
// 判据只用 running 时的文本长度——跑完的那条不再动视口，用户要往上翻自己翻。
watch(
  () => (selected.value?.running ? selected.value.stderr.length : 0),
  () => {
    const box = stderrBox.value;
    if (box) box.scrollTop = box.scrollHeight;
  },
);

/** 屏幕上还在跑的命令数。按 `visible` 数而不是全量：那一列此刻就在看着 */
const runningCount = computed(() => {
  let n = 0;
  for (const item of visible.value) if (item.running) n += 1;
  return n;
});

onMounted(async () => {
  await pull(true);
  // 抽屉多半是被一次失败顶开的（App 里 watch 了 writes.error），那种情形最新一条是跑完的失败行；
  // 但也可能是用户自己按 Ctrl+` 拉开的，那时最新一条正卡在半路——两种都直接摊开，
  // 右侧就是它的命令与输出（在跑的那条还能看着它长出来），省掉"再点一下那一行"
  const last = visible.value[visible.value.length - 1];
  if (last && (last.running || !last.success)) selectedId.value = last.id;
  timer = setInterval(() => {
    void pull();
  }, POLL_MS);
});

onBeforeUnmount(() => {
  if (timer !== null) clearInterval(timer);
});
</script>

<template>
  <section class="git-log">
    <header class="head">
      <span class="title">Git 命令日志</span>
      <span class="count">{{ visible.length }} / {{ entries.length }} 条</span>
      <!-- 在跑的命令数：这一列现在会在开跑那一刻就出现，不点进去也得知道有没有正在跑的 -->
      <span v-if="runningCount" class="live">{{ runningCount }} 条在跑</span>
      <span class="spacer" />
      <label class="toggle" title="只显示工作目录落在当前仓库里的调用">
        <n-switch v-model:value="onlyCurrent" size="small" />
        <span>只看当前仓库</span>
      </label>
      <label class="toggle" title="滚到最底部时自动跟随新记录">
        <n-switch v-model:value="follow" size="small" />
        <span>跟随最新</span>
      </label>
      <label class="toggle" title="暂停后不再拉取，恢复时从暂停处接着拉">
        <n-switch v-model:value="paused" size="small" />
        <span>暂停</span>
      </label>
      <n-button size="tiny" quaternary @click="clear">清空</n-button>
      <button class="close" title="收起（Ctrl+`）" aria-label="收起日志" @click="emit('close')">
        <n-icon :component="CloseIcon" size="14" />
      </button>
    </header>

    <div class="rows">
      <div ref="scroller" class="scroller" @scroll.passive="onScroll">
        <div :style="{ height: `${list.padTop.value}px` }" />
        <div
          v-for="row in rows"
          :key="row.id"
          class="row"
          :class="{
            selected: row.id === selectedId,
            // 没跑完的不算失败：那一格现在还是占位值
            failed: !row.running && !row.success,
            running: row.running,
          }"
          @click="toggleRow(row)"
        >
          <span class="time">{{ clock(row.atMs) }}</span>
          <span class="dur">{{ row.running ? "进行中" : `${row.durationMs}ms` }}</span>
          <span class="code">{{ row.running ? "▸" : (row.code ?? "—") }}</span>
          <span class="args" :title="row.cwd ? `@ ${row.cwd}` : undefined">{{ row.args }}</span>
        </div>
        <div :style="{ height: `${list.padBottom.value}px` }" />
        <div v-if="!visible.length" class="empty">
          {{ paused ? "已暂停" : "还没有 git 调用" }}
        </div>
      </div>

      <aside class="detail">
        <template v-if="selected">
          <div class="detail-head">
            <code class="cmd">git {{ selected.args }}</code>
            <span v-if="selected.running" class="live">进行中</span>
            <span class="cwd" :title="selected.cwd ?? undefined">
              {{ selected.cwd ?? "（无工作目录）" }}
            </span>
          </div>
          <pre v-if="selected.stderr" ref="stderrBox" class="stderr">{{ selected.stderr }}</pre>
          <div v-else class="stderr-empty">
            {{ selected.running ? "（还没有输出，正在等）" : "（这条命令没有输出）" }}
          </div>
        </template>
        <div v-else class="detail-empty">点一行看完整命令与输出</div>
      </aside>
    </div>
  </section>
</template>

<style scoped>
.git-log {
  flex: none;
  display: flex;
  flex-direction: column;
  height: 260px;
  border-top: 1px solid var(--border);
  background: var(--surface);
}

.head {
  display: flex;
  align-items: center;
  gap: 10px;
  flex: none;
  height: 32px;
  padding: 0 12px;
  border-bottom: 1px solid var(--border);
  font-size: 12px;
}

.title {
  font-weight: 600;
  color: var(--text-1);
}

.count {
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
}

/* 头部那枚是灰字计数，详情标题里那枚要像个状态标 */
.head .live {
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
}

.detail-head .live {
  flex: none;
  padding: 1px 6px;
  border: 1px solid var(--border);
  border-radius: 4px;
  color: var(--text-2);
  font-size: 11px;
}

.spacer {
  flex: 1;
}

.toggle {
  display: flex;
  align-items: center;
  gap: 5px;
  color: var(--text-2);
  cursor: pointer;
  white-space: nowrap;
}

.close {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  border: 0;
  border-radius: 6px;
  background: none;
  color: var(--text-2);
  cursor: pointer;
}

.close:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

.rows {
  flex: 1;
  min-height: 0;
  display: flex;
}

.scroller {
  flex: 1;
  min-width: 0;
  overflow: auto;
  font-family: var(--font-mono);
  font-size: 12px;
}

/* 行高必须与脚本里的 ROW_HEIGHT 一致：窗口化按 24 一行算 */
.row {
  display: flex;
  align-items: center;
  gap: 10px;
  height: 24px;
  padding: 0 12px;
  box-sizing: border-box;
  cursor: pointer;
  color: var(--text-1);
}

.row:hover {
  background: var(--surface-hover);
}

.row.selected {
  background: var(--surface-sunken);
}

.row.failed {
  color: var(--error-text);
}

.time {
  flex: none;
  width: 62px;
  color: var(--text-3);
}

.dur {
  flex: none;
  width: 58px;
  text-align: right;
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
}

.code {
  flex: none;
  width: 26px;
  text-align: right;
  color: var(--text-2);
  font-variant-numeric: tabular-nums;
}

.row:not(.failed) .code {
  color: var(--ok-text);
}

/* 还没跑完的行不给绿也不给红：那一格还是占位值，等收尾那一版覆盖上来才有颜色 */
.row.running,
.row.running .code {
  color: var(--text-3);
}

.args {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.empty {
  padding: 16px 12px;
  color: var(--text-3);
}

/* 选中行的详情：命令全文 + stderr。高度固定，列表自己滚 */
.detail {
  flex: none;
  width: 42%;
  min-width: 260px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 12px;
  border-left: 1px solid var(--border);
  overflow: hidden;
}

.detail-head {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
  font-size: 12px;
}

.cmd {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  color: var(--text-1);
}

.cwd {
  flex: none;
  max-width: 45%;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  color: var(--text-3);
}

.stderr {
  flex: 1;
  min-height: 0;
  margin: 0;
  padding: 6px 8px;
  overflow: auto;
  border-radius: 6px;
  background: var(--surface-sunken);
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-all;
  color: var(--text-2);
}

.stderr-empty {
  color: var(--text-3);
  font-size: 12px;
}

.detail-empty {
  margin: auto;
  color: var(--text-3);
  font-size: 12px;
}
</style>
