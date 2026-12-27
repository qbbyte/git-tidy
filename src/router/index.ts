import { createRouter, createWebHashHistory } from "vue-router";

/**
 * 用 hash 模式：Tauri 生产包走自定义协议加载本地文件，history 模式下深链刷新会命中
 * 不存在的资源路径。桌面端没有地址栏，用 hash 不损失任何体验。
 *
 * 仓库列表在常驻侧栏里，不再单独占一个路由——主区只保留 Fork 那两个页签。
 * 设置是独立子页面：入口是左下角齿轮与 Ctrl+,，进去后整个应用外壳让位给设置页。
 */
// 路由懒加载：每个页面打成独立 chunk，首屏只下载当前页的代码。
// 994KB 单包拆成多块后，初始加载量降到 ~400KB，其余页面按需加载。
export const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: "/", redirect: { name: "history" } },
    { path: "/history", name: "history", component: () => import("@/views/CommitsView.vue") },
    { path: "/files", name: "files", component: () => import("@/views/FilesView.vue") },
    { path: "/commit", name: "commit", component: () => import("@/views/CommitView.vue") },
    { path: "/report", name: "report", component: () => import("@/views/ReportView.vue") },
    { path: "/changelog", name: "changelog", component: () => import("@/views/ChangelogView.vue") },
    { path: "/branches", name: "branches", component: () => import("@/views/BranchesView.vue") },
    { path: "/grep", name: "grep", component: () => import("@/views/GrepView.vue") },
    { path: "/reflog", name: "reflog", component: () => import("@/views/ReflogView.vue") },
    { path: "/submodules", name: "submodules", component: () => import("@/views/SubmoduleView.vue") },
    { path: "/worktrees", name: "worktrees", component: () => import("@/views/WorktreeView.vue") },
    { path: "/compare", name: "compare", component: () => import("@/views/CompareView.vue") },
    // 上下文页：只在中断态 / 有冲突时进得来（`App.vue` 的中断横幅入口）
    { path: "/conflicts", name: "conflicts", component: () => import("@/views/ConflictView.vue") },
    { path: "/settings", name: "settings", component: () => import("@/views/SettingsView.vue") },
  ],
});
