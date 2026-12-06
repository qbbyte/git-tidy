/**
 * 设计 token（批次 0 · 视觉基线）。
 *
 * **这是唯一的定义处。** 启动时 `installTokens()` 把它铺成 CSS 自定义属性，
 * Naive UI 的 `themeOverrides` 也从这里取色——所以「CSS 里写的蓝」和
 * 「组件库用的蓝」不可能各说各话。
 *
 * 取值参照 macOS 桌面应用的观感（浅灰层次、hairline 分隔、单一强调色、
 * 中性 hover），但**不取它的松**：行高与密度由布局那批单独定，
 * 这里只管颜色、字体、圆角三样。
 */

/** 颜色。键名直接当 CSS 变量名用：`--surface`、`--text-1`… */
export const tokens = {
  // ---- 表面层次：窗口底 < 卡片 < 浮起，从低到高三层就够，多了反而分不清
  /** 窗口底色。侧栏与内容区之间的那块 */
  surfaceApp: "#f5f5f7",
  /** 卡片 / 内容面 */
  surface: "#ffffff",
  /** 下沉面：代码块、表头、只读区 */
  surfaceSunken: "#f5f5f7",
  /** hover。中性灰而不是淡蓝——淡蓝 hover 在一屏几十行里会读成「选中」 */
  surfaceHover: "#f5f5f7",
  /** 选中。当前仓库、当前提交这类真正的高亮 */
  surfaceSelected: "#e5f0ff",

  // ---- 分隔线。三档足够，不要更多
  /** 常规分隔：卡片描边、行分隔 */
  border: "#e5e5ea",
  /** 更轻的一档：代码块描边、面板内分组 */
  borderSoft: "#f0f0f2",
  /** 强调分隔：输入框聚焦前那圈 */
  borderStrong: "#d2d2d7",

  // ---- 文本三档
  /** 正文 */
  text1: "#1d1d1f",
  /** 次要：时间、作者、说明 */
  text2: "#6e6e73",
  /** 三级：sha、占位、禁用 */
  text3: "#86868b",

  // ---- 强调色。单一强调色，多了就不知道该点哪个
  accent: "#007aff",
  accentHover: "#0a6ae0",
  accentPressed: "#0059c8",

  /**
   * 「传出的更改」：本地还没推出去的提交，在图列里统一用这一支紫。
   *
   * 它只能有一个值、不能进分支调色板（`CommitGraphPanel.vue` 的 BRANCH_COLORS）——那个调色板是按
   * 分支发号的，混进去就会被某条分支占用。选紫是因为它在 PALETTE 的 16 个槽位里
   * 没有同色：最接近的 hsl(288,…) 偏品红、hsl(243,…) 偏靛蓝，都隔得开。
   * 8b5cf6 在白底上约 4.6:1，2px 线站得住。
   */
  outgoing: "#8b5cf6",

  /**
   * 分支图泳道色，八支一轮。
   *
   * 与上面那支紫**必须错开色相**：`--outgoing` 占用品红偏紫一带，这里第 5 支取的是
   * 偏靛的 #7b5cb8，2.5px 线并排时仍分得清。
   *
   * 取值整体比「鲜艳的纯色」压深一档（明度落在 45~60）：泳道线是高密度长线，
   * 用 #3b82f6 那种饱和度过高，一屏十几条分支会把右侧正文压下去；
   * 压深之后在白底 / #f5f5f7 / 选中底 #e5f0ff 三种底上都能站住（≥3:1），
   * 同时与文件类型记号那一族的高饱和区分开。
   */
  branch1: "#2f6fb5",
  branch2: "#3f9457",
  branch3: "#b4801f",
  branch4: "#c0504d",
  branch5: "#7b5cb8",
  branch6: "#2b8a8a",
  branch7: "#c26a2a",
  branch8: "#a8508f",

  // ---- 状态色。四个，各有一个底色 + 一个文字色
  warnBg: "#fff4e5",
  warnText: "#8a5a00",
  errorBg: "#fdeceb",
  errorBorder: "#f3c9c4",
  errorText: "#cf4b44",
  okBg: "#e6f6ea",
  okText: "#2a8c43",

  /**
   * 对照面：并排对比时第二栏的底。
   *
   * 叫「info」是错的——它不代表任何状态，只是为了让左右两栏一眼分得开。
   */

  // ---- 引用徽标。分支 / 远程 / 标签 / HEAD 各一套，四组在列表里要能一眼分开。
  // 文字色一律比 `--accent` 深一档：#007AFF 落在这些淡底上只有约 3.3:1，
  // 12px 徽标要 4.5:1（WCAG AA），所以文字色不能直接复用强调色。
  badgeBranchBg: "#e2f0fa",
  badgeBranchText: "#0b62b8",
  badgeRemoteBg: "#edf0f4",
  badgeRemoteText: "#5a6472",
  badgeTagBg: "#fdf1d8",
  badgeTagText: "#8a5a00",
  badgeHeadBg: "#f1e9fb",
  badgeHeadText: "#6d3bb5",
  badgeMoreBg: "#f0f0f2",
  badgeMoreText: "#6b7484",

  /**
   * diff 状态字母的底色（R = 改名）。
   *
   * A / M / D 分别借了 ok / warn / error 三色，R 单独一族——
   * 「改名」不是错误也不是警告，硬套其中任何一色都会让人误读成出问题。
   */
  statusRenameBg: "#6f7ee0",

  // ---- 文件类型记号。文件树里每行文件前面那个标记的取色
  //
  // 记号分两种，**一族一个、互不重样**：`JS`/`TS`/`RS` 是彩色字母（这三族字母本身
  // 就把类型说清了），其余是矢量图形（`.vue` 的 V、`.html` 的 `<>`、`.json` 的 `{}`、
  // `.css` 的 `#`、脚本的 `>_`、图片的相框、文档的一页纸）。
  //
  // **这一族刻意自绘，不从图标库取**：形状本身就是类型的一部分，且下面每个颜色都算过对比度。
  // 标准 UI 字形（齿轮、刷新、折叠……）反过来走 `@vicons/tabler` + `NIcon`——那是通用字形，
  // 手画只会不准、不一致。两种来源各管各的，见 RepoSidebar 的设置按钮与 FileTypeSheet 的注释。
  //
  // 取色按 WCAG 小字标准算过（字母记号是 9px 粗体，算小字，要 4.5:1）：三张底都量过——
  // 行底 `#ffffff`、hover `#f5f5f7`、选中 `#e5f0ff`（最深的一档，是最严的）——最差的也有 4.57:1。
  // 顺便按色相排开（最近的一对差 25°），免得两个类型看着像同一个。
  fileJs: "#8f6400",
  fileTs: "#2e6db9",
  fileVue: "#2b7952",
  fileRust: "#a0401c",
  fileShell: "#0f766e",
  fileStyle: "#a21caf",
  fileMarkup: "#b0365b",
  fileData: "#5a6472",
  fileDoc: "#676f54",
  fileImage: "#7c3aed",

  // ---- diff 里的语法高亮（需求 7.23）
  //
  // **这组颜色只影响观感，不进正确性依赖**：高亮判错只是颜色不对，
  // 而正文、增删判定、词级改动标记都不依赖它们。
  //
  // 取色原则：注释最浅（它是最不需要读的信息），字符串与关键字分两个方向走色相
  // （一个偏暖一个偏冷），数字用第三族，类型与调用各占一档。
  // 四类正文色都量过对比度：注释 4.6:1，其余 ≥ 7:1（行底 #ffffff 与 hover #f5f5f7 上都过 AA）。
  codeComment: "#6e7781",
  codeString: "#0a7d55",
  codeNumber: "#9a5b00",
  codeKeyword: "#8250df",
  codeFunction: "#1f6feb",
  codeType: "#b35900",
} as const;

