<script setup lang="ts">
import { computed, h, onErrorCaptured, onBeforeUnmount, onMounted, ref, watch, type Component, type ComponentPublicInstance } from "vue";
import { useRoute, useRouter } from "vue-router";
import {
  NAlert,
  NButton,
  NConfigProvider,
  NDropdown,
  NDialogProvider,
  NMessageProvider,
  NProgress,
  NSpace,
  NIcon,
  darkTheme as naiveDarkTheme,
  dateZhCN,
  zhCN,
  type GlobalThemeOverrides,
} from "naive-ui";
import RepoSidebar from "@/components/RepoSidebar.vue";
import { createDiscreteApi } from "naive-ui";

const { dialog } = createDiscreteApi(["dialog"]);
import SyncActions from "@/components/SyncActions.vue";
import AddRepoModal from "@/components/AddRepoModal.vue";
import NewBranchModal from "@/components/NewBranchModal.vue";
import GitLogDrawer from "@/components/GitLogDrawer.vue";
import { useReposStore } from "@/stores/repos";
import { useWriteStore } from "@/stores/write";
import { useAutoFetchStore } from "@/stores/autoFetch";
import { usePrefsStore as usePrefs } from "@/stores/prefs";
import { INTERRUPT_LABEL, type Interrupt } from "@/api/refs";
import { FONT_UI, RADIUS_CONTROL, paletteValues } from "@/styles/tokens";
import { useTheme, THEME_LABELS } from "@/composables/useTheme";
import type { ThemeMode } from "@/api/prefs";
import type { DropdownOption } from "naive-ui";
import {
  SHORTCUTS,
  TAB_SHORTCUTS,
  isReloadKey,
  isTypingTarget,
  matches,
  type ShortcutContext,
} from "@/shortcuts";
import { runShell } from "@/shell";
import { GitTidyError } from "@/api/client";
import { checkForUpdate, updateCheckOnStartup, type CheckResult } from "@/api/update";
import { openUrl } from "@tauri-apps/plugin-opener";
import { getCurrentWindow } from "@tauri-apps/api/window";

// 导航图标
import HistoryIcon from "@vicons/tabler/es/History";
import FileIcon from "@vicons/tabler/es/FileText";
import GitCommitIcon from "@vicons/tabler/es/GitCommit";
import ReportIcon from "@vicons/tabler/es/DeviceAnalytics";
import ChangelogIcon from "@vicons/tabler/es/ClipboardList";
import GitBranchIcon from "@vicons/tabler/es/GitBranch";
import BranchNavIcon from "@vicons/tabler/es/GitBranch";
import SunIcon from "@vicons/tabler/es/Sun";
import MoonIcon from "@vicons/tabler/es/Moon";
import DesktopIcon from "@vicons/tabler/es/DeviceDesktop";
import BookIcon from "@vicons/tabler/es/Book";
import MinusIcon from "@vicons/tabler/es/Minus";
import MaxIcon from "@vicons/tabler/es/ArrowsDiagonal";
import RestoreIcon from "@vicons/tabler/es/ArrowsDiagonal2";
import CloseWinIcon from "@vicons/tabler/es/X";
import SearchIcon from "@vicons/tabler/es/Search";
import ReflogIcon from "@vicons/tabler/es/ArrowBackUp";
import SubmoduleIcon from "@vicons/tabler/es/Package";
import WorktreeIcon from "@vicons/tabler/es/Folders";
import CompareIcon from "@vicons/tabler/es/GitCompare";
import TerminalIcon from "@vicons/tabler/es/Terminal";
import DotsIcon from "@vicons/tabler/es/Dots";
const route = useRoute();
const router = useRouter();
const repos = useReposStore();
const writes = useWriteStore();
const autoFetch = useAutoFetchStore();
const addRepoVisible = ref(false);
const newBranchVisible = ref(false);
/** 底部 Git 命令日志抽屉。诊断用，收起时组件整个卸载，不占布局也不轮询 */
const gitLogOpen = ref(false);

/** 自绘标题栏的窗口控制 */
const appWindow = getCurrentWindow();
const isMaximized = ref(false);

async function syncMaxState() {
  try { isMaximized.value = await appWindow.isMaximized(); } catch { /* 非 Tauri 环境 */ }
}

