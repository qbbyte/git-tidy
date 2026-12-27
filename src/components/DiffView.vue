<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { NAlert, NButton, NEmpty, NRadioButton, NRadioGroup, NSpin } from "naive-ui";
import { formatBytes, formatDelta } from "@/format";
import { GitTidyError } from "@/api/client";
import { LANG_LABEL, detectLang, highlightCached, type Token } from "@/lib/highlight";
import type { Diff, Hunk, Line, LineKind, Blob as ImageBlob } from "@/api/detail";
import { useDynamicVirtualList } from "@/composables/useDynamicVirtualList";

/**
 * 单个文件的差异。四种降级都在这里分派，Rust 侧已经把"该画哪一种"判完了
 * （`Render`），这里不再按长度自己猜——两处各判一套，早晚会对不上。
 */
const props = defineProps<{
  diff: Diff | null;
  loading: boolean;
  error: GitTidyError | null;
}>();

const emit = defineEmits<{ retry: [] }>();

interface Piece {
  text: string;
  /** true 才上底色：改过的那一小段，前后没动的内容是灰的 */
  changed: boolean;
}

interface HunkRow {
  type: "hunk";
  key: string;
  oldRange: string;
  newRange: string;
  header: string;
}

interface LineRow {
  type: "line";
  key: string;
  kind: LineKind;
  oldNo: number | null;
  newNo: number | null;
  pieces: Piece[];
}

/**
 * 并排模式里的一格：只留这一侧自己的行号和片段。
 *
 * 对侧那一格不在这个对象里，由 `PairRow` 的另一半给——一格里塞两侧的行号，
 * 读的时候还得靠字段名判断是哪一侧，等于把并排又拆回去了。
 */
interface Cell {
  no: number | null;
  kind: LineKind;
  pieces: Piece[];
}

interface PairRow {
  type: "pair";
  key: string;
  /** 这一侧没有对应行就是 null（新增只有右、删除只有左），模板画成空格 */
  left: Cell | null;
  right: Cell | null;
}

type Row = HunkRow | LineRow | PairRow;

/** 模板读的那一版片段：多带一份预计算好的高亮 token */
interface RenderPiece extends Piece {
  /** null = 这一档不上高亮（开关关了，或这门语言没有规则），模板直接吐原文 */
  tokens: Token[] | null;
}

interface RenderCell {
  no: number | null;
  kind: LineKind;
  pieces: RenderPiece[];
}

type RenderRow =
  | HunkRow
  | (Omit<LineRow, "pieces"> & { pieces: RenderPiece[] })
  | (Omit<PairRow, "left" | "right"> & { left: RenderCell | null; right: RenderCell | null });

/**
 * 正文怎么摆：单栏统一（左旧右新两个行号）还是两侧并排。
 *
 * 默认单栏：底部面板是可以拖高的，压到半屏时并排每栏只剩两百来像素，
 * 折行折得比改动本身还长。并排是"想看得更清楚"时的选择，不是默认姿势。
 */
type ViewMode = "unified" | "split";
const viewMode = ref<ViewMode>("unified");

const rows = computed<Row[]>(() => {
  const diff = props.diff;
  if (diff === null || diff.render !== "text") return [];
  const out: Row[] = [];
  diff.hunks.forEach((hunk, index) => {
    if (viewMode.value === "split") collectSplit(out, hunk, index);
    else collect(out, hunk, index);
  });
  return out;
});

/**
 * 一段 hunk 里的行。连续的"删若干 + 增若干"按位置配对，配对成功的两侧各取词级公共
 * 前后缀，只给中间那段上底色；配不上的（数量不等）整行高亮。
 *
 * 这是在前端就地算的，不再起第二个 git 进程要 `--word-diff`：那条路的代价是每次点开
 * 多一个进程，而词级高亮只是"看得更顺眼"，不值这个钱。
 */
function collect(out: Row[], hunk: Hunk, hunkIndex: number) {
  out.push({
    type: "hunk",
    key: `h${hunkIndex}`,
    oldRange: range(hunk.oldStart, hunk.oldCount),
    newRange: range(hunk.newStart, hunk.newCount),
    header: hunk.header,
  });

  const lines = hunk.lines;
  let i = 0;
  while (i < lines.length) {
    if (lines[i].kind !== "delete") {
      out.push(whole(lines[i], `${hunkIndex}-${i}`));
      i += 1;
      continue;
    }
    const dels = takeRun(lines, i, "delete");
    const adds = takeRun(lines, dels.next, "add");
    const deleted = dels.picked.filter((line) => line.kind === "delete");
    const added = adds.picked.filter((line) => line.kind === "add");
    // 数量不等就不配：把第 3 行删除和第 1 行新增涂成同一处改动是编故事
    const paired = deleted.length === added.length && deleted.length > 0;

    let d = 0;
    dels.picked.forEach((line, offset) => {
      const key = `${hunkIndex}-${dels.start + offset}`;
      if (line.kind !== "delete") {
        out.push(whole(line, key));
        return;
      }
      out.push(pieces(line, paired ? added[d] : null, key));
      d += 1;
    });
    let a = 0;
    adds.picked.forEach((line, offset) => {
      const key = `${hunkIndex}-${adds.start + offset}`;
      if (line.kind !== "add") {
        out.push(whole(line, key));
        return;
      }
      out.push(pieces(line, paired ? deleted[a] : null, key));
      a += 1;
    });
    i = adds.next;
  }
}

