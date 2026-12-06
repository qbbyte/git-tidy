<script setup lang="ts">
/**
 * 提交历史分支图面板（连续 SVG 渲染）。
 *
 * 把整个可见区域当作一张连续的 SVG 来画：分支线条跨行平滑过渡，
 * 贝塞尔曲线在分叉/合入处自然弯转，一条分支全程同色。
 *
 * 大仓库虚拟化：当 scrollTop / viewportHeight 给出时，只产出可见窗口（含上下缓冲）
 * 的 path/dot。SVG 总高仍按提交数 * ROW_H 撑住滚动条，所以滚动条不变、
 * 列表对齐不变；只是画不出屏幕外那几千个节点。未给这两个 prop 时退回全量渲染。
 *
 * 图行不在这里铺成数组：`rowFor` 按窗口内的下标现查 store 里的 Map（sha → 行），
 * 翻页新增一批行时不必把几千条已加载提交重组成一份大数组；unpushed / merge 也
 * 直接读 Commit 上现成的布尔位，不再额外构建两个全量 Set。
 */
import { computed } from "vue";
import type { Commit, GraphRow } from "@/api/commit";
import { COMMIT_ROW_HEIGHT } from "@/styles/tokens";

const props = defineProps<{
  /** 提交列表（与右列同一份）。图的第 i 行画的就是它第 i 条 */
  commits: Commit[];
  /** sha → 图行。图那一层 IPC 比列表多读一些，某几条可能还没到——查不到就先空着 */
  rowFor: (sha: string) => GraphRow | undefined;
  lanes: number;
  selectedSha?: string | null;
  /** 滚动容器的当前 scrollTop（像素）。null = 不做窗口裁剪，全量渲染。 */
  scrollTop?: number | null;
  /**
   * 图的 y=0 相对滚动容器顶端往下偏了多少像素。列表上方压着 sticky 列头
   * （还有「传出的更改」分节标题），图列垫同样高才不会与行错开——实测过：
   * 不垫的话第 0 行的点会画在行上方 29px（有分节标题时 66px）。
   * null = 从容器顶端开始。
   */
  offsetTop?: number | null;
  /** 滚动容器的可视高度（像素）。null = 不做窗口裁剪。 */
  viewportHeight?: number | null;
  /**
   * 行内展开时插在**某一行下面**的额外高度。
   *
   * 列表那边把展开面板当普通块级元素插在行之间，于是那一行之后的所有行都整体下移；
   * 图这边是绝对坐标（`index * ROW_H`），不补这个缺口就会与列表错位一整块。
   * 只支持一处：一次只展开一行（见 `useInlineDetail`）。
   */
  extra?: { index: number; height: number } | null;
}>();

const ROW_H = COMMIT_ROW_HEIGHT;

/**
 * 第 i 行顶部相对图形起点的 y。
 *
 * 展开面板插在 `extra.index` 这一行的下面，所以只有**它之后**的行才被顶下去；
 * 这一行自己仍在原位，只是它的出边要拉长到面板底部，线才不会断。
 */
function rowTop(i: number): number {
  const extra = props.extra;
  const shift = extra && i > extra.index ? extra.height : 0;
  return i * ROW_H + shift;
}

/** 这一行的底边：展开行要把面板那一段也算进来，竖线才能穿过空白连到下一行 */
function rowBottom(i: number): number {
  const extra = props.extra;
  const gap = extra && i === extra.index ? extra.height : 0;
  return rowTop(i) + ROW_H + gap;
}

/** y 坐标落在第几行（会被展开面板撑开的那一段按"下一行"算） */
function indexAt(y: number): number {
  const extra = props.extra;
  if (!extra) return Math.floor(y / ROW_H);
  const panelTop = (extra.index + 1) * ROW_H;
  if (y < panelTop) return Math.floor(y / ROW_H);
  if (y < panelTop + extra.height) return extra.index + 1;
  return extra.index + 1 + Math.floor((y - panelTop - extra.height) / ROW_H);
}
/**
 * 一列泳道的宽。22 是量出来的折中：曲线横向要挪一列（22px）才有足够的斜率，
 * 14 时近似的 S 形在 36px 行高里几乎就是一根竖线，分叉看不出"往右拐"；
 * 再宽（IDEA 约 28）则图列吃掉正文宽度，而这里没有独立的引用列可让。
 */
