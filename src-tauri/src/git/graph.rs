use std::collections::HashSet;
use std::path::Path;

use serde::Serialize;

use super::process;
use crate::error::GitError;

/// 一行里的连线：从本行顶部的 `from` 泳道走到本行底部的 `to` 泳道。
/// `from == to` 就是一段竖线，不等就是汇入/分叉的弧线，前端据此选画法。
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub from: usize,
    pub to: usize,
    /// 泳道配色序号，同一条线一路到底都用同一个颜色
    pub color: usize,
    /// 这一段的下面**没有可见的落点**：父提交被筛选条件挡掉了（§7.7）。
    /// 前端把它画成一段向下的短截断线加一个端点，绝不硬连到隔壁行——
    /// 连错一行比画不出这一段严重得多（用户会顺着线去找一条不存在的提交）。
    #[serde(default)]
    pub dangling: bool,
}

/// 一次图计算的输入：一个可见提交 + 它在**可见集合里**的父。
///
/// 筛选态下图只按可见集合算（§7.7），所以父列表可能是不全的：被筛掉的父不能进列表，
/// 只能记成 `dangling`，由 `plan` 画成截断端点。
#[derive(Clone, Debug)]
pub struct Node {
    pub sha: String,
    pub parents: Vec<String>,
    /// 至少有一个真实父提交不可见。不为假的行（未筛选）恒为 false。
    pub dangling: bool,
}

impl Node {
    pub fn new(sha: String, parents: Vec<String>) -> Self {
        Self {
            sha,
            parents,
            dangling: false,
        }
    }
}

/// 一行提交要画的图元。行高、列宽由前端定，这里只给几何关系。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    /// 用 sha 而不是下标对齐：列表页和图页是两次 IPC，谁先到不一定
    pub sha: String,
    /// 这条 commit 自己的圆点落在哪条泳道
    pub lane: usize,
    pub color: usize,
    /// 上一行是不是有线落进本行这一列（也就是圆点上面有没有东西接着）。
    /// 只有图的第一行（HEAD）和独立历史的起点是 false。前端拿它决定要不要补
    /// "行顶到圆点"那一小截：连线只画到上一行的底边，而圆点在行高正中。
    pub incoming: bool,
    pub segments: Vec<Segment>,
}

/// HEAD 的完整 sha。空仓库（还没有第一条提交）返回 None——这是要区分的正常状态，不是错误。
///
/// 图缓存以它为键：提交、amend、reset 之后 sha 自然变了，不需要谁去通知缓存失效。
/// 读一次 sha 比走一遍全历史便宜一个量级，所以每个请求都先问它。
pub fn head_sha(repo: &Path) -> Result<Option<String>, GitError> {
    let out = process::run(Some(repo), &["rev-parse", "--verify", "-q", "HEAD"])?;
    if !out.success {
        return Ok(None);
    }
    let sha = out.stdout.trim();
    let looks_like_sha = sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit());
    Ok(looks_like_sha.then_some(sha.to_string()))
}

/// 全历史的父子节点，按 `--topo-order` 排——子一定在父之前。
///
/// 泳道状态是从历史开头一路推下来的，第 N 页长什么样取决于前面所有页，
/// 所以这里不分页：整条可见历史的父子关系一次读回来（只取 sha 和父指针，
/// 不碰 subject/body，5 万提交也就几 MB）。列表那边也必须用同一个顺序，
/// 否则同一行在列表和在图里不是同一条 commit。
///
/// `all_branches` 与列表页 `log::scope_args` 保持同一组修订参数（`--branches --remotes HEAD`），
/// 两边顺序才严格一致。
pub fn history(repo: &Path, all_branches: bool) -> Result<Vec<Node>, GitError> {
    if head_sha(repo)?.is_none() {
        // 空仓库没有 HEAD，也就没有图
        return Ok(Vec::new());
    }

    // 列表只展示前 MAX_HISTORY 条，图也只算这么多：多分支仓库的全历史可能远大于
    // 这个数，超出部分永远不显示，没必要为它分配泳道（`-n` 与列表的截断保持同一刀）
    let limit = super::log::MAX_HISTORY.to_string();
    let mut args = vec![
        "log",
        "-z",
        "--topo-order",
        "--format=%H%x1f%P",
        "-n",
        limit.as_str(),
    ];
    if all_branches {
        args.push("--branches");
        args.push("--remotes");
    }
    args.push("HEAD");
    let stdout = process::run(Some(repo), &args)?.expect_success()?;

    parse(&stdout)
}

const FIELD_SEP: char = '\u{1f}';

fn parse(raw: &str) -> Result<Vec<Node>, GitError> {
    let mut entries = Vec::new();
    for record in raw.split('\0').filter(|record| !record.trim().is_empty()) {
        let Some((sha, parents)) = record.split_once(FIELD_SEP) else {
            return Err(GitError::ParseFailure {
                snippet: snippet(record),
            });
        };
        // 完整 40 位是硬契约：短 sha 在两个分支上可能撞车，泳道分配全靠字符串相等
        if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(GitError::ParseFailure {
                snippet: snippet(record),
            });
        }
        entries.push(Node::new(
            sha.to_string(),
            parents.split_whitespace().map(str::to_string).collect(),
        ));
    }
    Ok(entries)
}