/**
 * 并排模式的行：把上面那一版统一行按位置摆成左右两栏。
 *
 * 为什么不另起一套配对：词级高亮（`collect` 里的 `trim`）已经算完了，并排只是把同一批行
 * 换个摆法——这里再算一次，两栏的底色早晚和单栏不一致。配对规则也跟着单栏走：
 * 删增数量相等才逐行对位，不等就整行标改，不硬凑成"这一行就是改自那一行"。
 */
function collectSplit(out: Row[], hunk: Hunk, hunkIndex: number) {
  // 单栏那一版只会产出 hunk 与 line；声明窄一点，后面读 `kind` 才不用二次判断
  const flat: (HunkRow | LineRow)[] = [];
  collect(flat, hunk, hunkIndex);

  let i = 0;
  while (i < flat.length) {
    const row = flat[i];
    if (row.type === "hunk") {
      out.push(row);
      i += 1;
      continue;
    }
    // 上下文行：两侧是同一行内容，各取自己那侧的行号
    if (row.kind === "context") {
      out.push({ type: "pair", key: row.key, left: cell(row, "old"), right: cell(row, "new") });
      i += 1;
      continue;
    }
    // `\ 文件末尾没有换行`：哪一侧都不属于，整行拉通，原位摆着
    if (row.kind === "meta") {
      out.push(row);
      i += 1;
      continue;
    }
    // 一段连续的增删：按位置对齐，多出来的一侧留空，不跟对面的行硬配
    const dels: LineRow[] = [];
    const adds: LineRow[] = [];
    while (i < flat.length) {
      const cur = flat[i];
      if (cur.type !== "line" || cur.kind === "context" || cur.kind === "meta") break;
      if (cur.kind === "delete") dels.push(cur);
      else adds.push(cur);
      i += 1;
    }
    const count = Math.max(dels.length, adds.length);
    for (let j = 0; j < count; j += 1) {
      const left: LineRow | undefined = dels[j];
      const right: LineRow | undefined = adds[j];
      out.push({
        type: "pair",
        key: (left ?? right)?.key ?? `${hunkIndex}-p${j}`,
        left: left === undefined ? null : cell(left, "old"),
        right: right === undefined ? null : cell(right, "new"),
      });
    }
  }
}

/** 取统一行里的一侧，让并排的模板只认行号和片段 */
function cell(row: LineRow, side: "old" | "new"): Cell {
  return {
    no: side === "old" ? row.oldNo : row.newNo,
    kind: row.kind,
    pieces: row.pieces,
  };
}

/** 取连续的同向行。`\` 那一句（没有末尾换行）挂在它前面那行后面，不打断这一段 */
function takeRun(lines: Line[], from: number, kind: LineKind) {
  const picked: Line[] = [];
  let i = from;
  while (i < lines.length) {
    const line = lines[i];
    if (line.kind === kind || (line.kind === "meta" && picked.length > 0)) {
      picked.push(line);
      i += 1;
      continue;
    }
    break;
  }
  return { picked, start: from, next: i };
}

function whole(line: Line, key: string): LineRow {
  return {
    type: "line",
    key,
    kind: line.kind,
    oldNo: line.oldNo,
    newNo: line.newNo,
    // 上下文和 `\` 都不上底色。删/增单独出现时整行就是改动本身
    pieces:
      line.kind === "context" || line.kind === "meta"
        ? [{ text: line.text, changed: false }]
        : [{ text: line.text, changed: true }],
  };
}

function pieces(line: Line, other: Line | null, key: string): LineRow {
  return {
    type: "line",
    key,
    kind: line.kind,
    oldNo: line.oldNo,
    newNo: line.newNo,
    pieces: other === null ? [{ text: line.text, changed: true }] : trim(line.text, other.text),
  };
}

/** 词级公共前后缀留给两侧各自涂灰，中间那截才是这次真的改了的 */
function trim(own: string, other: string): Piece[] {
  const a = tokenize(own);
  const b = tokenize(other);
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head += 1;
  let tail = 0;
  while (
    head + tail < a.length &&
    head + tail < b.length &&
    a[a.length - 1 - tail] === b[b.length - 1 - tail]
  ) {
    tail += 1;
  }

  const out: Piece[] = [];
  if (head > 0) out.push({ text: a.slice(0, head).join(""), changed: false });
  if (a.length - tail > head) {
    out.push({ text: a.slice(head, a.length - tail).join(""), changed: true });
  }
  if (tail > 0) out.push({ text: a.slice(a.length - tail).join(""), changed: false });
  return out;
}

