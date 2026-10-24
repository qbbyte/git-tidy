import { computed, onBeforeUnmount, shallowRef, triggerRef, ref, watch, type Ref } from "vue";

/**
 * 变高窗口化（手写，不引 n-virtual-list）。
 *
 * 与 `useVirtualList` 的区别：那个假设每一行高度写死，这里**量每一行的真实高度**——
 * 因为 DiffView 的行是 `white-space: pre-wrap` 会折行，高度随内容宽度变，写死一个数
 * 一定会错行。做法：
 *   - `heights[]` 存每行实测高度，初始给 `estimate(i)` 估算（hunk 比 line 高）；
 *   - `offsets[]` 是前缀和，二分 `scrollTop` 定位首/尾可见行；
 *   - 每一行通过 `:ref="el => measureRow(el, i)"` 把自己量一遍，量到的高度写回
 *     `heights`，下一次渲染的窗口就从真实布局算，不再靠猜；
 *   - 容器宽度一变（折行高度全变）退回估算，让可见行重新量。
 *
 * 为什么不用 naive 的 `n-virtual-list`：会接管整个滚动容器，而这里只想裁「正文行」，
 * 上面的高亮开关行要固定不滚——交出去就得把结构改成它要的形状。手写只裁行、不动结构。
 *
 * 当初 CommitsView 的坑（容器在 `onMounted` 时还是 null）这里同样用
 * `watch(container, …, { immediate:true })` 在容器一出现就挂 ResizeObserver 量视口。
 */
export interface DynamicVirtualList {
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
  /** 把某一行滚进视口（窗口化后不在 DOM 里的行得靠它） */
  scrollToIndex: (index: number) => void;
  /** 滚动位置归零（换数据/换文件时） */
  resetScroll: () => void;
  /** 绑到每一行的 :ref，传入该行的全局下标，用于量真实高度 */
  measureRow: (el: unknown, index: number) => void;
}

export function useDynamicVirtualList(
  container: Ref<HTMLElement | null>,
  count: () => number,
  estimate: (index: number) => number,
  overscan = 8,
): DynamicVirtualList {
  // 浅响应数组：整批替换（rebuild）由 .value 赋值自然触发；逐行测量写单个下标不触发，
  // 攒到一批后由 scheduleHeightsNotify 统一 triggerRef——否则一次渲染量几十行，
  // 每行都让 offsets 重算一遍 O(n) 前缀和
  const heights = shallowRef<number[]>([]);
  const scrollTop = ref(0);
  const viewport = ref(0);
  let lastWidth = 0;
  let raf = 0;
  let heightsDirty = false;
  let heightsNotifyScheduled = false;

  function rebuild() {
    const n = count();
    const arr = new Array<number>(n);
    for (let i = 0; i < n; i++) arr[i] = estimate(i);
    heights.value = arr;
  }

  const offsets = computed(() => {
    const h = heights.value;
    const n = h.length;
    const off = new Array<number>(n + 1);
    off[0] = 0;
    for (let i = 0; i < n; i++) off[i + 1] = off[i] + h[i];
    return off;
  });

  const total = computed(() => offsets.value[offsets.value.length - 1] ?? 0);

  /** 最大的 i 使 offsets[i] <= top（即滚到 top 时，第 i 行是可视区顶上那一行） */
  function findStart(top: number): number {
    const off = offsets.value;
    let lo = 0;
    let hi = off.length - 1;
    let ans = 0;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (off[mid] <= top) {
        ans = mid;
        lo = mid + 1;
      } else {
        hi = mid - 1;
      }
    }
    return ans;
  }

  /** 最小的 i 使 offsets[i] >= target */
  function findEnd(target: number): number {
    const off = offsets.value;
    let lo = 0;
    let hi = off.length - 1;
    let ans = off.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (off[mid] >= target) {
        ans = mid;
        hi = mid - 1;
      } else {
        lo = mid + 1;
      }
    }
    return ans;
  }

  const start = computed(() => {
    const n = count();
    if (n === 0) return 0;
    return Math.max(0, findStart(scrollTop.value) - overscan);
  });

  const end = computed(() => {
    const n = count();
    if (n === 0) return 0;
    // 首帧还没量到视口高度时给个保底，别先露一段空白
    const h = viewport.value || 720;
    return Math.min(n, findEnd(scrollTop.value + h) + overscan);
  });

  const padTop = computed(() => (count() === 0 ? 0 : offsets.value[start.value]));
  const padBottom = computed(() =>
    count() === 0 ? 0 : Math.max(0, total.value - offsets.value[end.value]),
  );

  function flush() {
    raf = 0;
    const el = container.value;
    if (el) scrollTop.value = el.scrollTop;
  }
  function onScroll() {
    if (raf !== 0) return;
    raf = requestAnimationFrame(flush);
  }

  /** 每个可见行渲染完后由模板 :ref 调一次，把自己量进 heights。攒一批，微任务里统一通知 */
  function measureRow(el: unknown, index: number) {
    if (!(el instanceof HTMLElement)) return;
    const h = el.offsetHeight;
    if (h > 0 && heights.value[index] !== h) {
      heights.value[index] = h;
      heightsDirty = true;
      if (!heightsNotifyScheduled) {
        heightsNotifyScheduled = true;
        // 微任务：同一次渲染的几十个 :ref 回调全在同一个同步块里，出来后只通知一次
        void Promise.resolve().then(() => {
          heightsNotifyScheduled = false;
          if (!heightsDirty) return;
          heightsDirty = false;
          triggerRef(heights);
        });
      }
    }
  }

  function scrollToIndex(index: number) {
    const el = container.value;
    if (!el || index < 0) return;
    const off = offsets.value;
    const top = off[index];
    const bottom = top + (heights.value[index] ?? estimate(index));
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

  function measureViewport() {
    const el = container.value;
    if (!el) return;
    viewport.value = el.clientHeight;
    const w = el.clientWidth;
    // 宽度变了折行高度全变，退回估算让可见行重新量；首次只记宽度不重建
    if (lastWidth !== 0 && w !== lastWidth) rebuild();
    lastWidth = w;
  }

  let observer: ResizeObserver | undefined;
  function attach(el: HTMLElement) {
    measureViewport();
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(() => measureViewport());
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

  // 行数变了（换文件 / 高亮开关不改行数所以不会触发，但新文件会）重铺高度数组
  watch(
    () => count(),
    () => rebuild(),
  );

  // 首次挂载若已经有数据，先把高度数组建起来
  rebuild();

  onBeforeUnmount(() => observer?.disconnect());

  return { start, end, padTop, padBottom, onScroll, scrollToIndex, resetScroll, measureRow };
}
