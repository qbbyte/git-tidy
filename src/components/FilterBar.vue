<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { NButton, NDatePicker, NIcon, NInput, NPopover, NSelect } from "naive-ui";
import CloseIcon from "@vicons/tabler/es/X";
import SearchIcon from "@vicons/tabler/es/Search";
import PlusIcon from "@vicons/tabler/es/Plus";
import { filterIsEmpty, type CommitFilter } from "@/api/commit";
import type { Ref } from "@/api/refs";

/**
 * 历史页的筛选条（§7.7）——chip 式。
 *
 * 排布对齐 IDEA 的日志工具条：左边一个搜索框，右边是**已生效**的条件，一个条件一枚
 * chip、点叉即刻撤掉；再往右是「添加条件」与「清空」。
 *
 * 为什么从「一排输入框 + 一个筛选按钮」改成这个：
 * - 八个控件平铺时有一半是空着的（作者、路径、日期大部分时候不用），却一直占着宽度，
 *   真正的搜索框被挤到 190px；
 * - 条件生效之后原来看不出"到底筛了什么"——那时靠下面一行灰字回显，和输入框长得
 *   像两回事。现在条件就是 chip，撤哪一个、剩几个一目了然；
 * - 撤条件不该还要再点一次「筛选」。chip 上的叉是直接生效的。
 *
 * 草稿与生效分开：搜索框和「添加条件」里的输入仍然只改草稿，回车或点「筛选」才下发，
 * 不然每敲一个字符就要重取一次历史。
 */
const props = defineProps<{
  filter: CommitFilter;
  /** 仓库的引用，用来给 rev 范围做补全：分支名手打容易打错 */
  refs: Ref[];
  /** 规范里的 type 白名单，从提交表单那份规范来（需求 6.7 同一份尺子） */
  types: string[];
  busy: boolean;
}>();

const emit = defineEmits<{ apply: [CommitFilter]; clear: [] }>();

/** Ctrl+F 要聚焦的就是这个搜索框（需求 7.23）。外壳在 App.vue，按不到组件内部元素，
 *  所以把聚焦动作本身抛出去 */
const keywordInput = ref<InstanceType<typeof NInput> | null>(null);
defineExpose({
  focusSearch() {
    keywordInput.value?.focus();
  },
});

/** 下拉里的哨兵值：选它代表「所有分支（含远程）」，下发为 allBranches = true、不传 rev */
const ALL_BRANCHES = "__all__";
/** 选它代表「仅当前分支」：下发为 rev = HEAD，与不传 rev 等价，但算一个显式选择 */
const CURRENT_BRANCH = "HEAD";

/** 把 store 里的 filter 映射回下拉的值：显式 rev 优先，其次看 allBranches */
function revFromFilter(filter: CommitFilter): string {
  if (filter.rev) return filter.rev;
  return filter.allBranches ? ALL_BRANCHES : CURRENT_BRANCH;
}

/** 当前生效的视图（常驻下拉显示用）：显式 rev 优先，其次看 allBranches */
const viewValue = computed(() => revFromFilter(props.filter));
const author = ref<string>(props.filter.authors?.[0] ?? "");
const keyword = ref<string>(props.filter.grep?.[0] ?? "");
const path = ref<string>(props.filter.path ?? "");
const since = ref<number | null>(props.filter.since ? Date.parse(props.filter.since) : null);
const until = ref<number | null>(props.filter.until ? Date.parse(props.filter.until) : null);
const pickedTypes = ref<string[]>(props.filter.types ?? []);
const conformant = ref<"any" | "yes" | "no">(
  props.filter.conformant === undefined ? "any" : props.filter.conformant ? "yes" : "no",
);

/** store 里的条件被别处改掉（例如点了 chip 的叉）时，草稿要跟上，不然会显示旧值。
 *  store 总是整体替换 filter（commits.ts 的 applyFilter/clearFilter），浅 watch 就够 */
watch(
  () => props.filter,
  (next) => {
    author.value = next.authors?.[0] ?? "";
    keyword.value = next.grep?.[0] ?? "";
    path.value = next.path ?? "";
    since.value = next.since ? Date.parse(next.since) : null;
    until.value = next.until ? Date.parse(next.until) : null;
    pickedTypes.value = next.types ?? [];
    conformant.value = next.conformant === undefined ? "any" : next.conformant ? "yes" : "no";
  },
);

