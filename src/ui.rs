//! 书签面板：无限嵌套的书签树 + 新增/编辑表单。
//!
//! 分组和书签都可以有子节点；树用 `parent` 指向更早出现的节点 key。
//! 树（src/tree.html）与新增/编辑表单（src/form.html）都是自绘 HTML 页面：
//! 状态 JSON 由占位符注入，前端通过 `openidea.postMessage` 发 JSON 消息回来。

use crate::editor::placed_line;
use crate::model::{Kind, Node, Store, parse_key};
use crate::{BookmarkPlugin, Draft, PLUGIN_NAME, ScanScope, VIEW_ID};
use openidea_plugin::views::{Body, Button, View, ViewEvent, Viewport, Views};
use openidea_plugin::{Error, Invocation, NotificationLevel, Plugin, host};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// 自绘书签树与表单的 HTML 页面（与前端同事的固定契约）；
/// 两页共用同一个状态占位符，由 Rust 替换成状态 JSON。
const TREE_HTML: &str = include_str!("tree.html");
const FORM_HTML: &str = include_str!("form.html");
const STATE_PLACEHOLDER: &str = "/*__OI_STATE__*/null";

/// 书签文件建议加入 .gitignore 的完整说明：既作提示按钮的悬浮 title，也作点击后的通知正文。
pub(crate) const GITIGNORE_HINT: &str =
    "建议把 .openidea/oi-bookmark.json 加入 .gitignore，避免切换分支时书签文件被覆盖";

/// 找出「失效书签」：锚点在对应文件里已找不到（多半是切到了别的分支、或该行代码被改）。
/// 空锚点书签按行号显示，永远不算失效。
///
/// `scan` 决定查哪些文件（见 [`ScanScope`]）：全量扫描用于进入/刷新/切分支；
/// 打字保存时只查事件里那个文件，避免每次全量读盘。
fn missing_ids(store: &Store, ctx: &Invocation, scan: &ScanScope) -> HashSet<u64> {
    let Some(project) = ctx.project() else {
        return HashSet::new();
    };
    let mut text_cache: HashMap<&str, Option<String>> = HashMap::new();
    let mut missing = HashSet::new();
    let limit = scan.paths();
    let mut stack: Vec<&Node> = store.nodes().iter().collect();
    while let Some(node) = stack.pop() {
        stack.extend(node.children.iter());
        if !node.is_bookmark() || node.anchor.trim().is_empty() {
            continue;
        }
        // 限定路径时，跳过不在范围内的书签。
        if let Some(limit) = limit {
            if !limit.contains(&node.path) {
                continue;
            }
        }
        let text = text_cache
            .entry(node.path.as_str())
            .or_insert_with(|| project.read_file(&node.path).ok());
        // 文件读不到（不存在/被删）也算失效；能读到但锚点找不到同样失效。
        let stale = match text {
            Some(text) => placed_line(text, node).is_none(),
            None => true,
        };
        if stale {
            missing.insert(node.id);
        }
    }
    missing
}

/// 注入 `src/tree.html` 的整棵树状态（camelCase，与前端约定的形状）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TreeState<'a> {
    nodes: Vec<TreeStateNode>,
    selected: Option<&'a str>,
    scroll_top: u32,
    /// 顶部搜索框的查询词（前端过滤用，重绘时回显）。
    search_query: &'a str,
    /// 顶部提示按钮的完整说明（原 GITIGNORE_HINT）。
    gitignore_hint: &'a str,
}

/// 前端树里的一行节点。`nodes` 按显示顺序（前序、深度优先）摊平，父节点一定在前。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TreeStateNode {
    key: String,
    parent: Option<String>,
    name: String,
    kind: Kind,
    depth: u32,
    has_children: bool,
    expanded: bool,
    stale: bool,
}

