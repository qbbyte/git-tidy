import { call } from "@/api/client";
import type { Change, Diff } from "@/api/detail";

export interface CompareSummary {
  changes: Change[];
  totalChanges: number;
  addedTotal: number;
  deletedTotal: number;
}

export function compareChanges(repoId: number, from: string, to: string) {
  return call<CompareSummary>("compare_changes", { id: repoId, from, to });
}

export function compareFileDiff(
  repoId: number,
  from: string,
  to: string,
  path: string,
  oldPath: string | null = null,
  ignoreWhiteSpace = false,
) {
  return call<Diff>("compare_file_diff", {
    id: repoId,
    from,
    to,
    path,
    oldPath,
    ignoreWhiteSpace,
  });
}

export function rangeDiff(
  repoId: number,
  oldRange: string,
  newRange: string,
  ignoreWhiteSpace = false,
) {
  return call<string>("range_diff", {
    id: repoId,
    oldRange,
    newRange,
    ignoreWhiteSpace,
  });
}
