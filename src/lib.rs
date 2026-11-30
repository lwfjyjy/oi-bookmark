//! oi-bookmark：插件入口。
//!
//! 负责命令分发与「新建 / 重命名 / 删除 / 跳转 / 导入」这些写操作。
//! 面板在 `ui`，编辑器标记在 `editor`，数据在 `model`，旧版解析在 `oi_bookmark`。
//!
//! 稳定性说明：本插件只在 `activate` 里**尽力**订阅少量事件（文档改动/保存/文件变化/
//! 分支切换），用于实时刷新书签树的「失效」标记；所有订阅都 `let _ =` 忽略失败并降级，
//! 不因缺权或异常而崩溃，写操作仍只在用户主动触发的命令里执行。

mod editor;
mod model;
mod oi_bookmark;
mod ui;

use model::{Kind, Node, Store, parse_key};
use std::collections::HashSet;

use editor::{cursor_line, placed_line, placements};
use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, NotificationLevel, PickItem, Plugin, host,
    register_plugin,
};

/// 插件显示名（通知标题用）。
const PLUGIN_NAME: &str = "oi-bookmark";
const VIEW_ID: &str = "bookmarks";

/// 把静态文案变成插件错误（显示为「… failed: …」）。
fn failed(text: &str) -> Error {
    Error::Failed(text.to_string())
}

/// 新增/编辑书签时的表单草稿：名称、父节点、描述放在同一个表单里编辑。
pub(crate) struct Draft {
    pub id: Option<u64>,
    /// 父节点的完整路径名（空字符串表示根目录）。
    pub parent: String,
    pub name: String,
    pub desc: String,
    pub path: String,
    pub line: u32,
    pub anchor: String,
}

/// 插件状态：树里最后选中的条目 key，以及正在编辑的表单草稿。
#[derive(Default)]
pub struct BookmarkPlugin {
    pub(crate) selected: Option<String>,
    pub(crate) draft: Option<Draft>,
    /// 被显式收起的节点 key 集合（g:/b:）。为空表示全部展开（默认）。
    /// 「全部展开/收起」与单击单个分组的展开箭头都改这一份状态，刷新后保持一致。
    pub(crate) collapsed: HashSet<String>,
    /// 是否已提示过「自动刷新装订区图标需要 ide.commands 权限」，避免每次保存都弹。
    refresh_warned: std::cell::Cell<bool>,
}

impl BookmarkPlugin {
    /// 取当前窗口的项目根。
    fn root(ctx: &Invocation) -> Result<String, Error> {
        ctx.project()
            .ok_or_else(|| failed("请先打开一个项目"))?
            .root()
    }

    /// 新建书签：取当前编辑器光标所在行；`parent` 是选中的父节点。
    pub(crate) fn create_bookmark(
        &mut self,
        ctx: &Invocation,
        parent: Option<u64>,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let editor = ctx
            .editor()
            .ok_or_else(|| failed("请先在编辑器中打开一个文件"))?;
        let path = editor.path();
        let doc = editor.document()?;
        let line = cursor_line(&editor);
        let text = doc
            .text
            .lines()
            .nth(line as usize)
            .unwrap_or("")
            .trim()
            .to_string();

        let store = Store::load(&root);
        // 同一行已经有书签：直接打开编辑，避免重复添加。
        let marks = store.marks_for_path(&path);
        if let Some((mark, _)) =
            placements(doc.text.lines(), &marks).find(|(_, placed)| *placed == line)
        {
            return self.open_bookmark_draft(&store, mark);
        }

        // 默认名：行内容（过长截断）；空行时用文件名。
        let default_name = if text.is_empty() {
            std::path::Path::new(&path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("书签")
                .to_string()
        } else {
            text.chars().take(40).collect()
        };

        // 父节点下拉框默认选中当前树上选中的节点；没选就放默认分组。
        let parent_label = parent
            .and_then(|id| store.path_label(id))
            .or_else(|| store.path_label(store.default_group_id()))
            .unwrap_or_default();
        self.draft = Some(Draft {
            id: None,
            parent: parent_label,
            name: default_name,
            desc: String::new(),
            path,
            line,
            anchor: text,
        });
        self.reveal_draft()?;
        Ok(None)
    }

    /// 显示/刷新书签面板中的表单。
    fn reveal_draft(&self) -> Result<(), Error> {
        host::reveal_view(VIEW_ID)?;
        host::refresh_view(VIEW_ID);
        Ok(())
    }

    /// 保存表单：`id` 为空时新增，否则更新（含移动父节点）。
    pub(crate) fn save_draft(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        // 名称无效时保留表单，以便直接修改后重试。
        if self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.name.trim().is_empty())
        {
            return Err(failed("书签名不能为空"));
        }
        let Some(draft) = self.draft.take() else {
            return Ok(None);
        };
        let name = draft.name.trim().to_owned();
        let desc = draft.desc.trim().to_owned();
        let root = Self::root(ctx)?;
        let mut store = Store::load(&root);
        // 下拉框存的是路径名；找不到就当根目录。
        let parent = store.id_for_path(&draft.parent);
        match draft.id {
            Some(id) => {
                let node = store
                    .find_node_mut(id)
                    .ok_or_else(|| failed("书签不存在"))?;
                node.name = name;
                node.desc = desc;
                if store.parent_of(id) != parent {
                    store.move_node(id, parent);
                }
            }
            None => {
                let id = store.new_id();
                store.add_node(
                    parent,
                    Node {
                        id,
                        name,
                        kind: Kind::Bookmark,
                        desc,
                        path: draft.path,
                        line: draft.line,
                        anchor: draft.anchor,
                        children: Vec::new(),
                    },
                );
            }
        }
        store.save(&root);
        self.refresh(ctx, false);
        self.refresh_editor_markers(ctx);
        host::notify(
            NotificationLevel::Info,
            PLUGIN_NAME,
            if draft.id.is_some() {
                "书签已更新"
            } else {
                "已添加书签"
            },
        );
        Ok(None)
    }

