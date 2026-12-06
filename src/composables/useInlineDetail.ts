import { computed, ref, shallowRef } from "vue";
import { GitTidyError, wrapError } from "@/api/client";
import { fetchDetail, type Change, type Detail } from "@/api/detail";

/**
 * 行内展开用的提交改动清单。
 *
 * 和 `stores/detail.ts` 分开：右边那一栏是"当前选中的一条"，同一时刻只有一份；
 * 行内展开是"我在列表里就地看一眼改了什么"，和右侧选中可以不是同一条，也不必
 * 因为右侧换了选中就跟着变。两者共用 `commit_detail` 这个命令，各取各的。
 *
 * 一次只展开一行：两行同时展开会把列表撑得很长，而且图的偏移计算也只需要处理
 * 一个缺口——多行展开的收益远不抵这个复杂度。
 */
export function useInlineDetail() {
  const sha = ref<string | null>(null);
  const detail = shallowRef<Detail | null>(null);
  const loading = ref(false);
  const error = ref<GitTidyError | null>(null);
  let seq = 0;

  const changes = computed<Change[]>(() => detail.value?.changes ?? []);

  function close() {
    ++seq;
    sha.value = null;
    detail.value = null;
    error.value = null;
    loading.value = false;
  }

  async function toggle(repoId: number, commitSha: string) {
    if (sha.value === commitSha) {
      close();
      return;
    }
    const mine = ++seq;
    sha.value = commitSha;
    detail.value = null;
    error.value = null;
    loading.value = true;
    try {
      const got = await fetchDetail(repoId, commitSha);
      // 期间又点了别的行：这一份晚到了，不能盖回去
      if (mine !== seq) return;
      detail.value = got;
    } catch (err) {
      if (mine !== seq) return;
      error.value = wrapError(err);
    } finally {
      if (mine === seq) loading.value = false;
    }
  }

  return { sha, detail, changes, loading, error, toggle, close };
}
