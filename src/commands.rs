//! 书签写操作命令：新建/保存/重命名/移动/删除/跳转/导入/编辑/行号槽菜单/刷新。
//!
//! 这些方法都挂在 `BookmarkPlugin` 上，供 `lib.rs` 的命令分发与 `ui.rs` 的面板按钮调用。
//! 数据一律读写 `model::Store`（项目内 `.openidea/oi-bookmark.json`）。

use crate::bookmarkx_xml;
use crate::editor::{cursor_line, placed_line, placements};
use crate::model::{Kind, Node, Store, parse_key};
use crate::{BookmarkPlugin, Draft, PLUGIN_NAME, ScanScope, VIEW_ID, current_paths, failed};
use openidea_plugin::{Error, Invocation, NotificationLevel, PickItem, host};
use std::collections::HashSet;

/// 外部修改冲突时的统一提示：已重新读盘，要求用户重做。
const EXTERNAL_CHANGE_MESSAGE: &str =
    "书签文件已被外部修改（可能切换了分支），已重新加载，请重做刚才的操作";
/// 编辑表单对应的书签版本已经过期时的统一提示。
const STALE_DRAFT_MESSAGE: &str =
    "这份书签表单已失效（书签文件被外部修改，可能切换了分支），已放弃保存，请重新打开书签再编辑";

impl BookmarkPlugin {
    /// 取当前窗口的项目根。
    fn root(ctx: &Invocation) -> Result<String, Error> {
        ctx.project()
            .ok_or_else(|| failed("请先打开一个项目"))?
            .root()
    }

    /// 写前核对：磁盘是否仍与缓存基线一致。
    /// 不一致就强制重读（刷新面板与缓存）并提示用户重做；若重读发现文件已损坏，
    /// 直接报损坏而不是误报「外部修改」。
    pub(crate) fn ensure_fresh(&mut self, ctx: &Invocation, root: &str) -> Result<(), Error> {
        if Store::still_fresh(root) {
            return Ok(());
        }
        let _ = Store::reload(root);
        self.refresh(ctx, false);
        Err(failed(
            Store::load_error(root).unwrap_or(EXTERNAL_CHANGE_MESSAGE),
        ))
    }