    /// 取消表单，恢复书签树。
    pub(crate) fn cancel_draft(&mut self, ctx: &Invocation) {
        self.draft = None;
        self.refresh(ctx, false);
    }

    /// 新建分组；`parent` 是选中的父节点（分组或书签都能当父节点）。
    pub(crate) fn new_group(
        &mut self,
        ctx: &Invocation,
        parent: Option<u64>,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let Some(name) = host::input("分组名称", Some("新分组"))? else {
            return Ok(None);
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(failed("分组名称不能为空"));
        }
        let mut store = Store::load(&root);
        store.add_group(&name, parent);
        store.save(&root);
        self.refresh(ctx, false);
        Ok(None)
    }

    /// 重命名分组或书签；`key` 来自视图条目右键菜单（`g:<id>` / `b:<id>`）。
    pub(crate) fn rename_item(
        &mut self,
        ctx: &Invocation,
        key: &str,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let (_, id) = parse_key(key).ok_or_else(|| failed("无效的条目"))?;
        let mut store = Store::load(&root);
        let node = store
            .find_node_mut(id)
            .ok_or_else(|| failed("条目不存在"))?;
        let Some(name) = host::input("新名称", Some(&node.name))? else {
            return Ok(None);
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(failed("名称不能为空"));
        }
        node.name = name;
        store.save(&root);
        self.refresh(ctx, false);
        self.refresh_editor_markers(ctx);
        Ok(None)
    }

    /// 在同一层级内上移/下移条目（`key` 来自右键菜单 `g:<id>`/`b:<id>`）。
    pub(crate) fn move_item_relative(
        &mut self,
        ctx: &Invocation,
        key: &str,
        up: bool,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let (_, id) = parse_key(key).ok_or_else(|| failed("无效的条目"))?;
        let mut store = Store::load(&root);
        // 已在边界时给出提示，避免用户以为点了没反应。
        if !store.reorder_sibling(id, up) {
            return Err(failed(if up {
                "已经在最前面，无法上移"
            } else {
                "已经在最后面，无法下移"
            }));
        }
        store.save(&root);
        self.refresh(ctx, false);
        Ok(None)
    }

    /// 删除分组或书签（连同其所有子节点）。
    pub(crate) fn delete_item(
        &mut self,
        ctx: &Invocation,
        key: &str,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let (kind, id) = parse_key(key).ok_or_else(|| failed("无效的条目"))?;
        let mut store = Store::load(&root);
        if kind == 'g' && store.group_count() <= 1 {
            return Err(failed("至少要保留一个分组"));
        }
        if !host::confirm("删除", "确定删除所选项目及其子项吗？")? {
            return Ok(None);
        }
        if !store.remove_node(id) {
            return Err(failed("条目不存在"));
        }
        store.save(&root);
        self.refresh(ctx, false);
        self.refresh_editor_markers(ctx);
        Ok(None)
    }