function winMinimize() { void appWindow.minimize(); }
function winToggleMax() { void appWindow.toggleMaximize(); void syncMaxState(); }
function winClose() { void appWindow.close(); }

/** 点击品牌标题：关闭当前仓库，回到空白首页 */
function onBrandClick() {
  if (!repos.current || inSettings.value) return;
  dialog.warning({
    title: "关闭当前仓库？",
    content: "关闭后中间区域将不再显示内容，仓库记录仍保留在侧栏列表中。",
    positiveText: "关闭仓库",
    negativeText: "算了",
    onPositiveClick: () => {
      repos.closeCurrent();
      router.push({ name: "history" });
    },
  });
}

/** 主题模式：跟随 prefs 持久化，传给 useTheme 做解析 */
const themeMode = ref<ThemeMode>("system");
const { isDark, palette, init: initTheme } = useTheme(themeMode);

/** 主题切换菜单选项。顺序跟 THEME_LABELS 的键一致，加档位只改 useTheme 那一处 */
const themeOptions: DropdownOption[] = (Object.keys(THEME_LABELS) as ThemeMode[]).map((mode) => ({
  label: THEME_LABELS[mode],
  key: mode,
}));

/** 顶栏那颗图标跟着档位走：羊皮纸用一本摊开的书 */
const THEME_ICONS: Record<ThemeMode, Component> = {
  system: DesktopIcon,
  light: SunIcon,
  dark: MoonIcon,
  sepia: BookIcon,
};

function onThemeSelect(key: string) {
  themeMode.value = key as ThemeMode;
  const prefs = usePrefs();
  void prefs.patch(() => ({ theme: key as ThemeMode }));
}

const themeLabel = computed(() => {
  const labels: Record<ThemeMode, string> = THEME_LABELS;
  return labels[themeMode.value];
});

/**
 * Naive UI 的配色。组件库不读我们的 CSS 变量，所以强调色和（羊皮纸档的）一片底色
 * 都得在这里显式给一遍，值从 `paletteValues()` 取——和 CSS 里那一份同一个出口。
 */
const themeOverrides = computed<GlobalThemeOverrides>(() => {
  const p = paletteValues(palette.value);
  const common: GlobalThemeOverrides["common"] = {
    primaryColor: p.accent,
    primaryColorHover: p.accentHover,
    primaryColorPressed: p.accentPressed,
    fontFamily: FONT_UI,
    borderRadius: RADIUS_CONTROL,
  };
  if (palette.value === "sepia") {
    // 暗色有 naive 的 darkTheme 兜底，羊皮纸没有对应的那套内置 theme，
    // 不给就会在纸色卡片里嵌一个纯白输入框、灰底 n-tag。
    // 这些键都是 naive 亮色主题里偏冷灰的那批底色，逐个换成同一档的纸色。
    Object.assign(common, {
      bodyColor: p.surfaceApp,
      cardColor: p.surface,
      modalColor: p.surface,
      popoverColor: p.surface,
      tableColor: p.surface,
      tableHeaderColor: p.surfaceSunken,
      actionColor: p.surfaceSunken,
      tabColor: p.surfaceSunken,
      inputColor: p.surface,
      inputColorDisabled: p.surfaceSunken,
      codeColor: p.surfaceSunken,
      hoverColor: p.surfaceHover,
      pressedColor: p.surfaceSelected,
      tagColor: p.badgeMoreBg,
      borderColor: p.border,
      dividerColor: p.borderSoft,
      textColor1: p.text1,
      textColor2: p.text2,
      textColor3: p.text3,
    });
  }
  return { common };
});

const activeTheme = computed(() => (isDark.value ? naiveDarkTheme : null));

watch(
  () => repos.canCommit,
  (value) => { if (!value) newBranchVisible.value = false; },
);


const INTERRUPT_EXIT: Record<Interrupt, string> = {
  none: "",
  merge: "解决冲突后用 git merge --continue 收尾，或 git merge --abort 放弃这次合并",
  rebase: "解决冲突后用 git rebase --continue 继续，或 git rebase --abort 回到变基之前",
  cherry_pick: "解决冲突后用 git cherry-pick --continue 继续，或 --abort 放弃这次摘取",
  revert: "解决冲突后用 git revert --continue 继续，或 --abort 放弃这次回滚",
};