/**
 * 分支/标签补全。ref 名允许重名（本地 feat/x 与 origin/feat/x），所以带上来源前缀。
 * 远程跟踪分支也要能选到：后台抓取只更新 refs/remotes/*，要看别人新推的提交就得选它。
 */
const revOptions = computed(() => [
  { label: "所有分支（含远程）", value: ALL_BRANCHES },
  { label: "当前分支", value: CURRENT_BRANCH },
  ...props.refs
    // origin/HEAD 是符号引用，指向默认分支，不单独占一个选项
    .filter((ref) => !(ref.kind === "remote" && ref.name.endsWith("/HEAD")))
    .map((ref) => ({
      label:
        ref.kind === "tag"
          ? `标签 ${ref.name}`
          : ref.kind === "remote"
            ? `远程分支 ${ref.name}`
            : `分支 ${ref.name}`,
      value: ref.name,
    })),
]);

const conformantOptions = [
  { label: "不限", value: "any" },
  { label: "只看合规", value: "yes" },
  { label: "只看不合规", value: "no" },
];

/**
 * 组一份条件出来。空值一律不传，Rust 侧 `Filter` 的 default 才是那个语义。
 *
 * 分支视图不在这里改：它由常驻下拉即时生效（`onViewSelect`），这里只把当前生效的
 * 视图原样带过去，避免应用草稿（比如刚敲的作者）时顺手把用户还没确认的分支也换了。
 */
function collect(): CommitFilter {
  const next: CommitFilter = {};
  if (props.filter.rev) next.rev = props.filter.rev;
  else if (props.filter.allBranches) next.allBranches = true;
  if (author.value.trim() !== "") next.authors = [author.value.trim()];
  if (keyword.value.trim() !== "") next.grep = [keyword.value.trim()];
  if (path.value.trim() !== "") next.path = path.value.trim();
  if (since.value !== null) next.since = new Date(since.value).toISOString().slice(0, 10);
  if (until.value !== null) next.until = new Date(until.value).toISOString().slice(0, 10);
  if (pickedTypes.value.length > 0) next.types = [...pickedTypes.value];
  if (conformant.value !== "any") next.conformant = conformant.value === "yes";
  return next;
}

/** 把条件摊平成固定形状再比：字段顺序、缺省空值都不该算成"改了" */
function normalizeProps(filter: CommitFilter): CommitFilter {
  const next: CommitFilter = {};
  // 键顺序要和 collect 保持一致：dirty 是拿 JSON.stringify 直接比的
  if (filter.rev) next.rev = filter.rev;
  else if (filter.allBranches) next.allBranches = true;
  if (filter.authors && filter.authors.length > 0) next.authors = filter.authors;
  if (filter.grep && filter.grep.length > 0) next.grep = filter.grep;
  if (filter.path) next.path = filter.path;
  if (filter.since) next.since = filter.since;
  if (filter.until) next.until = filter.until;
  if (filter.types && filter.types.length > 0) next.types = filter.types;
  if (filter.conformant !== undefined && filter.conformant !== null) {
    next.conformant = filter.conformant;
  }
  return next;
}

/**
 * 常驻视图下拉：选中即生效，只换范围、保留其余已生效条件。
 * 不把弹层里的草稿一起应用——分支视图和作者/路径这些"填完再应用"的条件是两回事。
 */
function onViewSelect(value: string | null) {
  const scope = value?.trim() ?? "";
  const rest = normalizeProps(props.filter);
  delete rest.rev;
  delete rest.allBranches;
  const next: CommitFilter = {};
  // 键顺序与 collect/normalizeProps 保持一致：dirty 是拿 JSON.stringify 比的
  if (scope === "" || scope === ALL_BRANCHES) next.allBranches = true;
  else next.rev = scope;
  emit("apply", { ...next, ...rest });
}

const dirty = computed(
  () => JSON.stringify(collect()) !== JSON.stringify(normalizeProps(props.filter)),
);

const filtering = computed(() => !filterIsEmpty(props.filter));

/** 生效条件数：0 时「清空」不出现，免得一排按钮里挂一个永远点不动的 */
const activeCount = computed(() =>
  (props.filter.rev ? 1 : 0) +
  (props.filter.authors?.length ? 1 : 0) +
  (props.filter.grep?.length ? 1 : 0) +
  (props.filter.path ? 1 : 0) +
  (props.filter.since ? 1 : 0) +
  (props.filter.until ? 1 : 0) +
  (props.filter.types?.length ? 1 : 0) +
  (props.filter.conformant === undefined ? 0 : 1),
);

