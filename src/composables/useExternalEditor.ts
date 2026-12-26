import { computed } from "vue";
import { useMessage } from "naive-ui";
import { openFileInEditor } from "@/api/tools";
import { wrapError } from "@/api/client";
import { usePrefsStore } from "@/stores/prefs";
import { useReposStore } from "@/stores/repos";

/**
 * 「在编辑器中打开」的公共入口。
 *
 * 可用性只看设置里有没有填编辑器命令（没填就不摆按钮，不去猜系统里装了哪个编辑器）；
 * 仓库 id 取当前仓库；失败弹一条 toast，不往全局错误横幅里塞——那东西一出现会一直挂着。
 */
export function useExternalEditor() {
  const prefs = usePrefsStore();
  const repos = useReposStore();
  const message = useMessage();

  const editorConfigured = computed(() => Boolean(prefs.prefs?.tools?.editor?.trim()));

  async function open(path: string, line?: number, col?: number): Promise<boolean> {
    const id = repos.currentId;
    if (id === null) return false;
    try {
      await openFileInEditor(id, path, line, col);
      return true;
    } catch (err) {
      message.error(wrapError(err).message);
      return false;
    }
  }

  return { editorConfigured, open };
}