/**
 * 按空白切词。**中文切不出来**：一段没有空格的话整段当一个词，那这行就整行高亮，
 * 和不做词级一样。真要做到字级得引分词器，为一个高亮颜色不值当。
 */
function tokenize(text: string): string[] {
  return text.split(/(\s+)/).filter((piece) => piece !== "");
}

function range(start: number, count: number): string {
  // 0 行是 git 表示"这一侧没有内容"的写法（新增/删除文件），不是从第 0 行开始
  return count === 0 ? `${start},0` : `${start}–${start + count - 1}`;
}

function dataUrl(blob: ImageBlob | null): string {
  return blob === null ? "" : `data:${blob.mime};base64,${blob.base64}`;
}

const render = computed(() => props.diff?.render ?? null);
const filePath = computed(() => props.diff?.path ?? "");
const lineCount = computed(() => props.diff?.lineCount ?? 0);
const byteCount = computed(() => props.diff?.byteCount ?? 0);
const added = computed(() => props.diff?.added ?? 0);
const deleted = computed(() => props.diff?.deleted ?? 0);
const oldSize = computed(() => props.diff?.oldSize ?? null);
const newSize = computed(() => props.diff?.newSize ?? null);
const oldImage = computed(() => props.diff?.images?.old ?? null);
const newImage = computed(() => props.diff?.images?.new ?? null);

/**
 * 图片怎么看。三种画法同一份字节（§7.5）：
 * - 并排：两侧各摆一栏，回答“各自长什么样”；
 * - 滑动：两张叠在一起、一条可拖的分割线，回答“同一位置差多少”——像素级对位靠的是
 *   两张图都按同一尺寸缩放，而不是靠用户对齐；
 * - 叠加：改动前打冷色、改动后打暖色叠在一起，差得多的地方颜色重。
 *
 * 叠加那一档是**像素差**：同一坐标两边颜色差得越多，就越亮。没有哪一边时退化成纯色底，
 * 因为“只有一张图”时叠出来没有意义。像素循环放在前端而不在 Rust 侧：那是一次
 * 几百 KB 位图的计算，留在渲染线程里比跨一次 IPC 传像素数组便宜。
 */
type ImageMode = "side" | "swipe" | "blend";

const imageMode = ref<ImageMode>("side");
const swipePercent = ref(50);

const IMAGE_MODES: { value: ImageMode; label: string; hint: string }[] = [
  { value: "side", label: "并排", hint: "两侧各看各的" },
  { value: "swipe", label: "滑动", hint: "拖动分割线对位同一处" },
  { value: "blend", label: "叠加", hint: "差异像素越亮，改得越多" },
];

/**
 * 叠加图（热力图），算好之后是一张 data URL。
 *
 * 为什么放前端：它是对一张几百 KB 位图的一次像素计算，而字节已经在前端的 base64 里，
 * 为此再跨一次 IPC 传像素数组比自己算还贵。
 *
 * 两侧尺寸不同就退化成 `null`（界面回到并排）：把不同尺寸的图硬拉到同一个网格上，
 * “差异”里就混进了缩放带来的差异，那不是这次提交改的。
 */
const blendedUrl = ref<string | null>(null);
const blendPending = ref(false);

async function computeBlend(oldSide: ImageBlob, newSide: ImageBlob) {
  blendPending.value = true;
  try {
    const [left, right] = await Promise.all([load(oldSide), load(newSide)]);
    if (left === null || right === null) return null;
    const width = Math.min(left.width, right.width);
    const height = Math.min(left.height, right.height);
    if (width === 0 || height === 0) return null;
    const leftPixels = pixelsOf(left, width, height);
    const rightPixels = pixelsOf(right, width, height);
    if (leftPixels === null || rightPixels === null) return null;

    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext("2d");
    if (ctx === null) return null;
    const out = ctx.createImageData(width, height);
    for (let index = 0; index < out.data.length; index += 4) {
      // 三个通道取最大差值当热度：只算亮度会把“亮度没变但颜色变了”判成没改
      const heat = Math.min(
        255,
        Math.max(
          Math.abs(leftPixels[index] - rightPixels[index]),
          Math.abs(leftPixels[index + 1] - rightPixels[index + 1]),
          Math.abs(leftPixels[index + 2] - rightPixels[index + 2]),
        ),
      );
      out.data[index] = heat;
      out.data[index + 1] = heat;
      out.data[index + 2] = heat;
      // 热度 0 也留一丝不透明：纯黑看着像“被改了”，其实那是没改的地方
      out.data[index + 3] = 255;
    }
    ctx.putImageData(out, 0, 0);
    return canvas.toDataURL("image/png");
  } catch {
    // 画布被环境限制（没开 GPU、无 2D 上下文）时不该把整个视图拖没，退回并排
    return null;
  } finally {
    blendPending.value = false;
  }
}