type Chip = { key: ChipKey; label: string; title: string };
type ChipKey = "rev" | "authors" | "path" | "since" | "until" | "types" | "conformant";

/**
 * chip 只反映**已生效**的条件，不反映草稿。
 *
 * 这是这一版的关键取舍：如果 chip 跟着草稿走，用户改完没点应用时会看见一排
 * 和列表内容对不上的标签，比不显示更糟。草稿状态的唯一提示是「筛选」按钮变亮。
 */
const chips = computed<Chip[]>(() => {
  const f = props.filter;
  const out: Chip[] = [];
  if (f.rev) {
    out.push({
      key: "rev",
      label: f.rev === CURRENT_BRANCH ? "当前分支" : `分支 ${f.rev}`,
      title: "分支 / rev 范围",
    });
  }
  if (f.authors?.length) {
    out.push({ key: "authors", label: `作者 ${f.authors.join("、")}`, title: "作者" });
  }
  if (f.path) out.push({ key: "path", label: `路径 ${f.path}`, title: "路径" });
  if (f.since) out.push({ key: "since", label: `自 ${f.since}`, title: "起始日期" });
  if (f.until) out.push({ key: "until", label: `至 ${f.until}`, title: "截止日期" });
  if (f.types?.length) {
    out.push({ key: "types", label: `type ${f.types.join("、")}`, title: "提交类型" });
  }
  if (f.conformant === true) {
    out.push({ key: "conformant", label: "只看合规", title: "合规性" });
  } else if (f.conformant === false) {
    out.push({ key: "conformant", label: "只看不合规", title: "合规性" });
  }
  return out;
});

/** 撤掉一个条件，立即生效——撤条件不该还要再点一次「筛选」 */
function removeChip(key: ChipKey) {
  const next = normalizeProps(props.filter);
  delete next[key];
  // 撤掉分支条件 = 回到默认视图（所有分支），而不是悄悄退回只看 HEAD
  if (key === "rev") next.allBranches = true;
  emit("apply", next);
}

function apply() {
  emit("apply", collect());
}

function clear() {
  author.value = "";
  keyword.value = "";
  path.value = "";
  since.value = null;
  until.value = null;
  pickedTypes.value = [];
  conformant.value = "any";
  emit("clear");
}

/** 弹层里的「重置」只回填草稿，不下发：草稿和已生效的是两件事 */
function resetDraft() {
  author.value = props.filter.authors?.[0] ?? "";
  keyword.value = props.filter.grep?.[0] ?? "";
  path.value = props.filter.path ?? "";
  since.value = props.filter.since ? Date.parse(props.filter.since) : null;
  until.value = props.filter.until ? Date.parse(props.filter.until) : null;
  pickedTypes.value = props.filter.types ?? [];
  conformant.value = props.filter.conformant === undefined ? "any" : props.filter.conformant ? "yes" : "no";
}
</script>