    /// 跳转到书签：优先匹配锚点所在行；锚点找不到时提示用户，不跳到错误行。
    pub(crate) fn jump(&mut self, ctx: &Invocation, key: &str) -> Result<(), Error> {
        let root = Self::root(ctx)?;
        let (kind, id) = parse_key(key).ok_or_else(|| failed("无效的条目"))?;
        if kind != 'b' {
            return Ok(());
        }
        let store = Store::load(&root);
        let mark = store
            .find_bookmark(id)
            .ok_or_else(|| failed("书签不存在"))?;
        // 读当前文件文本，按锚点定位；非空锚点找不到时提示而不是跳错行。
        let placed = ctx
            .project()
            .and_then(|p| p.read_file(&mark.path).ok())
            .map(|text| placed_line(&text, mark));
        match placed {
            Some(Some(line)) => host::open_location(&mark.path, line, 0)?,
            Some(None) => {
                return Err(failed(
                    "锚点已不在当前文件中（可能切到了别的分支或该行已被修改），请重新添加书签",
                ));
            }
            // 读不到文件时退回记录行号，尽量跳过去。
            None => host::open_location(&mark.path, mark.line, 0)?,
        }
        Ok(())
    }

    /// 导入 IDEA 版 Bookmark-X 的书签文件（`.idea` 或 `.openidea` 下的 SuperBookmarkState.xml）。
    pub(crate) fn import_bookmarks(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let project = ctx.project().ok_or_else(|| failed("请先打开一个项目"))?;

        // 依次尝试两个可能的位置，取第一个能读到的（用绝对路径，宿主与 mock 都按项目根解析）。
        let (rel, xml) = [
            ".idea/SuperBookmarkState.xml",
            ".openidea/SuperBookmarkState.xml",
        ]
        .into_iter()
        .find_map(|rel| {
            let abs = format!("{}/{}", root.trim_end_matches('/'), rel);
            project.read_file(&abs).ok().map(|xml| (rel, xml))
        })
        .ok_or_else(|| failed("没找到 .idea 或 .openidea 下的 SuperBookmarkState.xml"))?;

        let marks = oi_bookmark::parse(&xml);
        if marks.is_empty() {
            return Err(failed("该文件里没有可导入的书签"));
        }
        let question = format!(
            "将从 {rel} 导入 {} 个书签，追加到当前项目。继续？",
            marks.len()
        );
        if !host::confirm("导入 Bookmark-X 书签", &question)? {
            return Ok(None);
        }

        let mut store = Store::load(&root);
        let count = marks.len();
        let mut imported = 0;
        // 先索引旧书签，再记录本次导入的位置；同一位置仍由首条记录占用。
        let mut occupied: HashSet<_> = store
            .bookmarks()
            .map(|m| (m.path.clone(), m.line))
            .collect();
        for pm in marks {
            let path = absolute_path(&root, &pm.file);
            if !occupied.insert((path.clone(), pm.line)) {
                continue;
            }
            // 多层分组在解析阶段已拍平成 `A / B`，这里按路径建出嵌套分组。
            let group = store.ensure_group_path(&pm.group);
            let id = store.new_id();
            store.add_node(
                Some(group),
                Node {
                    id,
                    name: pm.name,
                    kind: Kind::Bookmark,
                    desc: pm.desc.clone(),
                    path,
                    line: pm.line,
                    anchor: pm.desc,
                    children: Vec::new(),
                },
            );
            imported += 1;
        }
        let skipped = count - imported;
        store.save(&root);
        self.refresh(ctx, false);
        host::notify(
            NotificationLevel::Info,
            PLUGIN_NAME,
            &format!("已导入 {imported} 个书签（跳过重复 {skipped} 个，共 {count} 个）"),
        );
        Ok(None)
    }

    /// 编辑书签：`arg` 是书签 id（行号槽图标点击传入）；为空时取光标所在行的书签（编辑器右键菜单）。
    pub(crate) fn edit_bookmark(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let store = Store::load(&root);
        // 无有效 ID 时沿用编辑器菜单的原始行号查找，不改变现有匹配规则。
        let mark = match arg
            .and_then(|s| s.parse().ok())
            .and_then(|id| store.find_bookmark(id))
        {
            Some(mark) => mark,
            None => {
                let editor = ctx
                    .editor()
                    .ok_or_else(|| failed("请先把光标放到书签所在行"))?;
                store
                    .mark_at(&editor.path(), cursor_line(&editor))
                    .ok_or_else(|| failed("这一行没有书签"))?
            }
        };
        self.open_bookmark_draft(&store, mark)
    }