function load(blob: ImageBlob): Promise<HTMLImageElement | null> {
  return new Promise((resolve) => {
    const image = new Image();
    image.onload = () => resolve(image);
    // data URL 极少失败；真失败就退回并排，不弹错
    image.onerror = () => resolve(null);
    image.src = dataUrl(blob);
  });
}

function pixelsOf(
  image: HTMLImageElement,
  width: number,
  height: number,
): Uint8ClampedArray | null {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (ctx === null) return null;
  ctx.drawImage(image, 0, 0, width, height);
  return ctx.getImageData(0, 0, width, height).data;
}

// 叠加图（差异热力图）按需计算：只在用户切到「叠加」视图时才算，
// 否则大图在用户永不点「叠加」时也要白白算一遍（compare 大图 CPU 不便宜）。
// 切走时清空，下次再进叠加会重新算——代价是一次按需计算，换来不用的文件零开销。
watch(
  [oldImage, newImage, imageMode],
  async ([left, right, mode]) => {
    if (mode !== "blend" || left === null || right === null) {
      blendedUrl.value = null;
      return;
    }
    blendedUrl.value = await computeBlend(left, right);
  },
  { immediate: true },
);

/** 切到别的文件时滑块回到中间：留着上一个文件的位置会让人以为这里也是那么切 */
watch(
  () => props.diff?.path,
  () => {
    swipePercent.value = 50;
    // 正文的虚拟滚动也要回到顶：留着上一个文件滚到的位置会让人以为新文件也那么长
    resetScroll();
  },
);

/**
 * 上面这一串 `?? ` 兜底不是防御性编程，是为了模板里的类型：prop 是 `Diff | null`，
 * 而"这一段只在非 null 时才渲染"这件事模板条件表达不出来（vue-tsc 认不认得到那层
 * 嵌套全看代码生成怎么写）。宁可多写几行确定的，也不赌它。
 */
const stats = computed(() => {
  if (props.diff === null) return "";
  const sizes = formatDelta(oldSize.value, newSize.value);
  return sizes === "" ? "" : `｜${sizes}`;
});

/**
 * 语法高亮（需求 7.23）。
 *
 * 默认开着，也可以关：**高亮只是观感**，用户眼睛累或者觉得某语言认错了，
 * 关掉它不应该损失任何信息（`highlight` 保证拼回去就是原文）。
 * 开关跟着当前文件走——换文件就换回该文件语言认出来的那一档，不跨文件记忆。
 */
const highlightOn = ref(true);
const lang = computed(() => detectLang(filePath.value));
const langSupported = computed(() => lang.value !== "text" && lang.value !== "md");

// ---- Diff 正文变高虚拟化（D）----
// 滚动容器收进 .body 内部（.hl-bar 固定不滚），只裁正文行。
const scrollEl = ref<HTMLElement | null>(null);
const rowsCount = () => rows.value.length;
// hunk 比 line 高（上下 3px 内边距 + 上下边框），先给接近的估算，渲染后由 measureRow 量准
const rowEstimate = (i: number): number => (rows.value[i]?.type === "hunk" ? 24 : 18);
const { start, end, padTop, padBottom, onScroll, scrollToIndex, resetScroll, measureRow } =
  useDynamicVirtualList(scrollEl, rowsCount, rowEstimate);

/**
 * 模板真正读的那一版行：`rows` 的可见窗口切片，每个片段带上算好的高亮 token。
 *
 * 为什么 token 在这一层算而不是铺满全量行：diff 的闸门是 2000 行，而窗口里只有
 * 几十行——铺满的话换文件、切高亮开关都要对全部行跑一遍分词，虚拟化把 DOM 省下来
 * 的功夫又全花回正则上。只算窗口的，滚动时新进来的行按 `highlightCached` 的缓存
 * 增量补（滚回去的行直接命中），切开关也只重算看得见的那几十行。
 *
 * 为什么不在模板里写 `tokensOf(piece.text)`：模板里的函数调用**每次重渲染都重跑**，
 * 而同一格里 `v-if` 与 `v-for` 各调一次，等于两倍。放进 computed 之后只在窗口、diff、
 * 开关/语言变了才重算，其余重渲染只是读现成数组。词级配对（`rows` 里的 `trim`）
 * 保持独立一层，"切开关"不牵连它。
 */
const visibleRows = computed<RenderRow[]>(() => {
  const on = highlightOn.value && langSupported.value;
  const language = lang.value;
  const withTokens = (pieces: Piece[]): RenderPiece[] =>
    pieces.map((piece) => ({
      ...piece,
      tokens: on ? highlightCached(piece.text, language) : null,
    }));
  return rows.value.slice(start.value, end.value).map((row): RenderRow => {
    if (row.type === "hunk") return row;
    if (row.type === "pair") {
      return {
        ...row,
        left: row.left === null ? null : { ...row.left, pieces: withTokens(row.left.pieces) },
        right: row.right === null ? null : { ...row.right, pieces: withTokens(row.right.pieces) },
      };
    }
    return { ...row, pieces: withTokens(row.pieces) };
  });
});