/// 按前序把整棵树摊平成前端要的状态（所有节点都带上，祖先收起的分支由前端隐藏）。
/// 展开状态：先看 `expanded` 里的显式覆盖，没有记录则用 `default_expanded`
/// （设置「默认展开」）。这样「全部展开/收起」与单击单个分组的开合共用同一份状态，
/// 刷新后不会丢，也能支持「默认收起」。
fn push_state_nodes(
    nodes: &[Node],
    parent: Option<&str>,
    depth: u32,
    expanded: &HashMap<String, bool>,
    default_expanded: bool,
    missing: &HashSet<u64>,
    out: &mut Vec<TreeStateNode>,
) {
    for node in nodes {
        let key = node.key();
        let has_children = !node.children.is_empty();
        out.push(TreeStateNode {
            key: key.clone(),
            parent: parent.map(str::to_string),
            name: node.name.clone(),
            kind: node.kind,
            depth,
            has_children,
            // 只有真的有子节点才谈展开；叶子节点给 false 即可。
            expanded: has_children && expanded.get(&key).copied().unwrap_or(default_expanded),
            // 书签在当前文件里找不到锚点 → 标「失效」，提示可能来自别的分支或代码已改。
            stale: node.is_bookmark() && missing.contains(&node.id),
        });
        push_state_nodes(
            &node.children,
            Some(&key),
            depth + 1,
            expanded,
            default_expanded,
            missing,
            out,
        );
    }
}

/// 把状态 JSON 注入自绘页面：`<` 转成 \u003c，防止 `</script>` 提前结束脚本。
fn html_with_state(html: &str, json: &str) -> String {
    html.replace(STATE_PLACEHOLDER, &json.replace('<', "\\u003c"))
}

/// 注入 `src/form.html` 的表单状态（camelCase，与前端约定的形状）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FormState<'a> {
    title: &'a str,
    name: &'a str,
    desc: &'a str,
    /// 当前选中的父节点 key；None 表示根目录。
    parent_key: Option<String>,
    /// 编辑目标自己的 key：前端据此禁用「自己及自己的后代」作父节点。
    self_key: Option<String>,
    /// 全树的候选节点（分组和书签都在内），前端渲染成级联选择。
    nodes: Vec<FormNode>,
}

/// 表单候选里的一个节点：前端按 `parent` 逐级展开成级联选择。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FormNode {
    key: String,
    parent: Option<String>,
    name: String,
    kind: Kind,
    depth: u32,
    has_children: bool,
}

/// 按前序把整棵树摊平成表单候选（所有节点都带上，父节点一定在前）。
fn push_form_nodes(nodes: &[Node], parent: Option<&str>, depth: u32, out: &mut Vec<FormNode>) {
    for node in nodes {
        let key = node.key();
        out.push(FormNode {
            key: key.clone(),
            parent: parent.map(str::to_string),
            name: node.name.clone(),
            kind: node.kind,
            depth,
            has_children: !node.children.is_empty(),
        });
        push_form_nodes(&node.children, Some(&key), depth + 1, out);
    }
}

/// 自绘页面（src/tree.html / src/form.html）→ 插件 的 JSON 消息。
/// 单词标签不变（select/scroll…），多词是 kebab-case（form-state 等）；
/// 未知类型或解析失败一律忽略。
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum ViewMessage {
    Select {
        key: String,
    },
    Activate {
        key: String,
    },
    Expand {
        key: String,
    },
    Collapse {
        key: String,
    },
    Scroll {
        top: f64,
    },
    /// 顶部搜索框输入：只记下查询词，不刷新（前端自己过滤）。
    Search {
        query: String,
    },
    /// 自绘顶部工具栏的按钮：action 对应 6 个自绘按钮 id
    /// （add-group / import / refresh / collapse-all / expand-all / gitignore-hint）。
    Toolbar {
        action: String,
    },
    Context {
        key: String,
        action: String,
    },
    Move {
        key: String,
        #[serde(default)]
        parent: Option<String>,
        index: usize,
    },
    /// 表单输入变化（前端已防抖）：同步草稿，重绘后已输入内容不丢。
    FormState {
        name: String,
        desc: String,
        parent: Option<String>,
    },
    /// 表单「保存」：先同步草稿再走 save_draft，保证点保存时的值就是保存值。
    FormSave {
        name: String,
        desc: String,
        parent: Option<String>,
    },
    /// 表单「取消」。
    FormCancel,
}

/// 滚动位置：前端可能发小数；负数和非有限数按 0，过大的值封顶到 u32。
fn scroll_top(top: f64) -> u32 {
    if top.is_finite() && top > 0.0 {
        top.min(u32::MAX as f64) as u32
    } else {
        0
    }
}