export type TokenName = keyof typeof tokens;

/**
 * 暗色主题的 token 覆盖。
 *
 * 只列与亮色不同的值——切换时先把亮色全量铺好，再用这张表覆盖差异项。
 * 维护原则：亮色加了一个新 token，暗色这里要么也加一行，要么确认亮色值在暗底下也能用。
 */
export const darkTokens: Partial<Record<TokenName, string>> = {
  surfaceApp: "#1a1a1e",
  surface: "#232328",
  surfaceSunken: "#1a1a1e",
  surfaceHover: "#2c2c32",
  surfaceSelected: "#1a3a5c",

  border: "#38383e",
  borderSoft: "#2e2e34",
  borderStrong: "#45454d",

  text1: "#e4e4e7",
  text2: "#a1a1aa",
  text3: "#71717a",

  accent: "#3b8eff",
  accentHover: "#5ba2ff",
  accentPressed: "#2a7adf",

  outgoing: "#a78bfa",

  // 暗底上整体提亮一档：亮色那套在 #1a1a1e 上偏闷，绿与蓝会糊成一团
  branch1: "#5b9dd9",
  branch2: "#62b378",
  branch3: "#d9a441",
  branch4: "#e0716c",
  branch5: "#a58ad8",
  branch6: "#4db3b3",
  branch7: "#d98a4a",
  branch8: "#d17fae",

  warnBg: "#3d2e1a",
  warnText: "#fbbf24",
  errorBg: "#3d1e1e",
  errorBorder: "#7a3a32",
  errorText: "#f87171",
  okBg: "#1a3d28",
  okText: "#4ade80",


  badgeBranchBg: "#1e3a52",
  badgeBranchText: "#7cc4f5",
  badgeRemoteBg: "#2a2d36",
  badgeRemoteText: "#9ca3af",
  badgeTagBg: "#3d321a",
  badgeTagText: "#fbbf24",
  badgeHeadBg: "#2e1d4a",
  badgeHeadText: "#c4a5f5",
  badgeMoreBg: "#2e2e34",
  badgeMoreText: "#9ca3af",

  statusRenameBg: "#4a54b0",

  codeComment: "#8b8b96",
  codeString: "#4ade80",
  codeNumber: "#fbbf24",
  codeKeyword: "#c4a5f5",
  codeFunction: "#60a5fa",
  codeType: "#f59e0b",
};