/**
 * 差异导航：记的是 hunk 行在 `rows` 里的下标，不是第几处。
 *
 * 跳过去只能靠 `scrollToIndex`——窗口化之后目标行根本不在 DOM 里，
 * `scrollIntoView` 找不到它，会跳了个寂寞。
 */
const hunkRows = computed(() => {
  const out: number[] = [];
  rows.value.forEach((row, index) => {
    if (row.type === "hunk") out.push(index);
  });
  return out;
});

/** 上/下跳到第几处（-1 = 还没跳过）。到头绕回另一头，跟 IDEA 一样 */
const cursor = ref(-1);

function jump(step: 1 | -1) {
  const list = hunkRows.value;
  if (list.length === 0) return;
  const n = list.length;
  cursor.value =
    cursor.value < 0 || cursor.value >= n ? (step > 0 ? 0 : n - 1) : (cursor.value + step + n) % n;
  scrollToIndex(list[cursor.value]);
}

// 换文件、换摆法，hunk 的行下标全变了；接着上一次的编号走，会跳到不相干的地方
watch([() => props.diff?.path, viewMode], () => {
  cursor.value = -1;
});
</script>

<template>
  <div class="diff">
    <n-alert
      v-if="error"
      type="error"
      :title="error.message"
      class="block"
    >
      <div>错误码：{{ error.code }}</div>
      <pre v-if="error.detail" class="raw-output">{{ error.detail }}</pre>
      <n-button size="small" @click="emit('retry')">重试</n-button>
    </n-alert>

    <div v-else-if="loading" class="waiting">
      <n-spin size="small" />
      <span class="muted">正在取这个文件的差异…</span>
    </div>

    <template v-else-if="diff">
      <!--
        图片三种看法（§7.5）：并排 / 滑动对位 / 差异叠加。
        三种用同一份字节：Rust 侧一次 cat-file 取回两个 blob 内联成 data URL，
        这里不再取第二次。
      -->
      <div v-if="render === 'image'" class="image-pane">
        <div class="mode-bar">
          <n-radio-group v-model:value="imageMode" size="small">
            <n-radio-button
              v-for="mode in IMAGE_MODES"
              :key="mode.value"
              :value="mode.value"
              :title="mode.hint"
              >{{ mode.label }}</n-radio-button
            >
          </n-radio-group>
          <span class="muted">{{ IMAGE_MODES.find((m) => m.value === imageMode)?.hint }}</span>
          <span v-if="blendPending" class="muted">差异图计算中…</span>
          <!-- 叠加算不出来时（尺寸不同、画布不可用）明说，不让人以为“没差异” -->
          <span v-else-if="imageMode === 'blend' && blendedUrl === null" class="muted">
            两张图尺寸不同或无法比较，退回并排
          </span>
        </div>

        <div v-if="imageMode === 'side'" class="images">
          <figure class="image">
            <figcaption>改动前</figcaption>
            <img v-if="oldImage" :src="dataUrl(oldImage)" :alt="filePath" />
            <span v-else class="muted">这一侧没有文件</span>
            <div class="muted">{{ formatBytes(oldSize) }}</div>
          </figure>
          <figure class="image">
            <figcaption>改动后</figcaption>
            <img v-if="newImage" :src="dataUrl(newImage)" :alt="filePath" />
            <span v-else class="muted">这一侧没有文件</span>
            <div class="muted">{{ formatBytes(newSize) }}</div>
          </figure>
        </div>

        <!--
          滑动对比：两张图叠在同一格里，用 clip-path 裁出分割线左边的旧图。
          不用两个半透明层叠加：透明度会让颜色失真，而这里的用途就是比颜色。
        -->
        <div
          v-else-if="imageMode === 'swipe' && oldImage && newImage"
          class="swipe"
          :style="{ '--split': `${swipePercent}%` }"
        >
          <img :src="dataUrl(newImage)" :alt="`${filePath} 改动后`" />
          <img
            class="top"
            :src="dataUrl(oldImage)"
            :alt="`${filePath} 改动前`"
            :style="{ clipPath: `inset(0 ${100 - swipePercent}% 0 0)` }"
          />
          <div class="handle" :style="{ left: `${swipePercent}%` }"></div>
          <input
            v-model.number="swipePercent"
            type="range"
            min="0"
            max="100"
            class="slider"
            aria-label="对比分割线"
          />
          <span class="tag left">改动前</span>
          <span class="tag right">改动后</span>
        </div>

        <div v-else-if="imageMode === 'blend' && blendedUrl" class="blend">
          <img :src="blendedUrl" :alt="`${filePath} 差异热力图`" />
          <div class="muted">白 = 两个版本完全一致；越暗 = 改动越大。</div>
        </div>

        <div v-else class="images">
          <figure class="image">
            <figcaption>改动前</figcaption>
            <img v-if="oldImage" :src="dataUrl(oldImage)" :alt="filePath" />
            <span v-else class="muted">这一侧没有文件</span>
            <div class="muted">{{ formatBytes(oldSize) }}</div>
          </figure>
          <figure class="image">
            <figcaption>改动后</figcaption>
            <img v-if="newImage" :src="dataUrl(newImage)" :alt="filePath" />
            <span v-else class="muted">这一侧没有文件</span>
            <div class="muted">{{ formatBytes(newSize) }}</div>
          </figure>
        </div>
      </div>

      <div v-else-if="render === 'lfs'" class="lfs-pane">
        <div class="lfs-title">Git LFS 文件 · 指针内容不做逐行比对</div>
        <div class="lfs-sides">
          <div class="lfs-side">
            <span class="muted">改动前</span>
            <template v-if="diff.lfs?.old">
              <b>{{ formatBytes(diff.lfs.old.size) }}</b>
              <code>sha256:{{ diff.lfs.old.oid.slice(0, 12) }}…</code>
              <span class="muted">{{ diff.lfs.old.downloaded ? "本地对象已下载" : "本地对象未下载" }}</span>
            </template>
            <span v-else class="muted">这一侧没有文件</span>
          </div>
          <div class="lfs-side">
            <span class="muted">改动后</span>
            <template v-if="diff.lfs?.new">
              <b>{{ formatBytes(diff.lfs.new.size) }}</b>
              <code>sha256:{{ diff.lfs.new.oid.slice(0, 12) }}…</code>
              <span class="muted">{{ diff.lfs.new.downloaded ? "本地对象已下载" : "本地对象未下载" }}</span>
            </template>
            <span v-else class="muted">这一侧没有文件</span>
          </div>
        </div>
        <div v-if="diff.lfs?.old && diff.lfs?.new && diff.lfs.old.oid !== diff.lfs.new.oid" class="muted">
          内容哈希已变化，真实大小
          {{ diff.lfs.old.size === diff.lfs.new.size ? "未变" : `由 ${formatBytes(diff.lfs.old.size)} 变为 ${formatBytes(diff.lfs.new.size)}` }}。
        </div>
      </div>

      <div v-else-if="render === 'binary'" class="notice">
        二进制文件，不能按行比。{{ stats }}
      </div>

      <div v-else-if="render === 'toolarge'" class="notice">
        改动 {{ lineCount }} 行 / {{ formatBytes(byteCount) }}，超出一次显示的闸门，
        只给统计：+{{ added }} −{{ deleted }}。
        <div class="muted">要看全文请在终端里 diff，或把它拆成几次提交。</div>
      </div>

      <n-empty
        v-else-if="render === 'empty'"
        description="没有逐行差异（忽略空白之后两侧内容相同）"
        class="block"
      />

      <div v-else class="body">
        <!--
          工具条紧贴正文：摆法、跳转、高亮都在这里，只有正在看正文的人才去动它们。
          「忽略空白」不在这条上——它要重新取一次 diff，归调用方（预览栏标题）管。
        -->
        <div class="toolbar">
          <n-radio-group v-model:value="viewMode" size="small">
            <n-radio-button value="unified">统一</n-radio-button>
            <n-radio-button value="split">并排</n-radio-button>
          </n-radio-group>
          <n-button
            size="small"
            quaternary
            :disabled="hunkRows.length === 0"
            title="上一处改动"
            @click="jump(-1)"
            >↑</n-button
          >
          <n-button
            size="small"
            quaternary
            :disabled="hunkRows.length === 0"
            title="下一处改动"
            @click="jump(1)"
            >↓</n-button
          >
          <span class="muted">{{ hunkRows.length }} 处改动</span>
          <span class="spacer"></span>
          <n-button size="small" quaternary :disabled="!langSupported" @click="highlightOn = !highlightOn">
            {{ highlightOn && langSupported ? "语法高亮：开" : "语法高亮：关" }}
          </n-button>
          <span
            class="muted"
            :title="
              langSupported
                ? ''
                : '这个扩展名没有高亮规则（文本与 Markdown 刻意不做：符号一堆，上色只会妨阅读）'
            "
            >{{ LANG_LABEL[lang] }}</span
          >
        </div>
        <!-- 正文单独一个滚动容器：窗口化只裁这里的行，上面的工具条固定不滚 -->
        <div ref="scrollEl" class="scroll" @scroll="onScroll">
          <div v-if="padTop > 0" class="pad" :style="{ height: padTop + 'px' }"></div>
          <template v-for="(row, i) in visibleRows" :key="row.key">
            <div
              v-if="row.type === 'hunk'"
              class="hunk"
              :ref="(el) => measureRow(el, start + i)"
            >
              <span class="hunk-range">旧 {{ row.oldRange }}　新 {{ row.newRange }}</span>
              <span v-if="row.header" class="hunk-name">{{ row.header }}</span>
            </div>

            <!-- 并排：左右各一格。缺的那一侧留空，不把对面的内容硬拉过来占位 -->
            <div
              v-else-if="row.type === 'pair'"
              class="pair"
              :ref="(el) => measureRow(el, start + i)"
            >
              <div class="cell" :class="row.left ? row.left.kind : 'blank'">
                <template v-if="row.left">
                  <span class="no">{{ row.left.no ?? "" }}</span>
                  <span class="code"
                    ><span
                      v-for="(piece, index) in row.left.pieces"
                      :key="index"
                      :class="{ mark: piece.changed }"
                      ><template v-if="piece.tokens"
                        ><span
                          v-for="(token, j) in piece.tokens"
                          :key="j"
                          :class="`tk-${token.kind}`"
                          >{{ token.text }}</span
                        ></template
                      ><template v-else>{{ piece.text }}</template></span
                    ></span
                  >
                </template>
              </div>
              <div class="cell" :class="row.right ? row.right.kind : 'blank'">
                <template v-if="row.right">
                  <span class="no">{{ row.right.no ?? "" }}</span>
                  <span class="code"
                    ><span
                      v-for="(piece, index) in row.right.pieces"
                      :key="index"
                      :class="{ mark: piece.changed }"
                      ><template v-if="piece.tokens"
                        ><span
                          v-for="(token, j) in piece.tokens"
                          :key="j"
                          :class="`tk-${token.kind}`"
                          >{{ token.text }}</span
                        ></template
                      ><template v-else>{{ piece.text }}</template></span
                    ></span
                  >
                </template>
              </div>
            </div>

            <div
              v-else
              class="line"
              :class="row.kind"
              :ref="(el) => measureRow(el, start + i)"
            >
              <span class="no">{{ row.oldNo ?? "" }}</span>
              <span class="no">{{ row.newNo ?? "" }}</span>
              <span class="code"
                ><span
                  v-for="(piece, index) in row.pieces"
                  :key="index"
                  :class="{ mark: piece.changed }"
                  ><template v-if="piece.tokens"
                    ><span
                      v-for="(token, j) in piece.tokens"
                      :key="j"
                      :class="`tk-${token.kind}`"
                      >{{ token.text }}</span
                    ></template
                  ><template v-else>{{ piece.text }}</template></span
                ></span
              >
            </div>
          </template>
          <div v-if="padBottom > 0" class="pad" :style="{ height: padBottom + 'px' }"></div>
        </div>
      </div>
    </template>

    <div v-else class="notice muted">点左边清单里的一个文件看它改了什么。</div>
  </div>
