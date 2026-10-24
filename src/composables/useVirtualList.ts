import { computed, onBeforeUnmount, ref, watch, type Ref } from "vue";

/**
 * 单栏窗口化（手写，不引 n-virtual-list）。
 *
 * 只把「可视 ± overscan 行」放进 DOM，上下各垫一块等高占位把滚动条撑到全量高度——
 * 滚动手感、滚动条长度都和不裁剪时一致，但几千行的列表也只渲染几十个节点。
 *
 * 为什么不用 naive 的 `n-virtual-list`：它会接管整个滚动容器，而我们要裁行的列表
 * 往往嵌在自有布局里（固定表头、空态、双栏各管各的滚动），交出去就得把结构改成它
 * 要的形状。这里只裁行，不动结构，代价是窗口与滚动位置自己算（约 40 行）。
 *
 * 行高必须写死成常量（`.file-row` 要 `box-sizing: border-box` 与之对齐），理由同
 * CommitsView：量出来的高度会和样式改动脱节，写死两边共用一个数才不会错行。
 *
 * 当初 CommitsView 的坑：滚动容器在 `onMounted` 时还是 null（外层 `v-if`/`v-show`
 * 没渲染出来），导致窗口一直退回全量。这里用 `watch(container, …, { immediate:true })`
 * 在容器一出现就挂上 ResizeObserver 并量视口，绕开那个时序。
 */
export interface VirtualList {
  /** 当前该渲染的起始行（含） */
  start: Ref<number>;
  /** 当前该渲染的结束行（不含） */
  end: Ref<number>;
  /** 顶部占位高度（px） */
  padTop: Ref<number>;
  /** 底部占位高度（px） */
  padBottom: Ref<number>;
  /** 绑到滚动容器的 @scroll */
  onScroll: () => void;
  /** 把某一行滚进视口（键盘导航用，窗口化后不在 DOM 里的行得靠它） */
  scrollToIndex: (index: number) => void;
  /** 滚动位置归零（换数据/换仓库时） */
  resetScroll: () => void;
}

export function useVirtualList(
  container: Ref<HTMLElement | null>,
  count: () => number,
  rowHeight: number,
  overscan = 8,
): VirtualList {
  const scrollTop = ref(0);
  const viewport = ref(0);
  let raf = 0;

  function flush() {
    raf = 0;
    const el = container.value;
    if (el) scrollTop.value = el.scrollTop;
  }
  function onScroll() {
    if (raf !== 0) return;
    raf = requestAnimationFrame(flush);
  }

  function measure() {
    const el = container.value;
    if (el) viewport.value = el.clientHeight;
  }

  const start = computed(() => {
    const total = count();
    if (total === 0) return 0;
    return Math.max(0, Math.floor(scrollTop.value / rowHeight) - overscan);
  });
  const end = computed(() => {
    const total = count();
    if (total === 0) return 0;
    const h = viewport.value || rowHeight * 40;
    return Math.min(total, Math.ceil((scrollTop.value + h) / rowHeight) + overscan);
  });
  const padTop = computed(() => start.value * rowHeight);
  const padBottom = computed(() => Math.max(0, (count() - end.value) * rowHeight));

  function scrollToIndex(index: number) {
    const el = container.value;
    if (!el || index < 0) return;
    const top = index * rowHeight;
    const bottom = top + rowHeight;
    // 先滚后同步窗口：等 scroll 事件那一帧才更新会先闪一下空白
    if (top < el.scrollTop) el.scrollTop = top;
    else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight;
    scrollTop.value = el.scrollTop;
  }

  function resetScroll() {
    const el = container.value;
    if (el) el.scrollTop = 0;
    scrollTop.value = 0;
  }

  let observer: ResizeObserver | undefined;
  function attach(el: HTMLElement) {
    measure();
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(() => measure());
      observer.observe(el);
    }
  }

  watch(
    container,
    (el) => {
      observer?.disconnect();
      observer = undefined;
      if (el) attach(el);
    },
    { immediate: true },
  );

  onBeforeUnmount(() => observer?.disconnect());

  return { start, end, padTop, padBottom, onScroll, scrollToIndex, resetScroll };
}