    fn open_bookmark_draft(&mut self, store: &Store, mark: &Node) -> Result<Option<String>, Error> {
        let parent = store
            .parent_of(mark.id)
            .and_then(|id| store.path_label(id))
            .unwrap_or_default();
        self.draft = Some(Draft {
            id: Some(mark.id),
            parent,
            name: mark.name.clone(),
            desc: mark.desc.clone(),
            path: mark.path.clone(),
            line: mark.line,
            anchor: mark.anchor.clone(),
        });
        self.reveal_draft()?;
        Ok(None)
    }

    /// 点击行号槽书签图标后的操作菜单。
    pub(crate) fn bookmark_actions(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let id = arg
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| failed("无效的书签"))?;
        let items = [
            PickItem::new("edit", "编辑书签"),
            PickItem::new("delete", "删除书签"),
            PickItem::new("jump", "跳转到书签"),
        ];
        match host::pick("书签操作", &items)?.as_deref() {
            Some("edit") => self.edit_bookmark(ctx, Some(&id.to_string())),
            Some("delete") => self.delete_item(ctx, &format!("b:{id}")),
            Some("jump") => {
                self.jump(ctx, &format!("b:{id}"))?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// 刷新书签视图并重设当前文件的行尾标记。
    /// `force` 为真时先强制重读书签文件（用户点「刷新」按钮，用于拉齐外部改动）；
    /// 为假时沿用内存缓存（自身增删改后刷新，无需重读）。
    pub(crate) fn refresh(&self, ctx: &Invocation, force: bool) {
        if force {
            if let Some(root) = ctx.project().and_then(|p| p.root().ok()) {
                let _ = Store::reload(&root);
            }
        }
        host::refresh_view(VIEW_ID);
        self.apply_decorations(ctx);
    }
}

/// 把 `$PROJECT_DIR$/rel` 形式的路径转成绝对路径；不是该形式就原样返回。
fn absolute_path(root: &str, file: &str) -> String {
    let root = root.trim_end_matches('/');
    match file.strip_prefix("$PROJECT_DIR$/") {
        Some(rel) => format!("{root}/{rel}"),
        None => match file.strip_prefix("$PROJECT_DIR$\\") {
            Some(rel) => format!("{root}/{}", rel.replace('\\', "/")),
            None => file.to_string(),
        },
    }
}

impl Plugin for BookmarkPlugin {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            // 从树条目右键发起时 arg 是 `g:<id>` / `b:<id>`；快捷键/编辑器菜单时是 None。
            "create-bookmark" => {
                let parent = arg.and_then(parse_key).map(|(_, id)| id);
                self.create_bookmark(ctx, parent)
            }
            "new-group" => self.new_group(ctx, arg.and_then(parse_key).map(|(_, id)| id)),
            "import-bookmarks" => self.import_bookmarks(ctx),
            "bookmark-actions" => self.bookmark_actions(ctx, arg),
            "edit-bookmark" => self.edit_bookmark(ctx, arg),
            "rename-item" => self.rename_item(ctx, arg.ok_or_else(|| failed("缺少条目参数"))?),
            "delete-item" => self.delete_item(ctx, arg.ok_or_else(|| failed("缺少条目参数"))?),
            "move-item-up" => {
                self.move_item_relative(ctx, arg.ok_or_else(|| failed("缺少条目参数"))?, true)
            }
            "move-item-down" => {
                self.move_item_relative(ctx, arg.ok_or_else(|| failed("缺少条目参数"))?, false)
            }
            "jump-to-bookmark" => {
                self.jump(ctx, arg.ok_or_else(|| failed("缺少条目参数"))?)?;
                Ok(None)
            }
            other => Err(Error::NotFound(format!("command {other}"))),
        }
    }

