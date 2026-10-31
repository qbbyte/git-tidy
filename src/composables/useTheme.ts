import { computed, onBeforeUnmount, ref, watch, type Ref } from "vue";
import type { ThemeMode } from "@/api/prefs";
import { applyPalette, type PaletteName } from "@/styles/tokens";

/**
 * 主题管理：四档（跟随系统 / 月之亮面 / 月之暗面 / 羊皮纸）。
 *
 * - `mode`：用户选择的主题偏好（由 prefs 持久化）
 * - `isDark`：最终解析出来是不是暗色——App.vue 拿它决定 Naive UI 用不用 darkTheme
 * - `palette`：最终铺哪一档 token。羊皮纸走的是 Naive 的**亮色**主题，只有覆盖层不同，
 *   所以它 `isDark` 为 false、`palette` 为 "sepia"，两个不能互相替代
 *
 * 「跟随系统」时监听 `prefers-color-scheme`，系统切了暗色就跟着切。
 * 切换 CSS 变量在 `applyPalette()` 里做，Naive UI 的 darkTheme 在 App.vue 里给。
 */
export function useTheme(mode: Ref<ThemeMode>) {
  const systemDark = ref(false);

  function detectSystem() {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    systemDark.value = mq.matches;
    return mq;
  }

  const media = detectSystem();

  function onSystemChange(event: MediaQueryListEvent) {
    systemDark.value = event.matches;
  }

  const isDark = computed(() => {
    if (mode.value === "dark") return true;
    // 只有「跟随系统」会替用户决定暗色；亮面和羊皮纸都是亮底下的两档
    if (mode.value === "system") return systemDark.value;
    return false;
  });

  const palette = computed<PaletteName>(() => {
    if (mode.value === "sepia") return "sepia";
    return isDark.value ? "dark" : "light";
  });

  let started = false;

  function start() {
    if (started) return;
    started = true;
    media.addEventListener("change", onSystemChange);
  }

  function stop() {
    if (started) media.removeEventListener("change", onSystemChange);
    started = false;
  }

  function init() {
    start();
    applyPalette(palette.value);
  }

  // 包一层再调：watch 会把旧值和 onCleanup 一起传进来，直接写 `watch(palette, applyPalette)`
  // 就变成把一个字符串当 Document 用了
  watch(palette, (name) => applyPalette(name));
  onBeforeUnmount(stop);

  return { isDark, palette, init };
}

/** 四个档位的展示文案。顺序就是下拉与设置页里的顺序 */
export const THEME_LABELS: Record<ThemeMode, string> = {
  system: "跟随系统",
  light: "月之亮面",
  dark: "月之暗面",
  sepia: "羊皮纸",
};