/// HTML 树右键菜单的 action → 已有命令 id（复用同一套命令与参数约定）。
fn context_command(action: &str) -> Option<&'static str> {
    Some(match action {
        "add-bookmark" => "create-bookmark",
        "add-group" => "new-group",
        "jump" => "jump-to-bookmark",
        "edit" => "edit-bookmark",
        "rename" => "rename-item",
        "delete" => "delete-item",
        "move-up" => "move-item-up",
        "move-down" => "move-item-down",
        _ => return None,
    })
}

/// 收集所有「有子节点」的节点 key（分组或带子书签的书签），供「全部收起」使用。
fn collect_parent_keys(nodes: &[Node], out: &mut Vec<String>) {
    for node in nodes {
        if !node.children.is_empty() {
            out.push(node.key());
            collect_parent_keys(&node.children, out);
        }
    }
}

// 表单和书签树各自构建，避免空列表时仍生成整棵树。
fn draft_view(store: &Store, d: &Draft) -> Result<View, Error> {
    // 父节点 key：草稿直接存唯一 key（不再经路径名往返，同名分组也不会认错）；
    // None 表示根目录，key 已失效时也按根目录处理（与保存时的降级规则一致）。
    let parent_key = d
        .parent_key
        .clone()
        .filter(|key| store.parent_id_by_key(key).is_some());
    // 编辑目标自己的 key：前端据此禁用「自己及自己的后代」作父节点。
    let self_key = d.id.and_then(|id| store.find_node(id)).map(|n| n.key());
    let mut nodes = Vec::new();
    push_form_nodes(store.nodes(), None, 0, &mut nodes);
    let title = if d.id.is_some() {
        "编辑书签"
    } else {
        "新增书签"
    };
    let json = serde_json::to_string(&FormState {
        title,
        name: &d.name,
        desc: &d.desc,
        parent_key,
        self_key,
        nodes,
    })
    .map_err(|e| Error::Failed(format!("生成书签表单状态失败：{e}")))?;
    // 保存/取消按钮改由表单页面自己提供，标题仍放状态栏。
    Ok(View::new(Body::Html(html_with_state(FORM_HTML, &json))).status(title))
}

fn tree_view(
    store: &Store,
    expanded: &HashMap<String, bool>,
    default_expanded: bool,
    missing: &HashSet<u64>,
    selected: Option<&str>,
    scroll_top: u32,
    search_query: &str,
) -> Result<View, Error> {
    let total = store.count_bookmarks();
    // 空书签时也渲染自绘 HTML：顶部工具栏和搜索框要一直在，占位文字由前端显示。
    // 新库自动建的「默认」分组不露出：0 个书签且只有它一个分组时 nodes 为空，前端显示占位。
    // 但用户通过工具栏「新建分组」建出额外分组后要能看到树，否则刚建的分组立刻就不见了。
    let nodes = if total == 0 && store.group_count() <= 1 {
        Vec::new()
    } else {
        let mut nodes = Vec::new();
        push_state_nodes(
            store.nodes(),
            None,
            0,
            expanded,
            default_expanded,
            missing,
            &mut nodes,
        );
        nodes
    };
    let state = TreeState {
        nodes,
        selected,
        scroll_top,
        search_query,
        gitignore_hint: GITIGNORE_HINT,
    };
    // 状态字符串里可能含 `<`：先转义成 \u003c，防止 `</script>` 提前结束脚本。
    let json = serde_json::to_string(&state)
        .map_err(|e| Error::Failed(format!("生成书签树状态失败：{e}")))?;
    // 顶部工具栏（原 6 个按钮 + 搜索框）改由 tree.html 自绘，原生 View.toolbar 留空。
    Ok(View::new(Body::Html(html_with_state(TREE_HTML, &json))).status(&format!("{total} 个书签")))
}

impl BookmarkPlugin {
    fn selected_id(&self) -> Option<u64> {
        self.selected
            .as_deref()
            .and_then(parse_key)
            .map(|(_, id)| id)
    }

    /// 仅当当前选中的是书签（`b:<id>`）时返回其 id，供「编辑」使用。
    fn selected_bookmark_id(&self) -> Option<u64> {
        self.selected
            .as_deref()
            .and_then(parse_key)
            .filter(|(kind, _)| *kind == 'b')
            .map(|(_, id)| id)
    }