const activeTab = computed(() => {
  // 冲突解决是上下文页，不属于任何页签：别让「历史」被高亮成当前位置
  if (route.name === "conflicts") return "";
  if (route.name === "commit") return "commit";
  if (route.name === "files") return "files";
  if (route.name === "report") return "report";
  if (route.name === "changelog") return "changelog";
  if (route.name === "branches") return "branches";
  if (route.name === "grep") return "grep";
  if (route.name === "reflog") return "reflog";
  if (route.name === "submodules") return "submodules";
  if (route.name === "worktrees") return "worktrees";
  if (route.name === "compare") return "compare";
  return "history";
});
const commitTabEnabled = computed(() => repos.canCommit);

/**
 * 顶栏导航的唯一定义处，数组顺序就是页签顺序。
 *
 * 拆成两组只因为宽度：默认窗口 1280，九个带图标的页签加上右侧动作区正好铺满，
 * 再窄一点就命中 960 那条兜底（藏掉文字只留图标）——那等于没人看得懂导航。
 * 所以低频的六个收进「更多」，明面上只留主流程四页。要挪动归属只改这两个数组。
 */
interface NavItem {
  name: string;
  label: string;
  icon: Component;
  /** 只读浏览的仓库点不动：那一页要写工作区 */
  needsWorktree?: boolean;
}

const NAV_PRIMARY: NavItem[] = [
  { name: "history", label: "历史", icon: HistoryIcon },
  { name: "files", label: "文件", icon: FileIcon },
  { name: "commit", label: "提交", icon: GitCommitIcon, needsWorktree: true },
  { name: "branches", label: "分支", icon: BranchNavIcon },
];

const NAV_MORE: NavItem[] = [
  { name: "report", label: "报告", icon: ReportIcon },
  { name: "changelog", label: "CHANGELOG", icon: ChangelogIcon },
  { name: "grep", label: "搜索", icon: SearchIcon },
  { name: "reflog", label: "撤销", icon: ReflogIcon },
  { name: "submodules", label: "子模块", icon: SubmoduleIcon },
  { name: "worktrees", label: "工作树", icon: WorktreeIcon },
  { name: "compare", label: "对比", icon: CompareIcon },
];

const moreOptions = computed<DropdownOption[]>(() =>
  NAV_MORE.map((item) => ({
    key: item.name,
    label: item.label,
    icon: () => h(NIcon, { component: item.icon, size: 16 }),
  })),
);

/**
 * 当前页落在「更多」里时，那颗按钮顶替成这一页的名字并高亮。
 * 否则人在搜索页，导航上却没有任何一处写着"搜索"——页签的选中态就断了。
 */
const activeInMore = computed(
  () => NAV_MORE.find((item) => item.name === activeTab.value) ?? null,
);

/** 设置是整页子页面：它有自己的左栏与返回按钮，应用外壳整体让位 */
const inSettings = computed(() => route.name === "settings");

async function openSettings() {
  if (route.name === "settings") return;
  try {
    // 懒加载的页面模块可能取不下来（dev 首次预构建、生产 chunk 丢失）。
    // 不用 void：导航失败必须出声，否则点一下像是没反应。
    const failure = await router.push({ name: "settings" });
    if (failure) throw failure;
  } catch (err) {
    console.error("[Git Tidy] 打开设置页失败：", err);
    dialog.error({
      title: "设置页打不开",
      content: err instanceof Error ? err.message : String(err),
    });
  }
}


/** 顶栏右半的仓库名 + 分支显示 */
const repoName = computed(() => repos.current?.name ?? null);
const branchName = computed(() => {
  const state = repos.repoState;
  if (repos.interrupted) {
    const label = INTERRUPT_LABEL[repos.interrupt];
    return state?.interruptBranch ? `${label}：${state.interruptBranch}` : label;
  }
  return state?.branch ?? repos.info?.branch ?? "游离 HEAD";
});

const interruptTitle = computed(() => INTERRUPT_LABEL[repos.interrupt]);
const interruptExit = computed(() => INTERRUPT_EXIT[repos.interrupt]);