const LANE_W = 22;
const DOT_R = 5;
const MERGE_R = 5;
const STROKE_W = 2.5;
const PAD_LEFT = 8;
/** 可见窗口上下各多画的缓冲行数：曲线进出窗口边缘需要延伸，否则边缘行会断头 */
const BUFFER_ROWS = 4;

/** 未推送提交的线条色——从 CSS 变量取，与全局主题一致 */
const OUTGOING_COLOR = "var(--outgoing)";

/**
 * 泳道色不写死在组件里，取 `tokens.ts` 的 `--branch-1..8`：
 * 亮色 / 暗色 / 羊皮纸三档各自一套，切主题时线色跟着变。
 * 号段仍由 Rust 的 `plan` 单调分配，这里只负责取模映射到八支。
 */
function branchColor(c: number) {
  return `var(--branch-${(c % 8) + 1})`;
}

/** 未推送的行整行用 outgoing 色；其余按分支色号取 */
function strokeColor(c: number, unpushed: boolean | undefined) {
  return unpushed ? OUTGOING_COLOR : branchColor(c);
}

/** 节点颜色同理 */
function dotColor(c: number, unpushed: boolean | undefined) {
  return unpushed ? OUTGOING_COLOR : branchColor(c);
}

const graphWidth = computed(() =>
  Math.max(props.lanes, 1) * LANE_W + PAD_LEFT * 2,
);

/**
 * 可见行索引窗口 [start, end)。scrollTop/viewportHeight 给出时按滚动位置算，
 * 否则 [0, commits.length) 全量。所有行坐标都是 `rowIndex * ROW_H` 的绝对定位，
 * 所以窗口裁剪只是限定要产出的那一段索引范围，不动坐标计算本身——这正是
 * 单滚动容器架构的好处：列表和分支图共享一个 scrollTop，天然对齐。
 */
const visibleRange = computed<{ start: number; end: number }>(() => {
  const total = props.commits.length;
  const top = props.scrollTop;
  const vp = props.viewportHeight;
  if (top == null || vp == null || top < 0 || vp <= 0) {
    return { start: 0, end: total };
  }
  // scrollTop 是滚动容器的，而图的 y=0 在容器顶端往下 offsetTop 处（列头那么高），
  // 必须先减掉这一段再除行高：不减的话窗口整体偏掉约一行，图元也会比列表行高一截。
  const from = top - (props.offsetTop ?? 0);
  // 缓冲行吸收曲线进出窗口边缘的延伸段，否则滚动到边缘的行会出现半截断线。
  // 行号不能直接 floor(y / ROW_H)：展开面板把中间那一段顶开了，要走 indexAt 反查。
  const start = Math.max(0, indexAt(from) - BUFFER_ROWS);
  const lastVisible = indexAt(from + vp);
  const end = Math.min(total, lastVisible + 1 + BUFFER_ROWS);
  return { start, end };
});

/** 窗口内某一条的图行。提交在而图行没到（那一页的图 IPC 还在飞）就返回 undefined */
function rowAt(index: number): GraphRow | undefined {
  const commit = props.commits[index];
  return commit === undefined ? undefined : props.rowFor(commit.id);
}

function centerX(lane: number) {
  return lane * LANE_W + LANE_W / 2 + PAD_LEFT;
}

/**
 * 分叉 / 合入的过渡曲线。
 *
 * 控制点取 dy 的 0.35 而不是 0.5（对称 S 形）：0.5 会让曲线在两端各有一小段
 * 贴住竖直方向，36px 行高下看起来"先墩一下再拐"，0.35 更接近斜切，走向更利落。
 */
function bezier(fx: number, fy: number, tx: number, ty: number) {
  const dy = ty - fy;
  return `M ${fx} ${fy} C ${fx} ${fy + dy * 0.35}, ${tx} ${ty - dy * 0.35}, ${tx} ${ty}`;
}

interface RenderPath { d: string; color: string; key: string }

