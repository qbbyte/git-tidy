import { call } from "@/api/client";

/** git grep 的搜索范围，与 Rust 侧 git/grep.rs 的 GrepScope 对应（serde lowercase）。 */
export type GrepScope = "worktree" | "index" | "rev";

/** 文件内一条命中，对应 Rust 侧 git/grep.rs 的 GrepLine。 */
export interface GrepLine {
  line: number;
  column: number;
  text: string;
}

/** 一个文件的所有命中，对应 Rust 侧 git/grep.rs 的 GrepFile。 */
export interface GrepFile {
  path: string;
  hits: GrepLine[];
}

/** git grep 的结果，对应 Rust 侧 git/grep.rs 的 GrepResult。 */
export interface GrepResult {
  files: GrepFile[];
  /** 命中超过上限被截断：前端应提示“结果过多，已省略部分” */
  truncated: boolean;
}

export interface GrepQuery {
  pattern: string;
  ignoreCase?: boolean;
  /** 字面量匹配（-F），默认按正则（与 git grep 一致） */
  fixed?: boolean;
  scope?: GrepScope;
  /** scope === "rev" 时填提交引用，否则忽略 */
  rev?: string;
  /** pathspec 过滤（如 *.rs），可选 */
  pathFilter?: string;
}

/** 在仓库里搜代码内容，对应 Rust 侧 commands/grep.rs 的 grep_search。 */
export function grepSearch(repoId: number, query: GrepQuery) {
  return call<GrepResult>("grep_search", {
    id: repoId,
    pattern: query.pattern,
    ignoreCase: query.ignoreCase ?? false,
    fixed: query.fixed ?? false,
    scope: query.scope ?? "worktree",
    rev: query.rev,
    pathFilter: query.pathFilter,
  });
}
