import { call } from "@/api/client";

/**
 * 用外部编辑器打开仓库内文件（行、列从 1 开始，可省略）。
 * 命令模板来自设置 → 外部工具；返回打开文件的绝对路径。
 */
export function openFileInEditor(repoId: number, path: string, line?: number, col?: number) {
  return call<string>("editor_open_file", {
    id: repoId,
    path,
    line: line ?? null,
    col: col ?? null,
  });
}

/**
 * 用 `git mergetool --no-prompt` 打开一个冲突文件。
 * 合并工具是独立窗口：调用会等到它关闭后才返回，回来后需要重读冲突与工作区。
 */
export function runMergetool(repoId: number, path: string) {
  return call<void>("mergetool_run", { id: repoId, path });
}