const renderPaths = computed<RenderPath[]>(() => {
  const result: RenderPath[] = [];
  const { start, end } = visibleRange.value;
  for (let ri = start; ri < end; ri++) {
    const commit = props.commits[ri];
    const row = rowAt(ri);
    if (commit === undefined || row === undefined) continue;
    const yT = rowTop(ri);
    const yM = yT + ROW_H / 2;
    const yB = rowBottom(ri);

    if (row.incoming && !row.segments.some((s) => s.to === row.lane)) {
      const x = centerX(row.lane);
      result.push({ d: `M ${x} ${yT} L ${x} ${yM}`, color: strokeColor(row.color, commit.unpushed), key: `${row.sha}-stub` });
    }

    for (const seg of row.segments) {
      const fx = centerX(seg.from);
      const tx = centerX(seg.to);
      const col = strokeColor(seg.color, commit.unpushed);
      if (seg.dangling) {
        const endY = yB - ROW_H * 0.18;
        const gap = ROW_H * 0.18;
        result.push({
          d: `M ${fx} ${yM} C ${fx} ${yM + gap}, ${tx} ${endY - gap * 0.75}, ${tx} ${endY}`,
          color: col, key: `${row.sha}-d-${seg.from}-${seg.to}`,
        });
        // 截断端帽：小横杠表示"到此为止"（2.5px 线宽下 ±3 在 1.25 缩放下几乎不可见）
        result.push({
          d: `M ${tx - 4} ${endY} L ${tx + 4} ${endY}`,
          color: col, key: `${row.sha}-dc-${seg.from}-${seg.to}`,
        });
        continue;
      }
      if (seg.from === seg.to) {
        result.push({ d: `M ${fx} ${yT} L ${fx} ${yB}`, color: col, key: `${row.sha}-v-${seg.from}` });
      } else if (seg.from === row.lane) {
        result.push({ d: bezier(fx, yM, tx, yB), color: col, key: `${row.sha}-f-${seg.from}-${seg.to}` });
      } else if (seg.to === row.lane) {
        result.push({ d: bezier(fx, yT, tx, yM), color: col, key: `${row.sha}-m-${seg.from}-${seg.to}` });
      } else {
        result.push({ d: bezier(fx, yT, tx, yB), color: col, key: `${row.sha}-p-${seg.from}-${seg.to}` });
      }
    }
  }
  return result;
});

interface RenderDot { cx: number; cy: number; r: number; color: string; key: string; selected: boolean; isMerge: boolean }

const renderDots = computed<RenderDot[]>(() => {
  const result: RenderDot[] = [];
  const { start, end } = visibleRange.value;
  for (let ri = start; ri < end; ri++) {
    const commit = props.commits[ri];
    const row = rowAt(ri);
    if (commit === undefined || row === undefined) continue;
    result.push({
      cx: centerX(row.lane),
      cy: rowTop(ri) + ROW_H / 2,
      r: commit.merge ? MERGE_R : DOT_R,
      color: dotColor(row.color, commit.unpushed),
      key: `${row.sha}-dot`,
      selected: row.sha === props.selectedSha,
      isMerge: commit.merge,
    });
  }
  return result;
});

/**
 * 选中的那个点（至多一个）。光环单独画一支而不是在 `v-for` 里加 `v-if`：
 * 一个圆决定要不要画，不值得给窗口里每一行都多渲染一个节点。
 */
const selectedDot = computed(() => renderDots.value.find((d) => d.selected));

const svgHeight = computed(
  () => props.commits.length * ROW_H + (props.extra?.height ?? 0),
);
defineExpose({ graphWidth });
</script>

<template>
  <svg
    class="branch-graph"
    :width="graphWidth"
    :height="svgHeight"
    xmlns="http://www.w3.org/2000/svg"
    aria-hidden="true"
  >
    <path
      v-for="p in renderPaths"
      :key="p.key"
      :d="p.d"
      :stroke="p.color"
      :stroke-width="STROKE_W"
      fill="none"
      stroke-linecap="round"
    />
    <!-- 选中态的光环：不再用白描边（浅色主题白点白边等于没有选中），
         改用一支与点同色的半透明外环，三档主题下都成立 -->
    <circle
      v-if="selectedDot"
      :cx="selectedDot.cx"
      :cy="selectedDot.cy"
      :r="selectedDot.r + 4.5"
      fill="none"
      :stroke="selectedDot.color"
      :stroke-width="2"
      opacity="0.35"
    />
    <circle
      v-for="dot in renderDots"
      :key="dot.key"
      :cx="dot.cx"
      :cy="dot.cy"
      :r="dot.r"
      :fill="dot.isMerge ? 'var(--surface-app)' : dot.color"
      :stroke="dot.isMerge ? dot.color : 'none'"
      :stroke-width="dot.isMerge ? 2 : 0"
    />
  </svg>
</template>

<style scoped>
.branch-graph { display: block; flex: none; }
</style>