/// 顺序走完历史，算出每一行的泳道与连线。
///
/// 输入是 `Node` 列表：只有可见的父会在 `parents` 里，被筛掉的父由 `dangling` 标记。
///
/// 规则与 git 自己的 `--graph` 一致：第一父继承本列（主线直下去），其余父提交各要一条
/// 新泳道，从 commit 点弯出去；一条泳道的最后一个提交画完，这条泳道就空出来给后面的分叉复用。
///
/// 主线（HEAD 沿第一父走下来那条链）**恒占 0 列**，其余支线一律排在它右边、能靠多近靠多近。
/// 这条不能只靠"谁先排上队谁占列"：合并点右边那条支线会先把父提交登记在它那一列，主线走到
/// 那个父时若按"有人等着就弯过去"办，主线就被拽到右边、下一个提交又拽回来，整张图横跳
/// （见 `the_main_line_never_leaves_the_leftmost_lane`）。所以主线行的第一父永远继承本列，
/// 支线的弧线在父提交那一行收口。
///
/// 每个父都至少留下一段从本行圆点出发的连线，一个都不能漏。最容易漏的是"父提交已经在别的列
/// 排着队"（菱形的下半段、交叉合并都走这条）：这时只把线弯进那一列，绝不再开一列——
/// 开了就会出现同一个 commit 占两列，而跳过不画的话子提交看着就像根提交。
///
/// 颜色按**分支**分，不按合并点分：主线（从 HEAD 沿第一父走下来那条链）一支颜色走到底，
/// 每分出一条支线**另起一支新色号、永不回收**（照 Fork）。要是让支线继承合并点的颜色，
/// 一个"主线 + 一堆已合并支线"的仓库里整列就全是一个颜色，分支走向等于没画；
/// 而"避开同时在用的那几支、空出来就复用"会让两条前后脚合进来的支线拿到同一个号，
/// 隔几行看着就像同一条分支。色号只在这一次全历史遍历里发，所以同一条支线翻页、
/// 换筛选都不改色；号涨过调色板长度才由前端取模循环（`CommitRow.vue` 的 `strokeColor`）。
/// 每段线的颜色取它**落进的那一列**，线接到下面那个圆点时接口处就不换色——换了色等于
/// 把一根线画成两段，看着和没画上一样。
pub fn plan(entries: &[Node]) -> Vec<Row> {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut colors: Vec<usize> = Vec::new();
    let mut rows = Vec::with_capacity(entries.len());
    let main_chain = main_line(entries);
    // 0 号是主线那支，之后每开一条支线取一个号，用过的不再发
    let mut next_color = 0usize;

    for node in entries {
        let (lane, incoming) = match lane_awaiting(&lanes, &node.sha) {
            Some(index) => (index, true),
            None => {
                // 没人在等它：要么是整个图的起点（HEAD），要么是一段独立历史。另起一支色号。
                let index = open_lane(&mut lanes, &mut colors);
                colors[index] = take_color(&mut next_color);
                (index, false)
            }
        };
        let color = colors[lane];
        // 主线那支颜色说了算：它汇入别的列时把那列刷成主线的颜色，支线汇进主线时不动主线
        let on_main_line = main_chain.contains(node.sha.as_str());
        let mut segments = Vec::new();

        for index in 0..lanes.len() {
            if index == lane || lanes[index].is_none() {
                continue;
            }
            // 不变量在这里放宽了：主线不再"谁先排上队就弯过去"，所以同一时刻可能有两列
            // 都在等这个 commit（一条是主线直下的那列，一条是把父提交登记在右边的支线）。
            // 到这一行一起收口，画成一条弯进主列的弧线。
            let converges = lanes[index].as_deref() == Some(node.sha.as_str());
            segments.push(Segment {
                from: index,
                to: if converges { lane } else { index },
                color: colors[index],
                dangling: false,
            });
            if converges {
                lanes[index] = None;
            }
        }
        // 本列在 commit 点断开，下面按父指针重新接
        lanes[lane] = None;

        for (index, parent) in node.parents.iter().enumerate() {
            let (target, queued) = match lane_awaiting(&lanes, parent) {
                // 第一父：主线行绝不挪窝。
                //
                // 原来的规则是"有人已经在等它，就弯过去"，主线行也照办——于是合并点右边那条
                // 支线先登记的父提交，会把主线从 0 列拽到 2 列，下一行又拽回来，整张图横跳。
                // 主线沿第一父走下来的那条链必须一直占 0 列，所以主线行的第一父一律继承本列；
                // 别的列也在等这个父时先不管，等父提交那一行由汇聚循环把它们弯过来。
                Some(waiting) if on_main_line && index == 0 => {
                    let _ = waiting;
                    (lane, false)
                }
                // 支线只在"左边有列在等它"时才弯过去：往左靠是汇入主线，往右跳是横穿别的线。
                Some(waiting) if waiting < lane => (waiting, true),
                // 已有列在等它、但那列在本行右边：本列照直走，等父提交那行再收口
                Some(_) if index == 0 => (lane, false),
                Some(waiting) => (waiting, true),
                // 第一父继承本列，其余父各要一条（八爪鱼合并就是这里多几条弧线）
                None => (
                    if index == 0 {
                        lane
                    } else {
                        open_lane(&mut lanes, &mut colors)
                    },
                    false,
                ),
            };
            // 线的颜色跟着它落进的那一列走：第一父继承本列时那列就是本行的颜色，父提交已经排在
            // 别的列时要用那一列的颜色——这一段线下面接的就是那列的圆点，接口处换色看着就像断线。
            // 主线汇入别的列时先把那列刷成主线的颜色，这样主线那支才够连贯；
            // 支线另开的新列发一个新色号，汇入已有列时不动那列原来的颜色。
            if index > 0 && !queued {
                colors[target] = take_color(&mut next_color);
            } else if index == 0 && on_main_line {
                colors[target] = color;
            }
            lanes[target] = Some(parent.clone());
            segments.push(Segment {
                from: lane,
                to: target,
                color: colors[target],
                dangling: false,
            });
        }

        // 被筛掉的父：这段边没有落点。给它一条独占的泳道 + 一支新色号，标成截断端点。
        // 绝不复用任何现有列——接到隔壁行上，用户会顺着它去找一条根本没显示的提交。
        if node.dangling {
            let target = open_lane_excluding(&mut lanes, &mut colors, lane);
            colors[target] = take_color(&mut next_color);
            segments.push(Segment {
                from: lane,
                to: target,
                color: colors[target],
                dangling: true,
            });
        }

        // 只砍尾部的空列：中间的空位前面已经发出去的行还在用那个下标，不能重编号
        while lanes.last().is_some_and(|lane| lane.is_none()) {
            lanes.pop();
            colors.pop();
        }
        segments.sort_by_key(|segment| segment.from);
        rows.push(Row {
            sha: node.sha.clone(),
            lane,
            color,
            incoming,
            segments,
        });
    }

    rows
}