    /// 尽力订阅会改变「锚点是否失效」的事件；任何一项订阅失败都忽略（降级为手动刷新）。
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        // 重新激活（含被回收后重建）时内存缓存已失效，先读一次盘，保证拿到最新书签。
        if let Ok(projects) = host::projects() {
            if let Some(root) = projects.first().and_then(|p| p.root().ok()) {
                let _ = Store::reload(&root);
            }
        }
        // 文档改动：覆盖所有路径（打字/切分支内容变化都会命中）。
        let _ = host::subscribe_paths("document-changed", &["**/*"]);
        // 保存、文件增删、分支切换：体积小、频率低，也能触发失效标记刷新。
        let _ = host::subscribe(EventKind::FileSaved);
        let _ = host::subscribe(EventKind::FilesChanged);
        let _ = host::subscribe(EventKind::VcsChanged);
        Ok(())
    }

    /// 收到上述任一事件就刷新书签面板，让「失效」标记与当前文件内容保持一致。
    /// `refresh_view` 只是标记视图待重绘，不会在此同步重渲染，频繁事件也不会阻塞输入。
    fn handle_events(&mut self, _events: &[Event], _ctx: &Invocation) {
        host::refresh_view(VIEW_ID);
    }
}

register_plugin!(BookmarkPlugin, views, language_features, providers);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::GUTTER_ICON;
    use openidea_plugin::language_features::{Document, LanguageFeatures};
    use openidea_plugin::mock::MockHost;
    use openidea_plugin::providers::Providers;
    use openidea_plugin::views::{Body, ViewEvent, Views};

    /// 装一个带 /proj 项目与 a.rs 编辑器、所需能力的模拟宿主。
    fn mock() -> MockHost {
        let host =
            MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
        host.set_project_root(Some("/proj"));
        host.add_file("/proj/a.rs", "fn main() {}\n");
        host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
        host
    }

    /// 添加一个书签：填表单的两个字段后保存。
    fn add(plugin: &mut BookmarkPlugin, host: &MockHost, name: &str, desc: &str) {
        plugin.create_bookmark(&host.invocation(), None).unwrap();
        let draft = plugin.draft.as_mut().unwrap();
        draft.name = name.into();
        draft.desc = desc.into();
        plugin.save_draft(&host.invocation()).unwrap();
    }

    #[test]
    fn create_bookmark_persists_and_renders() {
        let host = mock();
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "main 函数");

        // 已按项目写入 storage。
        assert!(host.storage().keys().any(|k| k == "oi-bookmark:/proj"));

        // 树里应是「一个分组 + 一个书签」。
        let view = plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap();
        match view.body {
            Body::Tree(items) => assert_eq!(items.len(), 2),
            _ => panic!("有书签时应渲染为树"),
        }
    }

    #[test]
    fn marks_stale_bookmark_in_tree_when_anchor_missing() {
        // 打签后把文件内容整行改掉（模拟切到别的分支），树的该书签条目应带「失效」detail。
        let host = mock();
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        // 文件变成完全不同的内容，锚点 "fn main() {}" 不再存在。
        host.open_editor("/proj/a.rs", "rust", "fn other() {}\n", &[(0, 0, 0, 0)]);
        let view = plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap();
        let stale = match view.body {
            Body::Tree(items) => items
                .into_iter()
                .find(|i| i.key.starts_with("b:"))
                .and_then(|i| i.detail)
                .unwrap_or_default(),
            _ => panic!("应渲染为树"),
        };
        assert!(stale.contains("失效"), "期望带「失效」标记，实际 detail={stale:?}");
    }

    #[test]
    fn marks_stale_bookmark_when_file_no_longer_exists() {
        // 书签指向的文件整个不存在（如切到没有该文件的分支）：也应标为失效。
        // 这里刻意不用 mock()（它会 add_file a.rs），改为临时建个没有该文件在磁盘的宿主：
        // 先打开 a.rs 建书签，再切到别的文件，使 a.rs 既非打开文件、也无磁盘内容 → 读不到。
        let host = MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
        ]);
        host.set_project_root(Some("/proj"));
        host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        host.add_file("/proj/b.rs", "x\n");
        host.open_editor("/proj/b.rs", "rust", "x\n", &[(0, 0, 0, 0)]);
        let detail = match plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap()
            .body
        {
            Body::Tree(items) => items
                .into_iter()
                .find(|i| i.key.starts_with("b:"))
                .and_then(|i| i.detail)
                .unwrap_or_default(),
            _ => panic!("应渲染为树"),
        };
        assert!(detail.contains("失效"), "文件不存在也应失效，实际 detail={detail:?}");
    }

    #[test]
    fn activate_subscribes_and_events_refresh_view() {
        // 有 events 权限时，activate 应订阅文档/保存/文件变化/分支切换等事件。
        let host = MockHost::install().with_capabilities(&[
            "project.read",
            "editor.read",
            "storage",
            "events",
        ]);
        host.set_project_root(Some("/proj"));
        let ctx = host.context("lwf.oi-bookmark");
        let mut plugin = BookmarkPlugin::default();
        plugin.activate(&ctx).unwrap();
        let subs = host.subscriptions();
        assert!(subs.contains(&EventKind::DocumentChanged));
        assert!(subs.contains(&EventKind::FileSaved));
        assert!(subs.contains(&EventKind::VcsChanged));

        // 收到事件后应请求刷新书签视图。
        plugin.handle_events(&[], &host.invocation());
        assert!(host.refreshed_views().iter().any(|v| v == VIEW_ID));
    }

    #[test]
    fn activate_degrades_without_events_capability() {
        // 没有 events 权限时 activate 也不能崩，只是不订阅。
        let host = MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
        host.set_project_root(Some("/proj"));
        let mut plugin = BookmarkPlugin::default();
        assert!(plugin.activate(&host.context("lwf.oi-bookmark")).is_ok());
        assert!(host.subscriptions().is_empty());
    }

    #[test]
    fn adding_on_relocated_line_opens_existing_draft() {
        let host = mock();
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "保留描述");
        host.open_editor(
            "/proj/a.rs",
            "rust",
            "// inserted\nfn main() {}\nfn main() {}\n",
            &[(1, 0, 1, 0)],
        );
        plugin.create_bookmark(&host.invocation(), None).unwrap();
        let draft = plugin.draft.as_mut().unwrap();
        assert!(draft.id.is_some());
        assert_eq!(draft.line, 0);
        assert_eq!(draft.desc, "保留描述");
        draft.name = "  ".into();
        assert!(matches!(
            plugin.save_draft(&host.invocation()),
            Err(Error::Failed(_))
        ));
        assert!(plugin.draft.is_some());
        assert_eq!(Store::load("/proj").count_bookmarks(), 1);
    }

    #[test]
    fn imports_bookmark_file_from_openidea_dir() {
        let host = mock();
        host.add_file(
            "/proj/.openidea/SuperBookmarkState.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="SuperBookmarkState">
    <option name="children">
      <list>
        <BookmarkPO>
          <option name="bookmark" value="true" />
          <option name="desc" value="x" />
          <option name="line" value="2" />
          <option name="name" value="导入的书签" />
          <option name="virtualFilePath" value="$PROJECT_DIR$/a.rs" />
        </BookmarkPO>
      </list>
    </option>
  </component>
</project>"#,
        );
        host.answer_next_prompt(Some(&["yes"])); // confirm 对话框
        let mut plugin = BookmarkPlugin::default();
        plugin.import_bookmarks(&host.invocation()).unwrap();

        host.answer_next_prompt(Some(&["yes"]));
        plugin.import_bookmarks(&host.invocation()).unwrap();
        assert_eq!(Store::load("/proj").count_bookmarks(), 1);
        assert!(
            host.notifications()
                .last()
                .unwrap()
                .body
                .contains("跳过重复 1 个")
        );

        let view = plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap();
        match view.body {
            Body::Tree(items) => assert!(items.iter().any(|i| i.label == "导入的书签")),
            _ => panic!("导入后应渲染为树"),
        }
    }

    #[test]
    fn migrates_legacy_two_level_store() {
        let host = mock();
        // 旧版两级结构（groups -> items），模拟用户升级前的数据。
        let legacy = r#"{"next_id":3,"groups":[{"id":1,"name":"默认","items":[{"id":2,"name":"旧书签","path":"/proj/a.rs","line":0}]}]}"#;
        host::storage::set("bookmarkx:/proj", legacy).unwrap();
        let mut plugin = BookmarkPlugin::default();
        let view = plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap();
        match view.body {
            Body::Tree(items) => {
                assert_eq!(items.len(), 2);
                assert!(items.iter().any(|i| i.label == "旧书签"));
            }
            _ => panic!("旧数据应迁移成树"),
        }
    }

    #[test]
    fn gutter_actions_mark_bookmarked_lines() {
        let host = mock();
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        let doc = Document {
            path: "/proj/a.rs".into(),
            language: "rust".into(),
            version: 1,
            text: "fn main() {}\n".into(),
        };
        let actions = plugin.gutter_actions(&doc);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].line, 0);
        assert_eq!(actions[0].command, "bookmark-actions");
        // 行号槽用插件自带图标，避免与 IDE 内置橙黄书签混淆；且该图标链接可读，便于核对。
        assert_eq!(actions[0].icon.as_deref(), Some(GUTTER_ICON));
    }

    /// 行号槽图标路径必须与 plugin.toml 的 markerIcons 声明一致，否则 IDE 会静默回退到内置图标。
    #[test]
    fn gutter_icon_matches_manifest_marker_icon() {
        let manifest = include_str!("../plugin.toml");
        let icon = manifest
            .lines()
            .skip_while(|l| !l.trim_start().starts_with("[[contributes.markerIcons]]"))
            .find_map(|l| l.trim().strip_prefix("icon = \""))
            .and_then(|rest| rest.strip_suffix('"'))
            .expect("plugin.toml 应声明 markerIcons 的 icon");
        assert_eq!(icon, GUTTER_ICON);
    }

    #[test]
    fn view_events_save_fields_and_move_bookmark_to_selected_parent() {
        let host = mock();
        let ctx = host.invocation();
        let mut store = Store::load("/proj");
        let parent = store.add_group("目标", None);
        store.save("/proj");
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");
        let id = Store::load("/proj").bookmarks().next().unwrap().id;
        plugin
            .run_command("edit-bookmark", &ctx, Some(&id.to_string()))
            .unwrap();
        assert!(matches!(
            plugin.render(VIEW_ID, None, &ctx).unwrap().body,
            Body::Form(_)
        ));
        for (field, value) in [("name", " 更新 "), ("desc", " 描述 "), ("parent", "目标")] {
            plugin
                .handle(VIEW_ID, ViewEvent::Field(field.into(), value.into()), &ctx)
                .unwrap();
        }
        plugin
            .handle(VIEW_ID, ViewEvent::Button("save".into()), &ctx)
            .unwrap();
        let store = Store::load("/proj");
        let bookmark = store.find_bookmark(id).unwrap();
        assert_eq!(
            (bookmark.name.as_str(), bookmark.desc.as_str()),
            ("更新", "描述")
        );
        assert_eq!(store.parent_of(id), Some(parent));
        assert!(matches!(
            plugin.render(VIEW_ID, None, &ctx).unwrap().body,
            Body::Tree(_)
        ));
    }

    #[test]
    fn gutter_and_decoration_agree_on_shifted_line_and_utf16_column() {
        let host = mock();
        let ctx = host.invocation();
        let mut plugin = BookmarkPlugin::default();
        host.add_file("/proj/a.rs", "😀x\n");
        host.open_editor("/proj/a.rs", "rust", "😀x\n", &[(0, 0, 0, 0)]);
        add(&mut plugin, &host, "入口", "");
        let doc = Document {
            path: "/proj/a.rs".into(),
            language: "rust".into(),
            version: 2,
            text: "新行\r\n😀x\r\n😀x\r\n".into(),
        };
        let action = plugin.gutter_actions(&doc).remove(0);
        assert_eq!(action.line, 1);
        assert!(plugin.line_markers(&doc).is_empty());
        let decorations = host.decorations();
        let entry = decorations.values().next().unwrap();
        assert_eq!(entry.len(), 1);
        assert_eq!(
            (entry[0].range.start.line, entry[0].range.start.character),
            (1, 3)
        );

        host.answer_next_prompt(Some(&["yes"]));
        let key = format!("b:{}", action.argument.unwrap());
        plugin.run_command("delete-item", &ctx, Some(&key)).unwrap();
        plugin.line_markers(&doc);
        assert!(host.decorations().values().all(Vec::is_empty));
    }

    #[test]
    fn expand_and_collapse_all_toggle_tree_state() {
        let host = mock();
        let ctx = host.invocation();
        let mut store = Store::load("/proj");
        // 建一个带子书签的分组，确保有可展开的分组。
        let group = store.add_group("组", None);
        let child = store.new_id();
        store.add_node(
            Some(group),
            Node {
                id: child,
                name: "子".into(),
                kind: Kind::Bookmark,
                ..Default::default()
            },
        );
        store.save("/proj");
        let mut plugin = BookmarkPlugin::default();

        // 取出树里那个分组项的展开状态。
        let group_key = format!("g:{group}");
        let expanded_of =
            |p: &mut BookmarkPlugin| match &p.render(VIEW_ID, None, &ctx).unwrap().body {
                Body::Tree(items) => items.iter().find(|i| i.key == group_key).unwrap().expanded,
                _ => panic!("应为树"),
            };

        // 默认全部展开。
        assert!(expanded_of(&mut plugin));
        // 全部收起后，分组项变为收起。
        plugin
            .handle(VIEW_ID, ViewEvent::Button("collapse-all".into()), &ctx)
            .unwrap();
        assert!(!expanded_of(&mut plugin));
        // 全部收起后仍能单独展开某个分组（这是之前的 bug）。
        plugin
            .handle(VIEW_ID, ViewEvent::Expand(group_key.clone()), &ctx)
            .unwrap();
        assert!(expanded_of(&mut plugin));
        // 单独收起该分组。
        plugin
            .handle(VIEW_ID, ViewEvent::Collapse(group_key.clone()), &ctx)
            .unwrap();
        assert!(!expanded_of(&mut plugin));
        // 再全部展开。
        plugin
            .handle(VIEW_ID, ViewEvent::Button("expand-all".into()), &ctx)
            .unwrap();
        assert!(expanded_of(&mut plugin));
    }

    #[test]
    fn move_commands_reorder_and_persist() {
        let host = mock();
        let ctx = host.invocation();
        let mut store = Store::load("/proj");
        // 造两个根分组：默认 + 目标（确保有可交换的兄弟）。
        let target = store.add_group("目标", None);
        store.save("/proj");
        let mut plugin = BookmarkPlugin::default();
        let g = format!("g:{target}");
        // 目标在默认分组之后，上移应成功并与默认分组交换。
        plugin.run_command("move-item-up", &ctx, Some(&g)).unwrap();
        assert_eq!(Store::load("/proj").nodes()[0].id, target);
        // 已在最前，再上移应返回错误提示。
        assert!(matches!(
            plugin.run_command("move-item-up", &ctx, Some(&g)),
            Err(Error::Failed(_))
        ));
        // 下移恢复原位。
        plugin
            .run_command("move-item-down", &ctx, Some(&g))
            .unwrap();
        assert_ne!(Store::load("/proj").nodes()[0].id, target);
    }

    #[test]
    fn jump_opens_bookmark_location() {
        let host = mock();
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        // 从树里取出书签 key（b:<id>）。
        let key = match plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap()
            .body
        {
            Body::Tree(items) => items
                .into_iter()
                .map(|i| i.key)
                .find(|k| k.starts_with("b:"))
                .unwrap(),
            _ => panic!("应有书签"),
        };
        plugin.jump(&host.invocation(), &key).unwrap();
        assert_eq!(
            host.opened_locations(),
            vec![("/proj/a.rs".to_string(), 0, 0)]
        );
    }

    #[test]
    fn hides_and_refuses_jump_when_anchor_missing() {
        // 打了书签后，那行文字被改掉（模拟切分支）：锚点找不到 → 行号槽不显示、跳转报错。
        let host = mock();
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        // 重新打开该文件、内容换成完全不同的文字，锚点 "fn main() {}" 不再存在。
        host.open_editor("/proj/a.rs", "rust", "fn other() {}\n", &[(0, 0, 0, 0)]);
        let doc = Document {
            path: "/proj/a.rs".into(),
            language: "rust".into(),
            version: 2,
            text: "fn other() {}\n".into(),
        };

        // 行号槽不应再有该书的图标（锚点对不上就不显示）。
        assert!(plugin.gutter_actions(&doc).is_empty());

        // 跳转应报错而不是跳到第 0 行的无关代码。
        let key = match plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap()
            .body
        {
            Body::Tree(items) => items
                .into_iter()
                .map(|i| i.key)
                .find(|k| k.starts_with("b:"))
                .unwrap(),
            _ => panic!("应有书签"),
        };
        assert!(plugin.jump(&host.invocation(), &key).is_err());
    }

    #[test]
    fn saves_bookmarks_to_project_openidea_file() {
        // 有 project.write 时，应写进项目内 .openidea/oi-bookmark.json，而不是旧插件 KV。
        let host = MockHost::install().with_capabilities(&[
            "project.read",
            "project.write",
            "editor.read",
            "storage",
        ]);
        host.set_project_root(Some("/proj"));
        host.add_file("/proj/a.rs", "fn main() {}\n");
        host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        // 迁移成功：旧插件 KV 已清空，重新加载仍能从项目内文件读到书签。
        assert!(host.storage().is_empty());
        assert_eq!(Store::load("/proj").count_bookmarks(), 1);
    }
}
