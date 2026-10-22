// 历史页窗口化的那几个几何常量：CSS 里一份、TS 里一份，必须一致。
//
// 为什么值得一个脚本：列表的行数是按「行高 × 已加载条数」算出来的占位高度撑住的，
// 行高一旦与 CSS 里实际的行高走偏（比如给 .commit-row 加了内边距却忘了同步常量），
// 症状是滚动条长度不对、往下滚出现空白或重叠——不报错，只是"滚着滚着不对劲"。
//
// 跑法：npm run check:window
import { readFileSync } from "node:fs";

const { COMMIT_ROW_HEIGHT } = await import("../src/styles/tokens.ts");
const view = readFileSync(new URL("../src/views/CommitsView.vue", import.meta.url), "utf8");
const panel = readFileSync(new URL("../src/components/CommitGraphPanel.vue", import.meta.url), "utf8");

let failed = 0;

function check(name, actual, expected) {
  if (actual !== expected) {
    failed += 1;
    console.log(`FAIL ${name}\n  实际 ${actual}\n  期望 ${expected}`);
  } else {
    console.log(`ok   ${name}`);
  }
}

/** SFC 的 `<style>` 内容，去掉注释——注释里的声明不该被匹配到 */
function styleOf(src) {
  const blocks = [...src.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)];
  return blocks.map((m) => m[1].replace(/\/\*[\s\S]*?\*\//g, "")).join("\n");
}

// 1. 窗口化的行高常量必须就是 COMMIT_ROW_HEIGHT（分支图用同一个数）
const rowConst = view.match(/const ROW_HEIGHT = (\d+);/);
check("CommitsView 声明了 ROW_HEIGHT", rowConst !== null, true);
check(
  "ROW_HEIGHT 等于 COMMIT_ROW_HEIGHT",
  rowConst && Number(rowConst[1]),
  COMMIT_ROW_HEIGHT,
);

// 2. 分支图不许自己写行高字面量，必须引 COMMIT_ROW_HEIGHT
check(
  "分支图行高来自 COMMIT_ROW_HEIGHT",
  /import \{ COMMIT_ROW_HEIGHT \} from "@\/styles\/tokens"/.test(panel) &&
    /const ROW_H = COMMIT_ROW_HEIGHT;/.test(panel),
  true,
);

// 3. `.commit-row` 必须是 border-box：行高写的是含边框的高度，
//    窗口化按这个数乘行数算占位高度，content-box 会每行差 1px 越滚越偏
const style = styleOf(view);
const rowRule = style.match(/\.commit-row\s*\{([^}]*)\}/);
check("找得到 .commit-row 规则", rowRule !== null, true);
check(
  ".commit-row 是 border-box",
  rowRule && /box-sizing:\s*border-box/.test(rowRule[1]),
  true,
);
const declared = rowRule && rowRule[1].match(/height:\s*(\d+)px/);
check(".commit-row 高度等于 ROW_HEIGHT", declared && Number(declared[1]), COMMIT_ROW_HEIGHT);

// 4. 分支图要拿到三个窗口参数，少一个就会静默退回全量渲染
for (const prop of ["scroll-top", "offset-top", "viewport-height"]) {
  check(`分支图收到 ${prop}`, view.includes(`:${prop}=`), true);
}

// 5. 图列必须有与行区顶端对齐的垫片（不然圆点会画在行上方一截）
check("图列有对齐垫片 .graph-pad", view.includes('class="graph-pad"'), true);

console.log(
  [
    "",
    "历史页窗口化：",
    `  行高 ${COMMIT_ROW_HEIGHT}px（CSS 与两侧常量同一份）`,
    `  列表按可视窗口裁剪，上下占位块撑住滚动条；分支图同窗口裁剪并按 offset-top 对齐`,
  ].join("\n"),
);

console.log(failed === 0 ? "\n全部通过" : `\n${failed} 条失败`);
process.exit(failed === 0 ? 0 : 1);