function go(name: string | number) {
  router.push({ name: String(name) });
}

const shortcutContext: ShortcutContext = {
  refresh() {
    // 手动刷新也顺带后台抓一次：没拉取也能看到远程新提交（结果回来时 store 会再刷列表）
    void autoFetch.runNow(true);
    if (runShell("refresh")) return;
    void repos.refreshAll();
    // 冲突清单走的是 ls-files -u，不在仓库状态里；停在冲突页时 F5 也要把它重读
    if (route.name === "conflicts") void writes.loadConflicts();
  },
  focusSearch() { runShell("focusSearch"); },
  submit() { runShell("submit"); },
  switchRepo() { runShell("switchRepo"); },
  gotoTab(index: number) {
    // 冲突解决是上下文页：里面可能正有没写回的逐块取舍，数字键不该把人带走
    if (route.name === "conflicts") return;
    const tab = TAB_SHORTCUTS[index];
    if (!tab) return;
    const name = TAB_ROUTE[tab.label];
    if (!name) return;
    // 和顶栏按钮共用同一道闸（NavItem.needsWorktree）：明面上灰掉的页，数字键也不该跳得进去
    const item = [...NAV_PRIMARY, ...NAV_MORE].find((nav) => nav.name === name);
    if (item?.needsWorktree && !commitTabEnabled.value) return;
    go(name);
  },
  openSettings,
  toggleGitLog() {
    if (inSettings.value) return;
    gitLogOpen.value = !gitLogOpen.value;
  },
};

const TAB_ROUTE: Record<string, string> = {
  历史: "history", 文件: "files", 提交: "commit", 报告: "report", CHANGELOG: "changelog", 分支: "branches", 搜索: "grep", 撤销: "reflog", 子模块: "submodules",
};