<template>
  <div class="bar" role="search" aria-label="提交历史筛选">
    <div class="row">
      <n-input
        ref="keywordInput"
        v-model:value="keyword"
        size="small"
        clearable
        placeholder="搜索标题 / 正文 / 提交号"
        class="search"
        @keyup.enter="apply"
      >
        <template #prefix>
          <n-icon :component="SearchIcon" size="15" class="search-icon" />
        </template>
      </n-input>

      <!--
        常驻的分支视图下拉（对齐 IDEA 日志工具条）：当前看哪些分支一眼可见，
        切换即生效；默认「所有分支（含远程）」，不挂 chip。
      -->
      <n-select
        class="view"
        size="small"
        :value="viewValue"
        :options="revOptions"
        filterable
        tag
        clearable
        placeholder="所有分支"
        title="查看哪些分支的提交（可输入分支名或 rev 范围，如 HEAD~5）"
        @update:value="onViewSelect"
      />

      <!-- 生效条件：一枚一个，点叉直接撤 -->
      <div v-if="chips.length" class="chips">
        <span v-for="chip in chips" :key="chip.key" class="chip">
          <span class="chip-label">{{ chip.label }}</span>
          <button
            class="chip-x"
            :title="`清除「${chip.title}」条件`"
            :aria-label="`清除${chip.title}条件`"
            @click="removeChip(chip.key)"
          >
            <n-icon :component="CloseIcon" size="12" />
          </button>
        </span>
      </div>

      <span class="spacer" />

      <!--
        作者 / 路径 / 日期 / type / 合规性 收进这一层：它们大部分时候不用，平铺会把搜索框
        挤到几十像素（内容区扣除侧栅只有约 950px）。分支视图已经常驻在搜索框旁边。
      -->
      <n-popover trigger="click" placement="bottom-end" :show-arrow="false">
        <template #trigger>
          <n-button
            size="small"
            quaternary
            class="add"
            :type="dirty ? 'primary' : 'default'"
            title="添加筛选条件"
          >
            <template #icon>
              <n-icon :component="PlusIcon" size="15" />
            </template>
          </n-button>
        </template>
        <div class="more">
          <div class="more-row">
            <span class="more-key">作者</span>
            <n-input v-model:value="author" size="small" clearable placeholder="作者名或邮箱片段" />
          </div>
          <label class="more-row">
            <span class="more-key">路径</span>
            <n-input
              v-model:value="path"
              size="small"
              clearable
              placeholder="只匹配这个路径下的改动"
              @keyup.enter="apply"
            />
          </label>
          <div class="more-row">
            <span class="more-key">日期</span>
            <div class="more-dates">
              <n-date-picker v-model:value="since" size="small" type="date" placeholder="起始" clearable />
              <n-date-picker v-model:value="until" size="small" type="date" placeholder="截止" clearable />
            </div>
          </div>
          <label class="more-row">
            <span class="more-key">type</span>
            <n-select
              v-model:value="pickedTypes"
              :options="types.map((type) => ({ label: type, value: type }))"
              multiple
              size="small"
              clearable
              placeholder="不限"
            />
          </label>
          <label class="more-row">
            <span class="more-key">合规性</span>
            <n-select v-model:value="conformant" :options="conformantOptions" size="small" />
          </label>
          <div class="more-foot">
            <n-button size="small" quaternary @click="resetDraft">重置</n-button>
            <n-button size="small" type="primary" :disabled="!dirty" @click="apply">应用</n-button>
          </div>
        </div>
      </n-popover>

      <n-button
        v-if="dirty"
        size="small"
        type="primary"
        :loading="busy"
        class="apply"
        @click="apply"
      >
        筛选
      </n-button>
      <n-button v-if="filtering" size="small" quaternary @click="clear">
        清空<template v-if="activeCount"> · {{ activeCount }}</template>
      </n-button>
    </div>
  </div>
</template>

<style scoped>
.bar {
  flex: none;
}

.row {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.search {
  flex: none;
  width: 300px;
  max-width: 40%;
}

/* 常驻分支视图下拉：够放下「远程分支 origin/xxx」，又不抢搜索框的位置 */
.view {
  flex: none;
  width: 168px;
}

.search-icon {
  color: var(--text-3);
}

/* 条件与搜索框同一行；太窄时换行而不是把搜索框挤没 */
.chips {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  min-width: 0;
  overflow: hidden;
}

.spacer {
  flex: 1;
  min-width: 8px;
}

.chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 260px;
  height: 22px;
  padding: 0 4px 0 8px;
  border-radius: 11px;
  background: var(--badge-branch-bg);
  color: var(--badge-branch-text);
  font-size: 11.5px;
}

.chip-label {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

/* 叉号：22px 高的 chip 里给 18px 的点击区，比贴在文字上的小 × 好按 */
.chip-x {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  padding: 0;
  border: 0;
  border-radius: 50%;
  background: transparent;
  color: inherit;
  opacity: 0.65;
  cursor: pointer;
  transition: background 120ms ease, opacity 120ms ease;
}

.chip-x:hover {
  opacity: 1;
  background: color-mix(in srgb, currentColor 16%, transparent);
}

.add {
  flex: none;
  padding: 0 8px;
}

.apply {
  flex: none;
}

/* 弹层里的表单按标签在上、控件在下的竖排，比一堆等宽控件挤在一起好认 */
.more {
  display: flex;
  flex-direction: column;
  gap: 10px;
  width: 320px;
  padding: 4px 2px;
}

.more-row {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.more-key {
  font-size: 11px;
  color: var(--text-3);
}

.more-dates {
  display: flex;
  gap: 8px;
}

.more-dates > * {
  flex: 1;
  min-width: 0;
}

.more-foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  padding-top: 2px;
  border-top: 1px solid var(--border-soft);
}
</style>
