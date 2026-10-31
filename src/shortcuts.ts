/**
 * 快捷键的**唯一定义处**（需求 7.23）。
 *
 * 同一个数组既驱动按键绑定，也渲染设置页里的说明表——所以说明不可能过期：
 * 删掉一条快捷键，说明表里那一行跟着消失；新增一条，绑定与说明同时出现。
 * 单独维护一张"文档表"是这类功能最常见的失效方式：功能改了、表忘了改，
 * 面板就开始骗人。
 *
 * `keys` 用一种接近人写的写法（`Ctrl+Shift+P`），`normalize` 负责翻译成
 * `KeyboardEvent` 的字段比较，中间不引入第二套映射表。
 */
export interface ShortcutContext {
  /** F5 / Ctrl+R：重读当前页关心的数据。浏览器那套整页重载被我们接管了（见 isReloadKey） */
  refresh(): void;
  /** Ctrl+F：聚焦当前页的搜索框 */
  focusSearch(): void;
  /** Ctrl+Enter：在提交页提交 */
  submit(): void;
  /** Ctrl+Shift+P：聚焦仓库切换框 */
  switchRepo(): void;
  /** 数字键 1..9：直达主区页签（含收在「更多」里的） */
  gotoTab(index: number): void;
  /** Ctrl+,：打开设置页（设置不在页签里，入口是左下角的齿轮） */
  openSettings(): void;
  /** Ctrl+`：开关底部的 Git 命令日志（诊断用） */
  toggleGitLog(): void;
}

export interface Shortcut {
  id: string;
  keys: string[];
  label: string;
  /** 说明表里的分组标题 */
  group: string;
  /** 什么条件下生效，写给人看，也约束实现 */
  when: string;
  run(context: ShortcutContext): void;
}

export const SHORTCUTS: Shortcut[] = [
  {
    id: "refresh",
    keys: ["F5", "Ctrl+R", "Ctrl+Shift+R"],
    label: "刷新",
    group: "全局",
    when: "任何页面（含输入框内）",
    run: (ctx) => ctx.refresh(),
  },
  {
    id: "focus-search",
    keys: ["Ctrl+F"],
    label: "在当前列表里搜索",
    group: "全局",
    when: "历史 / 文件页；输入框内不劫持",
    run: (ctx) => ctx.focusSearch(),
  },
  {
    id: "submit",
    keys: ["Ctrl+Enter"],
    label: "提交暂存区里的改动",
    group: "全局",
    when: "提交页，且当前草稿没有拦截级问题",
    run: (ctx) => ctx.submit(),
  },
  {
    id: "switch-repo",
    keys: ["Ctrl+Shift+P"],
    label: "切换仓库",
    group: "全局",
    when: "任何页面",
    run: (ctx) => ctx.switchRepo(),
  },
  {
    id: "settings",
    keys: ["Ctrl+,"],
    label: "打开设置",
    group: "全局",
    when: "任何页面（设置入口是左下角的齿轮）",
    run: (ctx) => ctx.openSettings(),
  },
  {
    id: "git-log",
    keys: ["Ctrl+`"],
    label: "开关 Git 命令日志",
    group: "全局",
    when: "任何页面（诊断用，看实际跑了哪些 git 命令）",
    run: (ctx) => ctx.toggleGitLog(),
  },
];

/**
 * 页签直达：顺序与顶栏导航**完全一致**——1..4 是明面上的四个页签，5..9 是收进
 * 「更多」下拉的那五个。顶栏挪动归属（App.vue 的 NAV_PRIMARY / NAV_MORE）时这张表要跟着挪，
 * 否则数字键按出来的页和眼睛顺着顺序找的页对不上。
 *
 * **设置不在这张表里**：它不是页签，是左下角齿轮打开的独立子页面
 * （需求 7.23 的页签清单里有“设置”，但把它放在页签里会让一个一年可能点不到两次的
 * 设置页占住导航位；齿轮在左下角固定位置，既不占页签又始终可被发现）。
 */
export const TAB_SHORTCUTS: { key: string; label: string }[] = [
  { key: "1", label: "历史" },
  { key: "2", label: "文件" },
  { key: "3", label: "提交" },
  { key: "4", label: "分支" },
  { key: "5", label: "报告" },
  { key: "6", label: "CHANGELOG" },
  { key: "7", label: "搜索" },
  { key: "8", label: "撤销" },
  { key: "9", label: "子模块" },
];

/** `Ctrl+Shift+P` → 比较用的形状。小写化，避免写两遍 Shift。 */
function normalize(combo: string): string[] {
  const parts = combo.split("+").map((part) => part.trim().toLowerCase());
  return parts;
}

/**
 * 事件是不是这条快捷键。数字键与字母键用 `event.key` 比，
 * 所以 `Ctrl+1` 与 `1` 天然区分得开。
 */
export function matches(event: KeyboardEvent, combo: string): boolean {
  const wanted = normalize(combo);
  if (event.ctrlKey || event.metaKey) {
    if (!wanted.includes("ctrl")) return false;
  } else if (wanted.includes("ctrl")) {
    return false;
  }
  if (event.shiftKey !== wanted.includes("shift")) return false;
  if (event.altKey !== wanted.includes("alt")) return false;
  return event.key.toLowerCase() === wanted[wanted.length - 1];
}

/** 输入框里不劫持按键：用户在打字，不是在按快捷键 */
export function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.isContentEditable ||
    target.tagName === "INPUT" ||
    target.tagName === "TEXTAREA" ||
    target.tagName === "SELECT"
  );
}

/**
 * 浏览器自带的"整页重载"键。
 *
 * WebView2 收到 F5 / Ctrl+R / Ctrl+Shift+R 会重新加载页面，那等于把前端整个重启：
 * 当前打开的仓库、面板开合、列宽这些只存在内存里的状态全丢，看起来像"应用被重置成默认"。
 * 这三键在输入框里也要照拦——所以它同时是"这几个键豁免打字保护"的判据。
 */
export function isReloadKey(event: KeyboardEvent): boolean {
  if (event.key === "F5") return true;
  return event.ctrlKey && !event.altKey && event.key.toLowerCase() === "r";
}

/** 说明表用：把一组键渲染成 `Ctrl+Shift+P` 这样的字符串 */
export function formatKeys(keys: string[]): string {
  return keys.join(" / ");
}