function onKeyDown(event: KeyboardEvent) {
  const typing = isTypingTarget(event.target);
  for (const shortcut of SHORTCUTS) {
    // 打字时不劫持按键，只放行重载键：漏掉一个 Ctrl+R 就是整页重启
    if (typing && !isReloadKey(event)) continue;
    if (!shortcut.keys.some((key) => matches(event, key))) continue;
    event.preventDefault();
    shortcut.run(shortcutContext);
    return;
  }
  if (typing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
  const index = TAB_SHORTCUTS.findIndex((tab) => tab.key === event.key);
  if (index >= 0) {
    event.preventDefault();
    shortcutContext.gotoTab(index);
  }
}

const updateNotice = ref<CheckResult | null>(null);

async function startupUpdateCheck() {
  try {
    if (!(await updateCheckOnStartup())) return;
    const result = await checkForUpdate();
    if (result.available) updateNotice.value = result;
  } catch { /* 静默 */ }
}

function dismissUpdate() { updateNotice.value = null; }

async function openUpdatePage() {
  const url = updateNotice.value?.latest?.url;
  if (!url) return;
  try {
    await openUrl(url);
    dismissUpdate();
  } catch (err) {
    // openUrl 被权限或系统拒绝时 Promise 会 reject；不接住的话按钮看着就是"点了没反应"
    repos.error = new GitTidyError(
      "open_url_failed",
      `打不开更新页面：${err instanceof Error ? err.message : String(err)}`,
    );
  }
}

/** 忽略这个版本：记下版本号并收起横幅。命中判定在 Rust 侧，只吞这一个版本号 */
async function ignoreUpdate() {
  const version = updateNotice.value?.latest?.version;
  if (!version) return;
  dismissUpdate();
  await usePrefs().patch(() => ({ ignoredUpdateVersion: version }));
}

function closeError() { repos.error = null; }

/**
 * 右键那份带「刷新」的菜单是 WebView2 的浏览器菜单，不是应用的。
 *
 * Tauri 这一侧没有关它的开关（wry 的 `default_context_menus` 恒为 true，
 * 且 tauri 2.12 没把这个 setter 透出来），只能在页面这头挡：浏览器一刷新
 * 等于前端整个重启，当前仓库、面板开合、列宽这些没落盘的状态全丢。
 * 输入框里放行，否则连复制 / 粘贴 / 拼写检查的系统菜单一起没了。
 */
function onContextMenu(event: MouseEvent) {
  if (isTypingTarget(event.target)) return;
  event.preventDefault();
}

onMounted(() => {
  window.addEventListener("keydown", onKeyDown);
  document.addEventListener("contextmenu", onContextMenu);
  void syncMaxState();
  // 窗口最大化/还原时同步按钮图标
  appWindow.onResized(() => void syncMaxState());
  void restoreLastRepo();
  void startupUpdateCheck();
  initTheme();
  autoFetch.start();
});

/**
 * 启动时回到上次打开的那个仓库，省掉"每次开机先点一遍侧栏"。
 *
 * 必须等偏好和列表两头都落地：列表没回来就不知道那个 id 还在不在（仓库可能被移除过），
 * 偏好没回来就只能凭空猜一个——而凭空猜会开出一个用户这一轮根本没点过的仓库。
 */
async function restoreLastRepo() {
  const prefs = usePrefs();
  await Promise.all([prefs.load(), repos.load()]);
  const last = prefs.prefs?.lastRepoId;
  if (last === null || last === undefined) return;
  if (repos.currentId === null && repos.repos.some((repo) => repo.id === last)) {
    void repos.select(last);
  }
}

// prefs 异步加载完成后，把存储的 theme 同步到 themeMode
const prefsStore = usePrefs();
watch(
  () => prefsStore.prefs?.theme,
  (stored) => { if (stored) themeMode.value = stored; },
);

// 记下这次打开的是哪个仓库，下次启动直接回到它（见 restoreLastRepo）。
// **故意不带 immediate**：setup 这一趟 currentId 还是 null，立刻写一次就等于把上次记的那份抹掉。
watch(
  () => repos.currentId,
  (id) => {
    void prefsStore.patch(() => ({ lastRepoId: id }));
  },
);
onBeforeUnmount(() => window.removeEventListener("keydown", onKeyDown));

// 远程命令与改写的逐行进度：必须在命令发出之前挂上监听，
// 否则 fetch 的头几行进度可能在 promise 落地前就到了却无人接收
let cancelProgress: (() => void) | undefined;
onMounted(async () => {
  cancelProgress = await writes.watchProgress();
});
onBeforeUnmount(() => {
  window.removeEventListener("keydown", onKeyDown);
  document.removeEventListener("contextmenu", onContextMenu);
  autoFetch.stop();
  cancelProgress?.();
});

// 切换仓库时把写状态收口：上个仓库的冲突列表、还原点、远程进度条都是上个仓库的快照，
// 挂到新仓库上会误导（中断态 banner 会拿旧仓库的冲突数说事）。换完清掉再按新仓库重读。
// 首次打开仓库（从 null 变成 id）也要触发 loadAll——否则冲突从不加载，hasConflicts 一直读 []。
watch(
  () => repos.currentId,
  () => {
    writes.clearForRepo();
    void writes.loadAll();
  },
  { immediate: true },
);

// 写操作一失败就把底部命令日志弹开：右上角的 toast 几秒就消失，而"为什么失败"要看
// 完整的 `git …` 和它的 stderr。设置页没有这块抽屉（它整个不渲染），所以那里不开。
watch(
  () => writes.error,
  (err) => {
    if (err && !inSettings.value) gitLogOpen.value = true;
  },
);

// 全局错误边界：捕获组件树里未被 try/catch 接住的异常，渲染兜底 UI 而非白屏。
// 已经被各 store 的 wrapError() 处理的错误不会走到这里——只有 Vue 渲染、
// 生命周期钩子或未经包裹的同步异常才会触发。
const fatalError = ref<string | null>(null);
onErrorCaptured((err: unknown, _instance: ComponentPublicInstance | null, info: string) => {
  console.error("[Git Tidy] 渲染异常：", err, info);
  fatalError.value = err instanceof Error ? err.message : String(err);
  return false;
});
</script>

<template>
  <n-config-provider :locale="zhCN" :date-locale="dateZhCN" :theme-overrides="themeOverrides" :theme="activeTheme">
    <n-dialog-provider>
      <n-message-provider>
        <!-- 全局错误兜底：errorCaptured 捕获异常后替换整个内容区 -->
        <div v-if="fatalError" class="fatal-error" role="alert" aria-live="assertive">
          <p class="fatal-error__title">页面渲染遇到意外错误</p>
          <p class="fatal-error__msg">{{ fatalError }}</p>
          <n-button size="small" @click="fatalError = null">重试</n-button>
        </div>
        <div class="app" v-else>
          <!-- 全宽顶栏：品牌 + 导航页签 + 仓库上下文 + 引用按钮 -->
          <!-- deep：顶栏几乎被子元素铺满，裸属性只认顶栏自身那几个像素；deep 让任意非可点击
               子元素（空白区、文字、图标）都能起拖。按钮/输入框仍由 Tauri 的规则自动阻断。 -->
          <header class="toolbar" data-tauri-drag-region="deep">
            <!-- 品牌 -->
            <!-- 这里的文字有"点击关闭当前仓库"，而 span 不算可点击元素，必须显式禁用拖拽 -->
            <div class="brand" data-tauri-drag-region="false">
              <span class="brand-name" :title="inSettings ? undefined : '点击关闭当前仓库'" @click="onBrandClick">Git Tidy</span>
            </div>

            <!-- 导航页签（带图标）：设置页隐藏，让位给整页设置 -->
            <nav v-if="!inSettings" class="nav" aria-label="主导航">
              <button
                v-for="item in NAV_PRIMARY"
                :key="item.name"
                class="nav-item"
                :class="{
                  active: activeTab === item.name,
                  disabled: item.needsWorktree && !commitTabEnabled,
                }"
                :disabled="item.needsWorktree && !commitTabEnabled"
                :aria-current="activeTab === item.name ? 'page' : undefined"
                @click="go(item.name)"
              >
                <n-icon :component="item.icon" size="16" />
                <span>{{ item.label }}</span>
              </button>

              <n-dropdown trigger="click" :options="moreOptions" @select="go">
                <button
                  class="nav-item"
                  :class="{ active: !!activeInMore }"
                  :aria-current="activeInMore ? 'page' : undefined"
                  title="其余页面"
                >
                  <n-icon :component="activeInMore ? activeInMore.icon : DotsIcon" size="16" />
                  <span>{{ activeInMore ? activeInMore.label : "更多" }}</span>
                </button>
              </n-dropdown>
            </nav>

            <!-- 仓库上下文 -->
            <div v-if="!inSettings && repoName" class="context">
              <span class="repo">{{ repoName }}</span>
              <n-icon :component="GitBranchIcon" size="14" class="branch-icon" />
              <span class="branch">{{ branchName }}</span>
              <span v-if="repos.workingFiles.length" class="changes">{{ repos.workingFiles.length }} 待提交</span>
            </div>
            <div v-else-if="!inSettings" class="context empty">还没有打开仓库</div>
            <div v-else class="toolbar-fill" />

            <!-- 右侧动作：设置页自带主题控制，同步动作也与设置无关 -->
            <n-dropdown v-if="!inSettings" :options="themeOptions" trigger="click" @select="onThemeSelect">
              <button class="theme-btn" :title="'主题：' + themeLabel" aria-label="切换主题">
                <n-icon :component="THEME_ICONS[themeMode]" size="16" />
              </button>
            </n-dropdown>
            <SyncActions v-if="!inSettings" />

            <!-- 诊断：Git 命令日志开关（与底部抽屉同一个状态） -->
            <button
              v-if="!inSettings"
              class="theme-btn"
              :class="{ active: gitLogOpen }"
              title="Git 命令日志（Ctrl+`）"
              aria-label="Git 命令日志"
              @click="gitLogOpen = !gitLogOpen"
            >
              <n-icon :component="TerminalIcon" size="16" />
            </button>

            <!-- 自绘窗口控制按钮 -->
            <div class="win-controls">
              <button class="win-btn" title="最小化" aria-label="最小化" @click="winMinimize">
                <n-icon :component="MinusIcon" size="14" />
              </button>
              <button class="win-btn" :title="isMaximized ? '还原' : '最大化'" :aria-label="isMaximized ? '还原' : '最大化'" @click="winToggleMax">
                <n-icon :component="isMaximized ? RestoreIcon : MaxIcon" size="13" />
              </button>
              <button class="win-btn win-close" title="关闭" aria-label="关闭" @click="winClose">
                <n-icon :component="CloseWinIcon" size="14" />
              </button>
            </div>
          </header>

          <!-- 下方：侧栏 + 主区 -->
          <div class="body">
            <!-- 侧栏用 v-show：设置页只是盖住它，回来时仓库筛选与分支展开状态还在 -->
            <aside v-show="!inSettings" class="sider-wrap">
              <repo-sidebar @open-settings="openSettings" @open-add-repo="addRepoVisible = true" @open-new-branch="newBranchVisible = true" @open-branch-manager="$router.push({ name: 'branches' })" />
            </aside>

            <main class="main-area">
              <!-- 中断态提示（冲突解决页自己有顶栏，那里不再重复一条） -->
              <n-alert
                v-if="!inSettings && repos.interrupted && route.name !== 'conflicts'"
                class="banner interrupt"
                type="warning"
                :title="interruptTitle"
                :closable="false"
              >
                <div>{{ interruptExit }}</div>
                <div class="muted">
                  {{ writes.hasConflicts
                    ? `还有 ${writes.conflicts.length} 个冲突文件待解决。`
                    : "没有待解决的冲突。" }}
                </div>
                <n-space size="small" style="margin-top: 6px">
                  <n-button
                    v-if="writes.hasConflicts"
                    size="small"
                    type="primary"
                    @click="router.push({ name: 'conflicts' })"
                  >
                    解决冲突（{{ writes.conflicts.length }}）
                  </n-button>
                  <n-button v-if="!writes.hasConflicts" size="small" type="primary" :loading="writes.busy" @click="writes.continueOperation(null)">续跑收尾</n-button>
                  <n-button size="small" type="warning" :loading="writes.busy" @click="writes.abort()">一键退回</n-button>
                  <n-button size="small" :loading="repos.loading" @click="repos.refreshAll()">重读一次</n-button>
                </n-space>
              </n-alert>

              <div v-if="!inSettings && repos.progress" class="banner">
                <div class="banner-title">下载中：{{ repos.progress.url }}</div>
                <n-progress type="line" :percentage="repos.progress.percent" :indeterminate="repos.progress.percent === 0" processing show-indicator />
                <div class="muted">{{ repos.progress.phase }}</div>
              </div>

              <div v-if="!inSettings && updateNotice" class="banner">
                <n-alert type="info" :closable="true" @close="dismissUpdate">
                  <div class="banner-title">发现新版本 v{{ updateNotice.latest?.version }}（当前 v{{ updateNotice.current }}）</div>
                  <n-space size="small">
                    <span class="muted">{{ updateNotice.latest?.name }}</span>
                    <n-button size="small" type="primary" @click="openUpdatePage">去看看</n-button>
                    <n-button size="small" quaternary @click="ignoreUpdate">忽略此版本</n-button>
                  </n-space>
                </n-alert>
              </div>

              <n-alert v-if="!inSettings && repos.error" class="banner" type="error" :title="repos.error.message" closable @close="closeError">
                <div>错误码：{{ repos.error.code }}</div>
                <pre v-if="repos.error.detail" class="raw-output">{{ repos.error.detail }}</pre>
              </n-alert>

              <div class="content" :class="{ 'content-settings': inSettings }">
                <router-view />
              </div>
            </main>
          </div>

          <!-- 底部抽屉：只在打开时挂载，收起时不轮询、不占高度 -->
          <git-log-drawer v-if="!inSettings && gitLogOpen" @close="gitLogOpen = false" />

        </div>

        <add-repo-modal v-model:show="addRepoVisible" />
        <new-branch-modal v-model:show="newBranchVisible" />
      </n-message-provider>
    </n-dialog-provider>
  </n-config-provider>