/// 一页图。行序与 `log::list` 同一套 skip/limit，前端按 sha 对齐两边。
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub rows: Vec<Row>,
    /// 图列有几条泳道宽。取整条历史的最宽值而不是本页的最宽值：泳道下标在整条历史里
    /// 才对得上，翻页时这个数必须不变，否则已经画出去的行会整体横移。
    /// 代价是一页本来只用一列时左边会留白——列表按行高对齐比按列对齐金贵。
    pub lanes: usize,
}

/// 从全历史的泳道结果里切一页。下标就是列表的页内偏移，两边必须用同一个顺序。
pub fn page(rows: &[Row], skip: usize, limit: usize) -> Page {
    Page {
        lanes: width(rows),
        rows: rows.iter().skip(skip).take(limit).cloned().collect(),
    }
}

/// 这段历史最多要几条泳道，前端据此定图列宽度。
pub fn width(rows: &[Row]) -> usize {
    rows.iter().fold(0usize, |acc, row| {
        let row_width = row
            .segments
            .iter()
            .map(|segment| segment.from.max(segment.to) + 1)
            .max()
            .unwrap_or(0);
        acc.max(row.lane + 1).max(row_width)
    })
}

/// 截断边用的列：走空位复用，但**跳过本行刚腾出来的那一列**。
///
/// 两个理由：
/// - 复用本行那一列的话，那段线看起来就是从圆点直着下去接下一行，
///   正是要避开的"连错提交"；
/// - 永远新开一列也不行：被筛掉的父可能出现在很多行上，每行多一列，
///   图列宽度会随筛选结果的长度一起涨（需求 7.2 的"列宽一次定死"就破了）。
///   这一列不被任何提交占着，后面的行照样能复用它，所以列宽只由"同时在画的分支数"决定。
fn open_lane_excluding(
    lanes: &mut Vec<Option<String>>,
    colors: &mut Vec<usize>,
    skip: usize,
) -> usize {
    let free = lanes
        .iter()
        .position(|lane| lane.is_none())
        .filter(|index| *index != skip);
    match free {
        Some(index) => index,
        None => {
            lanes.push(None);
            colors.push(0);
            lanes.len() - 1
        }
    }
}

fn open_lane(lanes: &mut Vec<Option<String>>, colors: &mut Vec<usize>) -> usize {
    match lanes.iter().position(Option::is_none) {
        Some(free) => free,
        None => {
            lanes.push(None);
            colors.push(0);
            lanes.len() - 1
        }
    }
}

/// 从 HEAD 沿第一父一路走下来的那条链（图里的主线），含 HEAD 自己。
///
/// 输入已经是 `--topo-order`：子一定排在父之前，所以一遍扫过去、把已在链上的提交的
/// 第一父依次收进来就够了，不用回跳也不用建索引。
fn main_line(entries: &[Node]) -> HashSet<&str> {
    let mut chain: HashSet<&str> = HashSet::new();
    for (index, node) in entries.iter().enumerate() {
        // 第 0 条是整张图的起点（只看 HEAD 时就是 HEAD；所有分支视图下是最新的分支尖端），
        // 之后只认已经挂在链上的那些提交
        if index > 0 && !chain.contains(node.sha.as_str()) {
            continue;
        }
        chain.insert(node.sha.as_str());
        if let Some(first) = node.parents.first() {
            chain.insert(first.as_str());
        }
    }
    chain
}

/// 发一个新色号，**用过的永不回收**：一条支线在整条历史里只有一个号，两条支线不会前后撞色。
///
/// 代价是号会一路涨过调色板长度，到点由前端取模循环（`CommitRow.vue` 的 `strokeColor`）。
/// 泳道下标仍然回收（`open_lane` 找空位），所以图列宽度不随历史长度涨——这两件事互不影响：
/// 列是"这一行有几个分支同时在画"，色是"这条分支是谁"。
fn take_color(next: &mut usize) -> usize {
    let color = *next;
    *next += 1;
    color
}