    /// 写操作前读取书签：磁盘与缓存基线一致才返回当前书签树。
    fn fresh_store(&mut self, ctx: &Invocation, root: &str) -> Result<Store, Error> {
        self.ensure_fresh(ctx, root)?;
        let store = Store::load(root);
        if let Some(message) = Store::load_error(root) {
            return Err(failed(message));
        }
        Ok(store)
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
            return self.open_bookmark_draft(&root, &store, mark);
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

        // 父节点级联选择默认选中当前树上选中的节点；没选就放默认分组。
        // 直接存唯一的节点 key，避免两个同名分组在保存时被认错。
        let parent_key = parent
            .and_then(|id| store.find_node(id))
            .or_else(|| store.find_node(store.default_group_id()))
            .map(Node::key);
        self.draft = Some(Draft {
            id: None,
            parent_key,
            name: default_name,
            desc: String::new(),
            path,
            line,
            anchor: text,
            base_text: None,
            base_path: String::new(),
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
        // 没有草稿就什么都不用做，不该先去读盘（否则可能冒出与本操作无关的错误）。
        if self.draft.is_none() {
            return Ok(None);
        }
        // 名称无效时保留表单，以便直接修改后重试。
        if self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.name.trim().is_empty())
        {
            return Err(failed("书签名不能为空"));
        }
        let root = Self::root(ctx)?;
        // 编辑已有书签：先核对「这张表单还属不属于当初那个书签版本」。
        if self.draft_is_stale(&root) {
            self.draft = None;
            self.refresh(ctx, false);
            return Err(failed(STALE_DRAFT_MESSAGE));
        }
        // 先核对磁盘、确认没被外部改过，再取走草稿；否则冲突时会把填好的表单弄丢。
        let mut store = self.fresh_store(ctx, &root)?;
        let Some(draft) = self.draft.take() else {
            return Ok(None);
        };
        apply_draft(&mut store, &draft)?;
        store.save(&root)?;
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

    /// 编辑草稿是否已过期：磁盘原文变了，或同 id 的书签已不再指向当初那个文件。
    /// 若中途切了分支 / 文件被外部改写，同 id 可能已是另一个书签，
    /// 此时绝不能把旧表单内容静默写上去，要作废表单并提示重新打开。
    fn draft_is_stale(&self, root: &str) -> bool {
        let Some(draft) = self.draft.as_ref() else {
            return false;
        };
        let Some(id) = draft.id else {
            return false;
        };
        let text_changed = draft
            .base_text
            .as_deref()
            .is_some_and(|base| crate::model::read_source_text(root).as_deref() != Some(base));
        let identity_changed = Store::load(root)
            .find_bookmark(id)
            .is_some_and(|node| node.path != draft.base_path);
        text_changed || identity_changed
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
        let mut store = self.fresh_store(ctx, &root)?;
        store.add_group(&name, parent);
        store.save(&root)?;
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
        let mut store = self.fresh_store(ctx, &root)?;
        let current = store
            .find_node(id)
            .ok_or_else(|| failed("条目不存在"))?
            .name
            .clone();
        let Some(name) = host::input("新名称", Some(&current))? else {
            return Ok(None);
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(failed("名称不能为空"));
        }
        // 输入框开着的时候磁盘也可能被外部改写：写盘前再核对一次，不一致就放弃本次修改。
        self.ensure_fresh(ctx, &root)?;
        store
            .find_node_mut(id)
            .ok_or_else(|| failed("条目不存在"))?
            .name = name;
        store.save(&root)?;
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
        let mut store = self.fresh_store(ctx, &root)?;
        // 已在边界时给出提示，避免用户以为点了没反应。
        if !store.reorder_sibling(id, up) {
            return Err(failed(if up {
                "已经在最前面，无法上移"
            } else {
                "已经在最后面，无法下移"
            }));
        }
        store.save(&root)?;
        self.refresh(ctx, false);
        Ok(None)
    }

    /// 拖拽落点：把 `key` 移到 `parent`（None=根层）的子列表第 `index` 位。
    /// `index` 是「移除被拖节点之后」的位置（前端已按此计算）。
    pub(crate) fn move_item_to(
        &mut self,
        ctx: &Invocation,
        key: &str,
        parent: Option<&str>,
        index: usize,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let (_, id) = parse_key(key).ok_or_else(|| failed("无效的条目"))?;
        let parent_id = match parent {
            Some(p) => Some(parse_key(p).ok_or_else(|| failed("无效的父节点"))?.1),
            None => None,
        };
        let mut store = self.fresh_store(ctx, &root)?;
        if !store.move_node_to(id, parent_id, index) {
            return Err(failed("无法移动到该位置"));
        }
        store.save(&root)?;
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
        let mut store = self.fresh_store(ctx, &root)?;
        if kind == 'g' && store.group_count() <= 1 {
            return Err(failed("至少要保留一个分组"));
        }
        if !host::confirm("删除", "确定删除所选项目及其子项吗？")? {
            return Ok(None);
        }
        // 确认框开着的时候磁盘也可能被外部改写：写盘前再核对一次，不一致就放弃本次修改。
        self.ensure_fresh(ctx, &root)?;
        if !store.remove_node(id) {
            return Err(failed("条目不存在"));
        }
        store.save(&root)?;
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

        let marks = bookmarkx_xml::parse(&xml);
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

        let mut store = self.fresh_store(ctx, &root)?;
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
        store.save(&root)?;
        self.refresh(ctx, false);
        host::notify(
            NotificationLevel::Info,
            PLUGIN_NAME,
            &format!("已导入 {imported} 个书签（跳过重复 {skipped} 个，共 {count} 个）"),
        );
        Ok(None)
    }

    /// 编辑书签：`arg` 支持两种形式——树右键菜单传 `b:<id>`、行号槽操作菜单传纯数字 id；
    /// 为空时取光标所在行的书签（编辑器右键菜单）。
    pub(crate) fn edit_bookmark(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let root = Self::root(ctx)?;
        let store = Store::load(&root);
        // 书签 id 可能来自两处：树右键菜单传 "b:<id>"，行号槽操作菜单传纯数字。
        // 两种都认；都没有时沿用编辑器菜单的原始行号查找，不改变现有匹配规则。
        let mark = match arg
            .and_then(|s| {
                s.parse::<u64>()
                    .ok()
                    .or_else(|| parse_key(s).map(|(_, id)| id))
            })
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
        self.open_bookmark_draft(&root, &store, mark)
    }

    fn open_bookmark_draft(
        &mut self,
        root: &str,
        store: &Store,
        mark: &Node,
    ) -> Result<Option<String>, Error> {
        // 记下此刻磁盘原文作为基线，保存时据此判断这张表单是否已过期（如中途切了分支）。
        let base_text = crate::model::read_source_text(root);
        self.draft = Some(Draft::from_node(store, mark, base_text));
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
    /// `force` 为真时先强制重读书签文件（用户点「刷新」按钮，用于拉齐外部改动）并全量扫描失效；
    /// 为假时沿用内存缓存（自身增删改后刷新，无需重读），只扫当前文件相关书签。
    pub(crate) fn refresh(&mut self, ctx: &Invocation, force: bool) {
        if force {
            if let Some(root) = ctx.project().and_then(|p| p.root().ok()) {
                let _ = Store::reload(&root);
            }
        }
        // 手动刷新 = 全扫描；自身增删改后刷新 = 只扫当前编辑器文件（够用且快）。
        self.scan = if force {
            ScanScope::All
        } else {
            ScanScope::Only(current_paths(ctx))
        };
        host::refresh_view(VIEW_ID);
        self.apply_decorations(ctx);
    }
}
/// 把草稿写进树：已有书签改名称/描述并可能换父节点；新书签按 `parent_key` 落位。
fn apply_draft(store: &mut Store, draft: &Draft) -> Result<(), Error> {
    let name = draft.name.trim().to_owned();
    let desc = draft.desc.trim().to_owned();
    // 父节点直接解析唯一 key（不是路径名）；无效或缺失时按根目录处理。
    let parent = draft
        .parent_key
        .as_deref()
        .and_then(|key| store.parent_id_by_key(key));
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
                    path: draft.path.clone(),
                    line: draft.line,
                    anchor: draft.anchor.clone(),
                    children: Vec::new(),
                },
            );
        }
    }
    Ok(())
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