    /// 处理自绘 HTML 页面（树/表单）发来的 JSON 消息：解析失败或未知类型一律忽略。
    fn handle_view_message(&mut self, text: &str, ctx: &Invocation) -> Result<(), Error> {
        let Ok(msg) = serde_json::from_str::<ViewMessage>(text) else {
            return Ok(());
        };
        match msg {
            ViewMessage::Select { key } => self.selected = Some(key),
            // 书签才跳转，分组忽略（与原生 Activate 行为一致）。
            ViewMessage::Activate { key } => {
                if key.starts_with("b:") {
                    self.jump(ctx, &key)?;
                }
            }
            // 展开/收起只改状态，不刷新视图：前端会立即自己更新，刷新反而重载 iframe 丢滚动位置。
            ViewMessage::Expand { key } => self.set_expanded(key, true, false),
            ViewMessage::Collapse { key } => self.set_expanded(key, false, false),
            ViewMessage::Scroll { top } => self.tree_scroll = scroll_top(top),
            // 搜索框只记查询词不刷新：前端自己按词过滤，重绘时状态里会带回它。
            ViewMessage::Search { query } => self.tree_search = query,
            // 自绘工具栏的按钮与原来的原生按钮走同一份逻辑。
            ViewMessage::Toolbar { action } => self.handle_view_action(&action, ctx)?,
            ViewMessage::Context { key, action } => {
                if let Some(cmd) = context_command(&action) {
                    self.run_command(cmd, ctx, Some(&key))?;
                }
            }
            ViewMessage::Move { key, parent, index } => {
                self.move_item_to(ctx, &key, parent.as_deref(), index)?;
            }
            // 表单输入变化：只同步草稿不刷新（刷新会重载 iframe 反而丢焦点），
            // 这样外部事件触发重绘时，用户已输入的内容不会丢。
            ViewMessage::FormState { name, desc, parent } => {
                self.sync_form_draft(name, desc, parent);
            }
            // 表单保存：先同步（点保存那一刻的值就是保存值，避免防抖消息竞态），
            // 再走既有 save_draft（判空、失效校验、保存、刷新、通知一体）。
            ViewMessage::FormSave { name, desc, parent } => {
                self.sync_form_draft(name, desc, parent);
                self.save_draft(ctx)?;
            }
            ViewMessage::FormCancel => self.cancel_draft(ctx),
        }
        Ok(())
    }

    /// 执行视图按钮动作：承接原 `ViewEvent::Button` 的全部分支，也是自绘工具栏 `toolbar`
    /// 消息的入口（action 对应 6 个自绘按钮 id：add-group / import / refresh /
    /// collapse-all / expand-all / gitignore-hint）。
    /// `add` / `edit` / `delete` 是原 `ViewEvent::Button` 的历史兼容分支（没有自绘按钮
    /// producer），不要删它们；未知 action 忽略。
    fn handle_view_action(&mut self, action: &str, ctx: &Invocation) -> Result<(), Error> {
        match action {
            // 选中任意节点时，新建的书签/分组落到该节点下面。
            "add" => {
                self.create_bookmark(ctx, self.selected_id())?;
            }
            "add-group" => {
                self.new_group(ctx, self.selected_id())?;
            }
            "import" => {
                self.import_bookmarks(ctx)?;
            }
            "edit" => {
                if let Some(id) = self.selected_bookmark_id() {
                    self.edit_bookmark(ctx, Some(&id.to_string()))?;
                }
            }
            "delete" => {
                if let Some(key) = self.selected.clone() {
                    self.delete_item(ctx, &key)?;
                }
            }
            "refresh" => {
                // 用户主动刷新：强制重读书签文件，拉齐外部改动后再重绘。
                self.refresh(ctx, true);
                self.refresh_editor_markers(ctx);
            }
            // 全部展开/收起：给当前所有「有子节点」的 key 写显式覆盖。
            // 不能只清空覆盖回到默认——默认收起(false)时清空反而会让它们全部展开。
            "collapse-all" | "expand-all" => {
                let open = action == "expand-all";
                let root = ctx.project().map(|p| p.root()).transpose()?;
                self.expanded.clear();
                if let Some(root) = root {
                    let store = Store::load(&root);
                    let mut keys = Vec::new();
                    collect_parent_keys(store.nodes(), &mut keys);
                    self.expanded.extend(keys.into_iter().map(|k| (k, open)));
                }
                host::refresh_view(VIEW_ID);
            }
            // 提示按钮：弹出完整说明（鼠标悬浮提示之外的兜底查看方式）。
            "gitignore-hint" => {
                host::notify(NotificationLevel::Info, PLUGIN_NAME, GITIGNORE_HINT);
            }
            _ => {}
        }
        Ok(())
    }