</template>

<style scoped>
.diff {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: auto;
  font-size: 12px;
}

.block {
  margin: 8px;
}

.waiting {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 16px;
}

.notice {
  padding: 12px 16px;
  line-height: 1.7;
}

.body {
  display: flex;
  flex-direction: column;
  /* 撑满 .diff 的可视高度，自己内部再分：开关行固定 + 正文滚动 */
  flex: 1;
  min-height: 0;
  font-family: var(--font-mono);
}

/* 正文滚动容器：虚拟化只裁这里面的行，开关行 (.hl-bar) 留在它上面不滚 */
.scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
}

/* 上下占位块：把滚动条撑到全量高度，自身无样式 */
.pad {
  /* 高度由内联 style 给定，这里只防基线塌陷 */
}

/**
 * 正文上方的工具条：摆法、差异跳转、语法高亮。
 * 它跟着 diff 正文走而不是页面头部——只有正在看正文的人才会去动它。
 * 高亮缺失的语言（无规则扩展名）直接禁用开关，而不是给一个按了没反应的按钮。
 */
.toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 8px;
  padding: 4px 8px;
  border-bottom: 1px solid var(--border);
}

/* 左半边（摆法 / 跳转 / 处数）与右半边（高亮）分开，窗口窄也不会挤成一团 */
.spacer {
  flex: 1;
  min-width: 0;
}

