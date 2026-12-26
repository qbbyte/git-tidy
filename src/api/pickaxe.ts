import { call } from "@/api/client";
import type { Commit } from "@/api/commit";

export interface PickaxeHit extends Commit {
  files: string[];
}

export interface PickaxeResult {
  hits: PickaxeHit[];
  truncated: boolean;
}

export interface PickaxeQuery {
  pattern: string;
  /** 字面量匹配（-S），否则正则（-G） */
  fixed?: boolean;
  ignoreCase?: boolean;
  /** 提交范围，如 HEAD / main / a..b */
  rev?: string;
  pathFilter?: string;
}

export function pickaxeSearch(repoId: number, query: PickaxeQuery) {
  return call<PickaxeResult>("pickaxe_search", {
    id: repoId,
    pattern: query.pattern,
    ignoreCase: query.ignoreCase ?? false,
    fixed: query.fixed ?? false,
    rev: query.rev,
    pathFilter: query.pathFilter,
  });
}