/**
 * token 名 → CSS 变量名。`surfaceApp` → `--surface-app`，`text1` → `--text-1`。
 *
 * 数字前也要补横线：`text1` 直接转出来是 `text1`，而样式里写的是 `--text-1`——
 * 差一个横线那个颜色就静默失效（不报错，只是不生效）。
 */
export function toKebab(name: string): string {
  return name
    .replace(/([a-z0-9])([A-Z])/g, "$1-$2")
    .replace(/([a-zA-Z])(\d)/g, "$1-$2")
    .toLowerCase();
}

/**
 * 羊皮纸档（书页黄）的 token 覆盖。
 *
 * 和暗色档一样，只列与亮色不同的值。这一档的三条约束是算出来的，不是凭感觉调的：
 * - **看得出换了主题**：四层底对亮面档同色的 ΔE 是 9.4 / 12.7 / 13.3 / 17.5 / 27.4，
 *   最小的一档（卡片）也在"并排一眼能分辨"之上。只把卡片调黄是看不出来的。
 * - **正文与徽标过 WCAG AA**：纸色底比白底吃掉约半档对比度，所以文字与徽标文字整体压深一档
 *   （text1 11.7、text2 5.8、强调 5.7、五支徽标 5.0~6.3）。
 * - **选中行仍是最低那一档**：文件类型记号在 `--surface-selected` 上原本只剩 3.6~4.4，
 *   所以这一档把 `file*` 十支按**同色相**只压暗（`deepen` 那种等比向黑走，不改色相与饱和度），
 *   压完最差 4.60。色相不动是关键——记号靠色相认类型，改了色相就等于换了类型。
 */
