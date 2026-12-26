import { call } from "@/api/client";

export interface ForgeUrls {
  host: string | null;
  commit: string | null;
  branch: string | null;
  compare: string | null;
}

export interface ForgeQuery {
  sha?: string;
  branch?: string;
  from?: string;
  to?: string;
}

export function forgeUrls(repoId: number, query: ForgeQuery) {
  return call<ForgeUrls>("forge_urls", { id: repoId, ...query });
}