/// 哪一列在等这个提交。等它的那一列就是它自己要画的那一列，
/// 所以"这条 commit 落在哪"和"这个父要不要开新列"两处查找共用一个入口。
fn lane_awaiting(lanes: &[Option<String>], sha: &str) -> Option<usize> {
    lanes
        .iter()
        .position(|waiting| waiting.as_deref() == Some(sha))
}

fn snippet(record: &str) -> String {
    record.chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试里用短名字就够了：plan 只比较字符串相等，不关心它是不是真的 sha
    fn entries(spec: &[(&str, &[&str])]) -> Vec<Node> {
        spec.iter()
            .map(|(sha, parents)| {
                Node::new(
                    (*sha).to_string(),
                    parents.iter().map(|parent| (*parent).to_string()).collect(),
                )
            })
            .collect()
    }

    /// 筛选态的 fixture：可见集合里少了几条，父被筛掉的行用 dangling 标记
    fn filtered(spec: &[(&str, &[&str], bool)]) -> Vec<Node> {
        spec.iter()
            .map(|(sha, parents, dangling)| Node {
                sha: (*sha).to_string(),
                parents: parents.iter().map(|parent| (*parent).to_string()).collect(),
                dangling: *dangling,
            })
            .collect()
    }

    fn lanes_of(row: &Row) -> Vec<(usize, usize)> {
        row.segments
            .iter()
            .map(|segment| (segment.from, segment.to))
            .collect()
    }

    /// 圆点上面那一小截归谁画，是"线断开"的全部原因：上一行的连线只画到它自己的底边，
    /// 而圆点在本行行高的正中。所以每一行都得知道自己是不是被上一行接住的。
    #[test]
    fn a_row_knows_whether_a_line_arrives_at_its_dot() {
        let rows = plan(&entries(&[("m", &["p", "s"]), ("s", &["p"]), ("p", &[])]));

        assert!(!rows[0].incoming, "HEAD 上面本来就没有东西");
        assert!(rows[1].incoming, "支线那一列是上一行的弧线落下来的");
        assert!(rows[2].incoming, "根提交上面还接着主线");
        // 这两行的线段里没有一段落到自己圆点那一列，前端必须补那一小截，不补就是断口
        for index in [1, 2] {
            assert!(
                !rows[index]
                    .segments
                    .iter()
                    .any(|s| s.to == rows[index].lane),
                "第 {index} 行已经有线接到圆点上，不该再补一段：{:?}",
                rows[index].segments
            );
        }
    }

    /// 断口的第二种画法：线是接上了，但颜色在接口处换了支，两根线看着还是两段。
    /// 菱形里支线那一支的第一父已经排在主线那列时，弯过去的那段线要用**落点那一列**的颜色
    /// （也就是父提交圆点的颜色），用支线自己那支就等于在下面换了一次色。
    #[test]
    fn a_line_into_an_existing_lane_keeps_that_lane_s_color() {
        let rows = plan(&entries(&[("m", &["p", "s"]), ("s", &["p"]), ("p", &[])]));

        let edge = rows[1]
            .segments
            .iter()
            .find(|segment| segment.from == rows[1].lane && segment.to == rows[2].lane)
            .expect("支线那一行要有一段线落到根提交那一列");

        assert_eq!(
            edge.color, rows[2].color,
            "线和它下面那个圆点不同色，接口看着就是断的"
        );
        assert_ne!(
            edge.color, rows[1].color,
            "这段线已经汇入主线那一列，不该再带支线那支颜色"
        );
    }

    #[test]
    fn a_linear_history_stays_in_one_lane() {
        let walk = entries(&[("c", &["b"]), ("b", &["a"]), ("a", &[])]);
        let rows = plan(&walk);

        assert_eq!(width(&rows), 1, "直线历史只该占一条泳道");
        assert!(rows.iter().all(|row| row.lane == 0));
        assert_eq!(lanes_of(&rows[0]), vec![(0, 0)]);
        assert_eq!(lanes_of(&rows[2]), Vec::new(), "根提交下面没有线了");
        assert!(rows.iter().all(|row| row.color == 0));
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
        assert_colors_follow_branches(&rows, &walk);
    }

    #[test]
    fn a_merge_bends_the_side_branch_out_and_back_in() {
        // m = p1 + s1，两条线最后都汇到 b（菱形：git 文本图里那个 |/）
        let walk = entries(&[
            ("m", &["p1", "s1"]),
            ("s1", &["b"]),
            ("p1", &["b"]),
            ("b", &[]),
        ]);
        let rows = plan(&walk);

        assert_eq!(rows[0].lane, 0);
        assert_eq!(
            lanes_of(&rows[0]),
            vec![(0, 0), (0, 1)],
            "主线直下去，支线从 commit 点弯出去"
        );
        assert_eq!(rows[1].lane, 1, "支线上的提交画在第二条泳道");
        assert_ne!(
            rows[1].color, rows[0].color,
            "支线自己一支颜色——全同色就等于没画分支"
        );
        assert_eq!(width(&rows), 2);
        assert_eq!(
            lanes_of(&rows[2]),
            vec![(0, 0), (1, 1)],
            "主线在左直下，第二列那条线先直着走，到合并点那一行才弯进主列"
        );
        assert_eq!(rows[3].lane, 0, "共同祖先画在主列，主线不许被支线拽到右边");
        assert!(lanes_of(&rows[3]).contains(&(1, 0)), "支线在合并点收口");
        // 主线绕进支线那一列，颜色跟着主线走，不能被那列原来的支色带走
        assert_eq!(rows[3].color, rows[0].color, "共同祖先仍属主线，颜色不变");
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
        assert_colors_follow_branches(&rows, &walk);
    }

    #[test]
    fn an_octopus_merge_gives_every_extra_parent_a_lane() {
        let walk = entries(&[("m", &["a", "b", "c"]), ("a", &[]), ("b", &[]), ("c", &[])]);
        let rows = plan(&walk);

        assert_eq!(
            lanes_of(&rows[0]),
            vec![(0, 0), (0, 1), (0, 2)],
            "第一父继承本列，另外两个各要一条"
        );
        assert_eq!(width(&rows), 3);
        assert_eq!(rows[1].lane, 0);
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[3].lane, 2);
        assert_eq!(
            rows.iter().map(|row| row.color).collect::<Vec<_>>(),
            vec![0, 0, 1, 2],
            "八爪鱼的每一条支线各一支颜色"
        );
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
        assert_colors_follow_branches(&rows, &walk);
    }

    /// 主线恒在最左。合并点右边那条支线先登记了父提交时，老规则会把主线拽到它那一列，
    /// 下一条提交又拽回来——整张图在 0 / 2 / 1 之间横跳，看着像三条不同的分支。
    #[test]
    fn the_main_line_never_leaves_the_leftmost_lane() {
        // m5 并进 b1，m4 并进 f2；b1 和 f2 两条支线的父提交都落在主线往下要走的 m2 / m1 上
        let walk = entries(&[
            ("m5", &["m4", "b1"]),
            ("m4", &["m3", "f2"]),
            ("b1", &["m2"]),
            ("m3", &["m2"]),
            ("f2", &["f1"]),
            ("f1", &["m1"]),
            ("m2", &["m1"]),
            ("m1", &["m0"]),
            ("m0", &[]),
        ]);
        let rows = plan(&walk);
        let chain = main_line(&walk);

        for row in rows.iter().filter(|row| chain.contains(row.sha.as_str())) {
            assert_eq!(row.lane, 0, "主线 {} 跑到了第 {} 列", row.sha, row.lane);
        }
        assert_eq!(width(&rows), 3, "两条支线各占一列，主线自己一列");
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
    }

    #[test]
    fn a_finished_branch_frees_its_lane_for_the_next_one() {
        // m 先并掉支线 s，s 汇回 a 之后那列就空了；a 再分叉时应当用回同一列，
        // 而不是每分一次叉就撑宽一格（泳道数会随历史长度涨，图列宽就没法看了）
        let walk = entries(&[
            ("m", &["a", "s"]),
            ("s", &["a"]),
            ("a", &["x", "y"]),
            ("x", &[]),
            ("y", &[]),
        ]);
        let rows = plan(&walk);

        assert_eq!(rows[1].lane, 1, "支线在第二列");
        assert_eq!(rows[2].lane, 0, "汇回后回到主线那列");
        assert!(
            lanes_of(&rows[2]).contains(&(0, 1)),
            "a 的新支线该弯进刚空出来的第二列：{:?}",
            lanes_of(&rows[2])
        );
        assert_eq!(lanes_of(&rows[1]), vec![(0, 0), (1, 0)]);
        assert_eq!(rows[1].color, 1, "汇进主线的那条支线，圆点还是自己那支颜色");
        assert_eq!(rows[4].lane, 1, "新支线的前一个提交也在第二列");
        assert_ne!(
            rows[4].color, rows[1].color,
            "列可以复用，色号不行：第二条支线拿到的是新号，不然两条支线隔几行看着像同一条"
        );
        assert_eq!(width(&rows), 2, "总共两条泳道就够了");
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
        assert_colors_follow_branches(&rows, &walk);
    }

    /// 用户截图那种形状：一条主线 + 先后合进来的几条支线。
    /// 老规则让支线继承合并点那支颜色，结果整列全是一个颜色，等于没画分支。
    #[test]
    fn side_branches_take_their_own_color_and_the_main_line_keeps_its() {
        let walk = entries(&[
            ("m3", &["m2", "s3"]),
            ("s3", &["m2"]),
            ("m2", &["m1", "s2"]),
            ("s2", &["m1"]),
            ("m1", &["b", "s1"]),
            ("s1", &["b"]),
            ("b", &[]),
        ]);
        let rows = plan(&walk);
        let color_of = |sha: &str| {
            rows.iter()
                .find(|row| row.sha == sha)
                .expect("提交必须在图里")
                .color
        };

        assert_eq!(width(&rows), 2, "先后合并的支线该复用同一列");
        for sha in ["m3", "m2", "m1", "b"] {
            assert_eq!(color_of(sha), 0, "{sha} 在主线上，颜色必须一路不变");
        }
        for sha in ["s3", "s2", "s1"] {
            assert_ne!(color_of(sha), 0, "{sha} 是支线，不能和主线同色");
        }
        // 三条支线先后合进同一条主线，泳道只用两列，色号却一路往前发、不回收
        assert_eq!(
            vec![color_of("s3"), color_of("s2"), color_of("s1")],
            vec![1, 2, 3],
            "色号按分支永久分配"
        );
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
        assert_colors_follow_branches(&rows, &walk);
    }

    /// 图自身最大的正确性风险是"列错位"：某行的圆点飘到上面没有连线的列，
    /// 线就会接到隔壁提交身上。这条不变量对所有 fixture 都跑一遍。
    fn assert_dots_are_reached_from_above(rows: &[Row]) {
        // 第 0 行是 HEAD，整个图的起点，本来就没有线连它
        for (index, row) in rows.iter().enumerate().skip(1) {
            let reached = rows[..index].iter().any(|earlier| {
                earlier
                    .segments
                    .iter()
                    .any(|segment| segment.to == row.lane)
            });
            assert!(
                reached,
                "第 {index} 行（{}）的圆点落在泳道 {}，但它上面没有任何连线落到这一列",
                row.sha, row.lane
            );
        }
    }

    /// 图的连边一段都不能少：每个父提交都要有一根从本行圆点出发、落在它所在泳道底部的线。
    /// 这条以前没查，正好放过了"父提交已经在别的列排着队就整个跳过"的画法——
    /// 那种行看着像根提交，菱形和交叉合并都会踩到。
    fn assert_every_parent_is_drawn_from_its_child(rows: &[Row], walk: &[Node]) {
        for (index, row) in rows.iter().enumerate() {
            for (position, parent) in walk[index].parents.iter().enumerate() {
                let below = rows
                    .iter()
                    .position(|later| &later.sha == parent)
                    .unwrap_or_else(|| panic!("父提交 {parent} 没出现在图里"));
                assert!(below > index, "{parent} 必须画在引用它的行之后");
                let edge = rows[index]
                    .segments
                    .iter()
                    .find(|segment| segment.from == row.lane && segment.to == rows[below].lane);
                // 支线可以一路直下，到父提交那一行才弯进主列（主线在左直下、弧线在合并点
                // 收口，IDEA 就是这么画的）。这时本行只有一段"同列直下"，收口的那一段挂在
                // 父提交那一行上。两种画法都算接上了，别的画法就是断线。
                let straight = rows[index]
                    .segments
                    .iter()
                    .any(|segment| segment.from == row.lane && segment.to == row.lane);
                let bends_below = straight
                    && rows[below]
                        .segments
                        .iter()
                        .any(|segment| segment.from == row.lane && segment.to == rows[below].lane);
                let Some(edge) = edge else {
                    assert!(
                        bends_below,
                        "{} 到 {parent}（泳道 {}）之间没画线：{:?}",
                        row.sha, rows[below].lane, rows[index].segments
                    );
                    continue;
                };
                // 接口处不许换色：父提交紧挨在下一行时，那段线的颜色必须等于它圆点的颜色。
                // 颜色一换，两根线在同一个位置上错开，看着还是断的（这是断口的第二种画法）。
                if position == 0 && below == index + 1 {
                    assert_eq!(
                        edge.color, rows[below].color,
                        "{} 到 {parent} 的那段线换了颜色：线 {:?} / 下面的圆点 {:?}",
                        row.sha, edge.color, rows[below].color
                    );
                }
            }
        }
    }

    /// 配色按分支走，两条底线：主线一支颜色走到底；同时在用的泳道不许撞色。
    /// 前者破了就是"某次汇入把主线的颜色抢给了支线"（菱形、交叉合并都会踩到），
    /// 后者破了就是两条线看着像同一条。
    fn assert_colors_follow_branches(rows: &[Row], walk: &[Node]) {
        let chain = main_line(walk);
        let main: Vec<usize> = rows
            .iter()
            .filter(|row| chain.contains(row.sha.as_str()))
            .map(|row| row.color)
            .collect();
        assert!(!main.is_empty(), "主线至少该有 HEAD 一行");
        assert!(
            main.iter().all(|used| *used == main[0]),
            "主线上的提交颜色不一致：{main:?}"
        );

        for row in rows {
            let mut live: Vec<usize> = row
                .segments
                .iter()
                .filter(|segment| segment.from == segment.to)
                .map(|segment| segment.color)
                .collect();
            live.sort_unstable();
            assert!(
                live.windows(2).all(|pair| pair[0] != pair[1]),
                "{} 这一行有两条泳道撞色：{:?}",
                row.sha,
                row.segments
            );
        }
    }

    #[test]
    fn every_parent_is_reached_by_a_line_and_sits_below_its_child() {
        // p2 同时接 s1、m2 又并 s2：交叉结构最容易让列对不上
        let walk = entries(&[
            ("m2", &["p2", "s2"]),
            ("s2", &["s1"]),
            ("p2", &["p1", "s1"]),
            ("s1", &["b"]),
            ("p1", &["b"]),
            ("b", &["a"]),
            ("a", &[]),
        ]);
        let rows = plan(&walk);
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
        assert_colors_follow_branches(&rows, &walk);

        // 这条 fixture 里共同祖先 b 先被支线 s1 排进了它自己那一列，主线 p1 随后汇入同一列：
        // 颜色必须归主线，反过来支线那段线也不许把主线的颜色抢走
        let color_of = |sha: &str| {
            rows.iter()
                .find(|row| row.sha == sha)
                .expect("提交必须在图里")
                .color
        };
        assert_eq!(color_of("s2"), color_of("s1"), "同一条支线一支颜色");
        assert_eq!(color_of("b"), color_of("m2"), "b 往下仍然归主线");
        assert_ne!(
            color_of("s1"),
            color_of("b"),
            "支线汇进的那一列换了主色，两者不该同色"
        );
    }

    #[test]
    fn the_page_width_is_the_history_wide_maximum() {
        // m 那两行要两列，b 之后其实只剩一列。列宽仍按整条历史的最宽值报：
        // 翻页时这个数一变，上面已经画好的行就会整体横移，比留白严重得多
        let walk = entries(&[
            ("m", &["p", "s"]),
            ("s", &["x"]),
            ("p", &["b"]),
            ("x", &["b"]),
            ("b", &[]),
        ]);
        let rows = plan(&walk);
        assert_eq!(width(&rows), 2);
        assert_every_parent_is_drawn_from_its_child(&rows, &walk);
        assert_colors_follow_branches(&rows, &walk);

        let head_page = page(&rows, 0, 2);
        assert_eq!(ids(&head_page.rows), vec!["m", "s"], "第 0 页从头两条开始");
        assert_eq!(head_page.lanes, 2);

        let tail_page = page(&rows, 4, 10);
        assert_eq!(ids(&tail_page.rows), vec!["b"]);
        assert_eq!(tail_page.lanes, 2, "尾页只剩一列，列宽也不能跟着缩");

        let beyond = page(&rows, 99, 10);
        assert!(beyond.rows.is_empty(), "翻过头是空行，不是错误");
        assert_eq!(beyond.lanes, 2, "行数是 0 也不能把列宽报成 0");
    }

    fn ids(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| row.sha.as_str()).collect()
    }

    /// §7.7 验收：关键词筛选命中"父被筛掉"的分支时画的是截断端点，不是接错的行。
    /// 三条可见提交 c、b、a，b 的父是看不见的 x（dangling），
    /// a 的父 b 可见。b 那一行必须多出一段 dangling 段，而且不能连到 a 那一行。
    #[test]
    fn a_filtered_out_parent_becomes_a_dangling_stub() {
        let walk = filtered(&[("c", &["b"], false), ("b", &[], true), ("a", &[], false)]);
        let rows = plan(&walk);

        let stub = rows[1]
            .segments
            .iter()
            .find(|segment| segment.dangling)
            .expect("父被筛掉的那一行要有一段截断边");
        assert_eq!(stub.from, rows[1].lane, "截断边从本行圆点出发");
        assert_ne!(
            stub.to, rows[2].lane,
            "截断边不能落到下一行那一列——那就是连错提交"
        );
        assert!(
            !rows
                .iter()
                .skip(1)
                .any(|row| row.segments.iter().any(|s| !s.dangling && s.to == stub.to)),
            "截断边那一列下面不该再有竖线接着"
        );
        assert!(
            width(&rows) >= 2,
            "截断边要独占一条泳道，否则会和别人的线混在一列"
        );
        assert!(
            rows.iter().all(|row| row.sha != "x"),
            "被筛掉的提交不该出现在图里"
        );
    }

    /// 未筛选的历史里不出现任何截断边：它是筛选态才有的画法
    #[test]
    fn an_unfiltered_walk_has_no_dangling_segment() {
        let rows = plan(&entries(&[("b", &["a"]), ("a", &[])]));
        assert!(rows
            .iter()
            .all(|row| row.segments.iter().all(|s| !s.dangling)));
        assert_eq!(lanes_of(&rows[0]), vec![(0, 0)]);
    }

    #[test]
    fn a_repo_with_no_head_has_no_graph() {
        let dir = tempfile::tempdir().expect("tempdir");
        process::run(Some(dir.path()), &["init", "-q", "."])
            .expect("spawn git")
            .expect_success()
            .expect("init");

        assert!(history(dir.path(), false)
            .expect("空仓库不该报错")
            .is_empty());
    }

    /// 真 git 仓库上跑一遍：合并提交的父子指针、`--topo-order` 的实际顺序都只能在这里验。
    #[test]
    fn a_real_merge_repo_plans_a_connected_graph() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        process::run(Some(repo), &["init", "-q", "-b", "main", "."])
            .expect("spawn git")
            .expect_success()
            .expect("init");
        // CI runner 没有全局 git 身份，merge 需要 committer identity
        git(repo, &["config", "user.name", "t"]);
        git(repo, &["config", "user.email", "t@example.com"]);
        for (name, value) in [("base", "1"), ("one", "2"), ("two", "3")] {
            std::fs::write(repo.join(format!("{name}.txt")), format!("{value}\n")).expect("write");
            git(repo, &["add", "-A"]);
            git(
                repo,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.com",
                    "commit",
                    "-q",
                    "-m",
                    name,
                ],
            );
        }
        // 支线从最早那条分出去，主干上再留两条，合并时两侧都有历史可连
        git(repo, &["branch", "side", "HEAD~2"]);
        git(repo, &["checkout", "-q", "side"]);
        std::fs::write(repo.join("side.txt"), "s\n").expect("write");
        git(repo, &["add", "-A"]);
        git(
            repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "side",
            ],
        );
        git(repo, &["checkout", "-q", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "-q", "-m", "merge side", "side"],
        );

        let history = history(repo, false).expect("读历史");
        assert_eq!(history.len(), 5, "基线 3 条 + 支线 1 条 + 合并 1 条");
        assert_eq!(history[0].parents.len(), 2, "第一行是合并提交，两个父");
        let rows = plan(&history);
        assert_eq!(rows.len(), history.len());
        assert!(width(&rows) >= 2, "有分叉就该至少两条泳道");
        assert_dots_are_reached_from_above(&rows);
        assert_every_parent_is_drawn_from_its_child(&rows, &history);
        assert_colors_follow_branches(&rows, &history);
        for row in &rows {
            assert!(row.lane < width(&rows));
            for segment in &row.segments {
                assert!(segment.from < width(&rows) && segment.to < width(&rows));
            }
        }
    }

    /// 缓存键的正确性全押在这里：读不到 sha 就重算，读错了就是拿别人的图。
    #[test]
    fn head_sha_tracks_the_tip_and_is_none_when_there_is_no_tip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        git(repo, &["init", "-q", "."]);
        assert_eq!(head_sha(repo).expect("空仓库不该报错"), None);

        std::fs::write(repo.join("a.txt"), "1\n").expect("write");
        git(repo, &["add", "-A"]);
        git(
            repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "feat: a",
            ],
        );

        let sha = head_sha(repo).expect("读 sha").expect("刚提交完应有 HEAD");
        assert_eq!(sha.len(), 40, "缓存键必须是完整 sha");
        assert_eq!(
            history(repo, false).expect("读历史")[0].sha,
            sha,
            "--topo-order 的第一行应该就是 HEAD"
        );
    }

    fn git(repo: &Path, args: &[&str]) {
        let out = process::run(Some(repo), args).expect("spawn git");
        assert!(out.success, "git {args:?} 失败：{}", out.stderr);
    }

    #[test]
    fn parse_rejects_a_record_without_the_separator() {
        let err = parse("abcdef").expect_err("缺分隔符必须失败");
        assert!(matches!(err, GitError::ParseFailure { .. }), "{err:?}");
    }

    #[test]
    fn parse_rejects_a_short_sha() {
        let err = parse(format!("abc{FIELD_SEP}def\0").as_str()).expect_err("短 sha 不该收");
        assert!(matches!(err, GitError::ParseFailure { .. }), "{err:?}");
    }

    #[test]
    fn parse_splits_parents_on_spaces() {
        let sha = "d17a5a3aa7ad14e4b6ddc4bb2b7cd2a25a0e0aa5";
        let first = "0b7c1e9f2a3d4e5f60718293a4b5c6d7e8f90a1b";
        let second = "1c8d2f0a3b4c5d6e7f8091a2b3c4d5e6f7a8b9c0";
        let parsed =
            parse(format!("{sha}{FIELD_SEP}{first} {second}\0").as_str()).expect("该解析成功");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].sha, sha);
        assert_eq!(
            parsed[0].parents,
            vec![first.to_string(), second.to_string()]
        );
        assert!(!parsed[0].dangling, "未筛选的历史没有截断边");
    }

    #[test]
    fn parse_leaves_a_root_commit_with_no_parents() {
        // 根提交那行的 %P 是空的，分隔符右边直接就是记录结尾
        let sha = "d17a5a3aa7ad14e4b6ddc4bb2b7cd2a25a0e0aa5";
        let parsed = parse(format!("{sha}{FIELD_SEP}\0").as_str()).expect("该解析成功");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].sha, sha);
        assert!(
            parsed[0].parents.is_empty(),
            "没有父指针就是空列表，不该有个空串"
        );
    }

    /// 需求十第 2 步的"5 万提交首屏 < 1s"因为图视图被拆成两段：
    ///
    /// 1. 读父子 + 算出第一页的泳道：这一段仍然硬要求 < 1s，它就是列表的首屏。
    ///    泳道是按顺序推下来的，第 0 页前 200 行的结果只取决于前 200 条记录，
    ///    所以 `plan(&walk[..200])` 和全量 `plan` 的头 200 行是同一批行——不需要等整条历史算完。
    /// 2. 全历史泳道分配：这一段只量数、不设上限，实测回填 §12。
    ///    真超了再做按 HEAD 分桶的增量缓存，而不是现在就写一个没人验证过的缓存层。
    ///
    /// 跑法同 log.rs 那条：
    /// `GIT_TIDY_BENCH_REPO=<5万提交仓库> cargo test --release --lib -- --ignored --nocapture`
    #[test]
    #[ignore = "需要一个 5 万提交的本地 fixture 仓库"]
    fn graph_first_paint_on_a_large_repo_is_measured() {
        let Ok(path) = std::env::var("GIT_TIDY_BENCH_REPO") else {
            panic!("未设置 GIT_TIDY_BENCH_REPO，无法量测");
        };
        let repo = Path::new(&path);

        let started = std::time::Instant::now();
        let walk = history(repo, false).expect("读全历史父子");
        let read = started.elapsed();
        assert_eq!(walk.len(), 50_000, "fixture 应当是 5 万提交");

        let first = page(&plan(&walk[..200]), 0, 200);
        let first_paint = started.elapsed();
        assert_eq!(first.rows.len(), 200);
        println!(
            "首屏：读父子 {} ms，算前 200 行合计 {} ms（{} 条泳道宽）",
            read.as_millis(),
            first_paint.as_millis(),
            first.lanes
        );
        assert!(
            first_paint.as_millis() < 1000,
            "首屏（父子遍历 + 第一页泳道）超过 1s：{first_paint:?}"
        );

        let rows = plan(&walk);
        let all = started.elapsed();
        assert_eq!(rows.len(), 50_000);
        println!(
            "全历史泳道分配 {} ms（{} 条泳道），缓存命中后翻页不再重算",
            (all - first_paint).as_millis(),
            width(&rows)
        );
    }
}