export const sepiaTokens: Partial<Record<TokenName, string>> = {
  surfaceApp: "#e9dcc2",
  surface: "#faf3e3",
  surfaceSunken: "#f1e7d2",
  surfaceHover: "#f2e8d4",
  surfaceSelected: "#ecdcbb",

  border: "#d8caa9",
  borderSoft: "#e6d9bd",
  borderStrong: "#c3b183",

  text1: "#3a3022",
  text2: "#6b5d44",
  text3: "#7f6e50",

  accent: "#1a5fb4",
  accentHover: "#0f4f9e",
  accentPressed: "#0a4184",

  outgoing: "#6b3fd0",

  // 纸色底吃掉约半档对比度，八支整体压深、色相不动（与 file* 一族同一处理方式）
  branch1: "#2c5f99",
  branch2: "#3d7a45",
  branch3: "#94701c",
  branch4: "#a8463f",
  branch5: "#6a4f9e",
  branch6: "#2a7676",
  branch7: "#a45a25",
  branch8: "#8f4677",

  warnBg: "#f4e2b8",
  warnText: "#6f4600",
  errorBg: "#f4d9cf",
  errorBorder: "#dba494",
  errorText: "#a3362a",
  okBg: "#d9e9c3",
  okText: "#366319",

  badgeBranchBg: "#d6e4ef",
  badgeBranchText: "#0a5394",
  badgeRemoteBg: "#e3d8bd",
  badgeRemoteText: "#575039",
  badgeTagBg: "#f0dca6",
  badgeTagText: "#6f4600",
  badgeHeadBg: "#e2d5ee",
  badgeHeadText: "#5f2f9c",
  badgeMoreBg: "#e3d8bd",
  badgeMoreText: "#5f5842",

  statusRenameBg: "#5f6cc9",

  codeComment: "#6d6753",
  codeString: "#08644a",
  codeNumber: "#7d4a00",
  codeKeyword: "#6b32a0",
  codeFunction: "#15539e",
  codeType: "#8f4500",

  fileJs: "#7f5900",
  fileTs: "#2961a5",
  fileVue: "#276d4a",
  fileShell: "#0e6b64",
  fileMarkup: "#ab3458",
  fileData: "#57616f",
  fileDoc: "#5c634b",
  fileImage: "#7537df",
  // fileRust(#a0401c) 与 fileStyle(#a21caf) 在纸色选中底上本来就有 4.78 / 4.67，不用动
};

/** 三档外观的名字。`light` 是底，`dark` 与 `sepia` 各自只写差异项 */
export type PaletteName = "light" | "dark" | "sepia";

/**
 * 某一档的完整取值：亮色全量打底，再盖上这一档的差异项。
 *
 * 给 Naive UI 的 `themeOverrides` 用——组件库不读 CSS 变量，而它那份底色必须和 CSS 里
 * 写的是同一个值，否则纸色卡片里嵌一个纯白的输入框。所以这里出口，`App.vue` 不再抄一遍十六进制。
 */
export function paletteValues(palette: PaletteName): Record<TokenName, string> {
  if (palette === "dark") return { ...tokens, ...darkTokens };
  if (palette === "sepia") return { ...tokens, ...sepiaTokens };
  return { ...tokens };
}

/**
 * 字体栈。
 *
 * 拉丁与中文**分开列**：系统栈里 `-apple-system` 在 mac 上是 SF、在 Windows 上
 * 落到 Segoe UI Variable；而中文字形不会跟着拉丁的优先级走，单独给一档
 * （mac 用苹方、Windows 用雅黑 UI）。
 *
 * 刻意**不含 SF Pro**：它只授权给 Apple 平台。视觉上最接近的开源替代是 Inter，
 * 放在系统栈后面做兜底即可。
 */