</template>

<style scoped>
.app {
  display: flex;
  flex-direction: column;
  height: 100vh;
  background: var(--surface-app);
  color: var(--text-1);
}

/* ---- 全宽顶栏 ---- */
.toolbar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
  height: 40px;
  padding: 0 12px;
  background: var(--surface);
  border-bottom: 1px solid var(--border);
  z-index: 10;
}

/* 品牌 */
.brand {
  display: flex;
  align-items: center;
  flex: none;
  gap: 6px;
}
.theme-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 28px;
  height: 28px;
  border: 0;
  border-radius: 6px;
  background: none;
  color: var(--text-2);
  cursor: pointer;
  transition: all 120ms ease;
}
.theme-btn:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

/* 开关型按钮（现在只有 Git 日志）：打开时用强调色标出 */
.theme-btn.active {
  color: var(--accent);
  background: var(--surface-hover);
}

/* 自绘窗口控制按钮：Windows 风格的平铺按钮 */
.win-controls {
  display: flex;
  align-items: center;
  flex: none;
  margin-left: 4px;
}

.win-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 28px;
  border: 0;
  background: none;
  color: var(--text-2);
  cursor: pointer;
  transition: background 80ms ease, color 80ms ease;
}

.win-btn:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

.win-btn:active {
  background: var(--surface-sunken);
}