    /// 把表单页报来的 name/desc/parent 写回草稿；没有草稿（表单已关）时忽略。
    /// 父节点直接存前端报来的唯一 key（`Option<String>`，None 即根目录），
    /// 保存时再校验它确实指向存在的节点；无效 key 按根目录降级。
    fn sync_form_draft(&mut self, name: String, desc: String, parent: Option<String>) {
        let Some(d) = self.draft.as_mut() else {
            return;
        };
        d.name = name;
        d.desc = desc;
        d.parent_key = parent;
    }

    /// 写入一个节点的显式展开覆盖，并按需请求宿主重绘。
    /// 自绘 HTML 发来的消息不重绘（前端已就地更新，刷新会重载 iframe 丢滚动位置）。
    fn set_expanded(&mut self, key: String, expanded: bool, refresh: bool) {
        self.expanded.insert(key, expanded);
        if refresh {
            host::refresh_view(VIEW_ID);
        }
    }
}

impl Views for BookmarkPlugin {
    fn render(
        &mut self,
        _view: &str,
        _viewport: Option<Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        let root = match ctx.project() {
            Some(project) => project.root()?,
            None => return Ok(View::message("请先打开一个项目")),
        };
        let store = Store::load(&root);
        // 书签文件损坏时给出可理解的错误态，不能显示成「还没有书签」诱导用户覆盖。
        if let Some(message) = Store::load_error(&root) {
            // 原生 View 工具栏没有其它入口了，损坏态留一个「刷新」按钮让用户重试。
            return Ok(
                View::message(message).button(Button::new("refresh", "刷新").icon("refresh"))
            );
        }
        // 每次渲染现读「默认展开」设置：设置页改完立即生效，无需重启。
        let default_expanded = host::setting_bool("defaultExpanded").unwrap_or(true);
        Ok(match &self.draft {
            Some(draft) => draft_view(&store, draft)?,
            None => tree_view(
                &store,
                &self.expanded,
                default_expanded,
                &missing_ids(&store, ctx, &self.scan),
                self.selected.as_deref(),
                self.tree_scroll,
                self.tree_search.as_str(),
            )?,
        })
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        match event {
            // 原生按钮（损坏错误态的「刷新」）与自绘工具栏消息共用同一份动作分发。
            ViewEvent::Button(id) => self.handle_view_action(&id, ctx)?,
            // 自绘 HTML 页面（树/表单）发来的 JSON 消息（契约见 src/tree.html、src/form.html）。
            ViewEvent::Message(text) => self.handle_view_message(&text, ctx)?,
            // 双击书签跳转；分组不处理。
            ViewEvent::Activate(key) if key.starts_with("b:") => self.jump(ctx, &key)?,
            // 单击分组/书签前的展开箭头：写这一个节点的显式覆盖并刷新，
            // 这样任何默认值下「全部收起」后仍能单独展开某个分组。
            ViewEvent::Expand(key) => self.set_expanded(key, true, true),
            ViewEvent::Collapse(key) => self.set_expanded(key, false, true),
            ViewEvent::Select(key) => self.selected = Some(key),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::scroll_top;

    #[test]
    fn scroll_top_clamps_negative_and_non_finite() {
        assert_eq!(scroll_top(0.0), 0);
        assert_eq!(scroll_top(120.5), 120);
        assert_eq!(scroll_top(-1.0), 0);
        assert_eq!(scroll_top(f64::NAN), 0);
        assert_eq!(scroll_top(f64::INFINITY), 0);
        assert_eq!(scroll_top(f64::NEG_INFINITY), 0);
        assert_eq!(scroll_top(1e30), u32::MAX);
    }
}
