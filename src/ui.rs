//! 书签面板：无限嵌套的书签树 + 新增/编辑表单。
//!
//! 分组和书签都可以有子节点；树用 `parent` 指向更早出现的节点 key。
//! 新增/编辑时同一个面板切换成「名称 + 父节点 + 描述」单页表单。

use crate::editor::placed_line;
use crate::model::{Node, Store, parse_key};
use crate::{BookmarkPlugin, Draft, PLUGIN_NAME, ScanScope, VIEW_ID};
use openidea_plugin::views::{
    Body, Button, Field, FieldValue, TreeItem, View, ViewEvent, Viewport, Views,
};
use openidea_plugin::{Error, Invocation, NotificationLevel, host};
use std::collections::{HashMap, HashSet};

/// 书签文件建议加入 .gitignore 的完整说明：既作提示按钮的悬浮 title，也作点击后的通知正文。
const GITIGNORE_HINT: &str =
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

/// 递归把节点压成扁平树（父节点一定先于子节点出现）。
/// 节点是否展开：先看 `expanded` 里的显式覆盖，没有记录则用 `default_expanded`
/// （设置「默认展开」）。这样「全部展开/收起」与单击单个分组的开合共用同一份状态，
/// 刷新后不会丢，也能支持「默认收起」。
fn push_nodes(
    items: &mut Vec<TreeItem>,
    nodes: &[Node],
    parent: Option<&str>,
    expanded: &HashMap<String, bool>,
    default_expanded: bool,
    missing: &HashSet<u64>,
) {
    for node in nodes {
        let key = node.key();
        // 只有真的有子节点时才加展开箭头；叶子节点不显示。
        let mut item = TreeItem::new(&key, &node.name);
        if !node.children.is_empty() {
            let open = expanded.get(&key).copied().unwrap_or(default_expanded);
            item = item.expandable(open);
        }
        // 书签在当前文件里找不到锚点 → 打「失效」标记，提示可能来自别的分支或代码已改。
        if node.is_bookmark() && missing.contains(&node.id) {
            item = item.detail("⚠ 失效（当前分支无此行）");
        }
        if let Some(p) = parent {
            item = item.parent(p);
        }
        items.push(item);
        push_nodes(
            items,
            &node.children,
            Some(&key),
            expanded,
            default_expanded,
            missing,
        );
    }
}

const ROOT_LABEL: &str = "（根目录）";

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
fn draft_view(store: &Store, d: &Draft) -> View {
    let mut options = vec![ROOT_LABEL.to_string()];
    options.extend(store.node_paths().into_iter().map(|(_, label)| label));
    let chosen = if d.parent.is_empty() {
        ROOT_LABEL.to_string()
    } else if options.iter().any(|o| o == &d.parent) {
        d.parent.clone()
    } else {
        store
            .path_label(store.default_group_id())
            .unwrap_or_else(|| ROOT_LABEL.into())
    };
    View::new(Body::Form(vec![
        Field::new("name", "书签名", FieldValue::Text(d.name.clone())),
        Field::new(
            "parent",
            "父节点（分组或书签）",
            FieldValue::Choice(options, chosen),
        ),
        Field::new(
            "desc",
            "书签描述（可留空，不影响锚点）",
            FieldValue::Multiline(d.desc.clone()),
        ),
    ]))
    .button(Button::new("save", "保存"))
    .button(Button::new("cancel", "取消"))
    .status(if d.id.is_some() {
        "编辑书签"
    } else {
        "新增书签"
    })
}

fn tree_view(
    store: &Store,
    expanded: &HashMap<String, bool>,
    default_expanded: bool,
    missing: &HashSet<u64>,
) -> View {
    let total = store.count_bookmarks();
    let body = if total == 0 {
        Body::Message("还没有书签。在编辑器里按 Shift+Alt+D 添加。".into())
    } else {
        let mut items = Vec::new();
        push_nodes(
            &mut items,
            store.nodes(),
            None,
            expanded,
            default_expanded,
            missing,
        );
        Body::Tree(items)
    };
    // 工具栏只保留图标按钮，鼠标悬浮显示名称（title = label）：
    // 新建分组 / 导入 / 刷新 / 全部收起 / 全部展开。
    // 新增书签走编辑器右键或快捷键，编辑、删除走树条目右键。
    View::new(body)
        .button(Button::new("add-group", "新建分组").icon("plus"))
        .button(Button::new("import", "导入 Bookmark-X").icon("download"))
        .button(Button::new("refresh", "刷新").icon("refresh"))
        .button(Button::new("collapse-all", "全部收起").icon("collapse-all"))
        .button(Button::new("expand-all", "全部展开").icon("expand-all"))
        // 提示按钮：图标占位，label 是完整说明（宿主会把 label 渲染成鼠标悬浮的 title）。
        // 点一下也能弹出完整提示，方便看不到悬浮提示时查看。
        .button(Button::new("gitignore-hint", GITIGNORE_HINT).icon("info"))
        .status(&format!("{total} 个书签"))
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
        // 每次渲染现读「默认展开」设置：设置页改完立即生效，无需重启。
        let default_expanded = host::setting_bool("defaultExpanded").unwrap_or(true);
        Ok(match &self.draft {
            Some(draft) => draft_view(&store, draft),
            None => tree_view(
                &store,
                &self.expanded,
                default_expanded,
                &missing_ids(&store, ctx, &self.scan),
            ),
        })
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        match event {
            ViewEvent::Button(id) => match id.as_str() {
                // 表单按钮：保存或取消。
                "save" => {
                    self.save_draft(ctx)?;
                }
                "cancel" => {
                    self.cancel_draft(ctx);
                }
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
                    let open = id == "expand-all";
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
            },
            // 表单字段变化：实时写回草稿。
            ViewEvent::Field(key, value) => {
                if let Some(d) = self.draft.as_mut() {
                    match key.as_str() {
                        "name" => d.name = value,
                        "parent" => {
                            // 下拉框是受控组件：写回草稿后刷新一次，显示才会变成新选中的分组。
                            d.parent = value;
                            host::refresh_view(VIEW_ID);
                        }
                        "desc" => d.desc = value,
                        _ => {}
                    }
                }
            }
            // 双击书签跳转；分组不处理。
            ViewEvent::Activate(key) if key.starts_with("b:") => self.jump(ctx, &key)?,
            // 单击分组/书签前的展开箭头：写这一个节点的显式覆盖并刷新，
            // 这样任何默认值下「全部收起」后仍能单独展开某个分组。
            ViewEvent::Expand(key) => {
                self.expanded.insert(key, true);
                host::refresh_view(VIEW_ID);
            }
            ViewEvent::Collapse(key) => {
                self.expanded.insert(key, false);
                host::refresh_view(VIEW_ID);
            }
            ViewEvent::Select(key) => self.selected = Some(key),
            _ => {}
        }
        Ok(())
    }
}