/* 关闭按钮 hover 变红：Windows 的通行做法 */
.win-close:hover {
  background: #e81123;
  color: #fff;
}

.win-close:active {
  background: #c50f1f;
  color: #fff;
}
.brand-name {
  font-size: 14px;
  font-weight: 700;
  color: var(--accent);
  white-space: nowrap;
}

/* 导航页签 */
.nav {
  display: flex;
  align-items: center;
  gap: 2px;
  flex: none;
}

.nav-item {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 4px 10px;
  border: 0;
  border-radius: 6px;
  background: none;
  color: var(--text-2);
  font-family: inherit;
  font-size: 13px;
  cursor: pointer;
  transition: all 120ms ease;
}

.nav-item:hover {
  background: var(--surface-hover);
  color: var(--text-1);
}

.nav-item.active {
  color: var(--accent);
  font-weight: 600;
}

.nav-item.disabled,
.nav-item:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

/* 仓库上下文 */
.context {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 1;
  min-width: 0;
  padding-left: 16px;
  margin-left: 8px;
  border-left: 1px solid var(--border);
  font-size: 12px;
  color: var(--text-2);
}

.context .repo {
  font-weight: 600;
  color: var(--text-1);
  white-space: nowrap;
}

.context .branch-icon {
  opacity: 0.5;
}