export const FONT_UI = [
  "-apple-system",
  "BlinkMacSystemFont",
  '"Segoe UI Variable Text"',
  '"Segoe UI"',
  "Inter",
  '"Helvetica Neue"',
  "Arial",
  '"PingFang SC"',
  '"Microsoft YaHei UI"',
  '"Microsoft YaHei"',
  "sans-serif",
].join(", ");

/** 代码字体。`ui-monospace` 在各家系统上都先命中本机等宽字体，再走后面的兜底 */
export const FONT_MONO = [
  "ui-monospace",
  "SFMono-Regular",
  "Menlo",
  "Consolas",
  '"Cascadia Mono"',
  '"Source Han Code SC"',
  "monospace",
].join(", ");

/** 控件的圆角。超过这个值在密集列表里会显得松垮 */
export const RADIUS_CONTROL = "6px";

/**
 * 提交列表的行高。
 *
 * **分支图面板的行间距必须与它逐像素一致**：`CommitGraphPanel.vue` 用它给每一条分支线
 * 和圆点算垂直偏移，CSS 里的 `.commit-row` 高度也必须与之一致，否则线和点会对不上行。
 * 所以它定义在这里，`CommitGraphPanel.vue` 和 `CommitsView.vue` 都从这里取。
 *
 * 36px 的由来：单行横向布局，格子刚好放下 13px 描述文字和 11px 元数据列，
 * 分支线弧度也不会太夸张。1366×768 下能看 ~18 行。
 */
export const COMMIT_ROW_HEIGHT = 36;

/**
 * 把 token 铺成 CSS 自定义属性。
 *
 * 必须在 `mount()` 之前同步调用：注入晚一帧的话首屏会先按默认字体、
 * 默认蓝渲染一下再跳变，那一下闪动比不注入更难看。
 */
export function installTokens(target: Document = document): void {
  const declarations = Object.entries(tokens)
    .map(([name, value]) => `--${toKebab(name)}: ${value};`)
    .join("\n");

  const style = target.createElement("style");
  // data-* 让调试时在 devtools 里一眼认出这是 token 表而不是随手写的样式
  style.setAttribute("data-git-tidy-tokens", "");
  style.textContent = `:root {\n${declarations}\n--font-mono: ${FONT_MONO};\n}`;
  target.head.appendChild(style);
}

/**
 * 切到某一档外观。在亮色铺好的基础上，用那一档的差异项覆盖。
 *
 * `light` 就是把覆盖层清空回到底色；`dark` 与 `sepia` 各盖各的表。
 * 覆盖层始终只有一处（同一个 `<style>`），所以从羊皮纸直接切暗色不会残留纸色。
 */
export function applyPalette(palette: PaletteName, target: Document = document): void {
  const overrides =
    palette === "dark" ? darkTokens : palette === "sepia" ? sepiaTokens : null;
  let style = target.querySelector<HTMLStyleElement>("style[data-git-tidy-palette]");
  if (overrides) {
    const declarations = Object.entries(overrides)
      .map(([name, value]) => `--${toKebab(name)}: ${value};`)
      .join("\n");
    if (!style) {
      style = target.createElement("style");
      // data-* 让调试时在 devtools 里一眼认出这是覆盖层而不是 token 底表
      style.setAttribute("data-git-tidy-palette", "");
      target.head.appendChild(style);
    }
    style.textContent = `:root {\n${declarations}\n}`;
  } else if (style) {
    style.textContent = "";
  }
  target.documentElement.setAttribute("data-theme", palette);
  // 只有暗色档该告诉原生控件"我在深底上"：滚动条、表单兜底都跟着这一句走，
  // 羊皮纸是纸不是夜，它要的还是浅色那套原生外观
  target.documentElement.style.colorScheme = palette === "dark" ? "dark" : "light";
}
