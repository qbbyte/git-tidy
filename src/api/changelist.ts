import { call } from "@/api/client";

export interface Changelist {
  id: number;
  name: string;
  active: boolean;
  files: string[];
}

export function changelistList(repoId: number) {
  return call<Changelist[]>("changelist_list", { id: repoId });
}

export function changelistCreate(repoId: number, name: string) {
  return call<Changelist[]>("changelist_create", { id: repoId, name });
}

export function changelistRename(repoId: number, listId: number, name: string) {
  return call<Changelist[]>("changelist_rename", { id: repoId, listId, name });
}

export function changelistDelete(repoId: number, listId: number) {
  return call<Changelist[]>("changelist_delete", { id: repoId, listId });
}

export function changelistAssign(repoId: number, paths: string[], listId: number | null) {
  return call<Changelist[]>("changelist_assign", { id: repoId, paths, listId });
}

export function changelistSetActive(repoId: number, listId: number) {
  return call<Changelist[]>("changelist_set_active", { id: repoId, listId });
}