.context .branch {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.context .changes {
  flex: none;
  white-space: nowrap;
  padding: 0 6px;
  border-radius: 9px;
  font-size: 11px;
  line-height: 16px;
  color: var(--warn-text);
  background: var(--warn-bg);
}

.context.empty {
  opacity: 0.5;
  font-style: italic;
}

/* 设置页没有导航与仓库上下文，用占位把窗口控制按钮推到右侧 */
.toolbar-fill {
  flex: 1;
  min-width: 0;
}

/* ---- 窄窗口自适应 ---- */

/* 中等窗口：藏掉导航文字，只留图标，腾出空间给仓库上下文 */
@media (max-width: 960px) {
  .nav-item span {
    display: none;
  }
}

/* 更窄：仓库上下文里的"待提交"计数也藏掉，把空间留给仓库名 */
@media (max-width: 760px) {
  .context .changes {
    display: none;
  }
}

/* 下方布局 */
.body {
  flex: 1;
  min-height: 0;
  display: flex;
  overflow: hidden;
}

.sider-wrap {
  flex: none;
  width: 280px;
  border-right: 1px solid var(--border);
  overflow: hidden;
}

.main-area {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

/* 提示横幅 */
.banner {
  margin: 12px 16px 0;
}
.banner.interrupt { flex: none; }
.banner-title { font-size: 12px; margin-bottom: 6px; }

.content {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 12px 16px 16px;
}

/* 设置页自己管理滚动，不留内边距，避免双层滚动条 */
.content-settings {
  padding: 0;
  overflow: hidden;
}

.muted { font-size: 11px; opacity: 0.7; }
.raw-output { margin: 8px 0 0; white-space: pre-wrap; font-size: 12px; opacity: 0.8; }

.fatal-error {
  max-width: 480px;
  margin: 80px auto;
  padding: 24px;
  text-align: center;
}
.fatal-error__title { font-size: 16px; font-weight: 600; margin: 0 0 8px; }
.fatal-error__msg { font-size: 13px; opacity: 0.7; margin: 0 0 16px; word-break: break-word; }
</style>