/**
 * 分词配色。颜色全部来自 token 表，不写字面色值。
 * `mark`（词级改动底色）与这里的 `color` 是两个正交维度：一个是“改了哪一段”，
 * 一个是“这是什么”，所以两者可以叠加，不会互相覆盖。
 */
.tk-comment {
  color: var(--code-comment);
}

.tk-string {
  color: var(--code-string);
}

.tk-number {
  color: var(--code-number);
}

.tk-keyword {
  color: var(--code-keyword);
}

.tk-function {
  color: var(--code-function);
}

.tk-type {
  color: var(--code-type);
}

.hunk {
  display: flex;
  gap: 10px;
  padding: 3px 8px;
  background: var(--surface-hover);
  color: var(--text-2);
  border-top: 1px solid var(--border);
  border-bottom: 1px solid var(--border);
}

.hunk-name {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.line {
  display: flex;
  align-items: flex-start;
  white-space: pre-wrap;
  word-break: break-all;
  line-height: 18px;
}

.no {
  flex: none;
  width: 34px;
  text-align: right;
  color: var(--text-3);
  user-select: none;
  background: var(--surface-sunken);
  border-right: 1px solid var(--border-soft);
}

.code {
  padding: 0 8px;
  flex: 1;
  min-width: 0;
}

.line.add {
  background: var(--ok-bg);
}

.line.delete {
  background: var(--error-bg);
}

.line.meta {
  color: var(--text-3);
  font-style: italic;
}

/* ---- 并排 ---- */

.pair {
  display: flex;
  align-items: stretch;
  white-space: pre-wrap;
  word-break: break-all;
  line-height: 18px;
}

/**
 * 一格 = 一行号 + 一段代码。
 * 高度靠 `align-items: stretch` 撑齐：一侧折了行，另一侧跟着长，
 * 两栏之间的竖线才不会断成一截一截。
 */
.cell {
  display: flex;
  align-items: flex-start;
  flex: 1 1 0;
  min-width: 0;
}

.cell + .cell {
  border-left: 1px solid var(--border);
}

.cell.add {
  background: var(--ok-bg);
}

.cell.delete {
  background: var(--error-bg);
}

/* 对侧没有对应行：斜纹空档，一眼看出"这里本来就没有"，而不是"这行是空的" */
.cell.blank {
  background:
    repeating-linear-gradient(
      135deg,
      transparent 0 6px,
      rgba(128, 128, 128, 0.18) 6px 7px
    ),
    var(--surface-sunken);
}

.cell.add .mark {
  background: rgba(46, 160, 67, 0.28);
}

.cell.delete .mark {
  background: rgba(203, 36, 49, 0.22);
}

/* 改过的词再深一档：整行已经上了底色，只有这一段才是真动了的 */
.mark {
  background: rgba(255, 180, 0, 0.35);
  border-radius: 2px;
}

.line.add .mark {
  background: rgba(46, 160, 67, 0.28);
}

.line.delete .mark {
  background: rgba(203, 36, 49, 0.22);
}

.image-pane {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px;
}

.lfs-pane {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px;
  font-family: var(--font-mono);
  font-size: 12px;
  line-height: 1.7;
}

.lfs-title {
  font-weight: 600;
  color: var(--text-2);
}

.lfs-sides {
  display: flex;
  gap: 12px;
  flex-wrap: wrap;
}

.lfs-side {
  flex: 1 1 240px;
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 10px 12px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.lfs-side code {
  color: var(--text-2);
  font-size: 11px;
}

.mode-bar {
  display: flex;
  align-items: center;
  gap: 10px;
}

.swipe {
  position: relative;
  align-self: flex-start;
  max-width: 100%;
}

.swipe img {
  display: block;
  max-width: 520px;
  max-height: 420px;
  background: repeating-conic-gradient(var(--border-soft) 0% 25%, var(--surface) 0% 50%) 50% / 16px 16px;
}

.swipe img.top {
  position: absolute;
  inset: 0;
}

.swipe .handle {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 2px;
  background: var(--accent);
  pointer-events: none;
}

.swipe .slider {
  position: absolute;
  inset: auto 0 0 0;
  width: 100%;
  margin: 0;
  opacity: 0;
  height: 24px;
  cursor: ew-resize;
}

.swipe .tag {
  position: absolute;
  top: 6px;
  padding: 1px 6px;
  border-radius: 8px;
  background: rgba(31, 90, 168, 0.85);
  color: var(--surface);
  font-size: 11px;
  pointer-events: none;
}

.swipe .tag.left {
  left: 6px;
}

.swipe .tag.right {
  right: 6px;
}

.blend {
  display: flex;
  flex-direction: column;
  gap: 6px;
  align-items: flex-start;
}

.blend img {
  display: block;
  max-width: 520px;
  max-height: 420px;
}

.images {
  display: flex;
  gap: 12px;
  padding: 12px;
  flex-wrap: wrap;
}

.image {
  margin: 0;
  padding: 8px;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 6px;
}

.image img {
  display: block;
  max-width: 280px;
  max-height: 220px;
  /* 图片本身可能有透明区域，棋盘底才看得出alpha */
  background: repeating-conic-gradient(var(--border-soft) 0% 25%, var(--surface) 0% 50%) 50% / 16px 16px;
}

.image figcaption {
  font-size: 11px;
  color: var(--text-2);
  margin-bottom: 6px;
}

.muted {
  color: var(--text-2);
}

.raw-output {
  margin: 8px 0;
  white-space: pre-wrap;
  font-size: 12px;
  opacity: 0.8;
}
</style>
