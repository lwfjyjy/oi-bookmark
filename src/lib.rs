//! oi-bookmark：插件入口。
//!
//! 负责命令分发与「新建 / 重命名 / 删除 / 跳转 / 导入」这些写操作。
//! 面板在 `ui`，编辑器标记在 `editor`，数据在 `model`，旧版解析在 `bookmarkx_xml`。
//!
//! 稳定性说明：本插件只在 `activate` 里**尽力**订阅少量事件（文档改动/保存/文件变化/
//! 分支切换），用于实时刷新书签树的「失效」标记；所有订阅都 `let _ =` 忽略失败并降级，
//! 不因缺权或异常而崩溃，写操作仍只在用户主动触发的命令里执行。

mod bookmarkx_xml;
mod commands;
mod editor;
mod model;
mod ui;

use model::{Node, Store, parse_key};
use std::collections::{HashMap, HashSet};

use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, Plugin, host, register_plugin,
};

/// 插件显示名（通知标题用）。
const PLUGIN_NAME: &str = "oi-bookmark";
const VIEW_ID: &str = "bookmarks";

/// 把静态文案变成插件错误（显示为「… failed: …」）。
pub(crate) fn failed(text: &str) -> Error {
    Error::Failed(text.to_string())
}

/// 新增/编辑书签时的表单草稿：名称、父节点、描述放在同一个表单里编辑。
pub(crate) struct Draft {
    pub(crate) id: Option<u64>,
    /// 父节点的唯一 key（如 `g:<id>`）；`None` 表示根目录。
    /// 不再存显示路径名，避免两个同名分组在保存时被认错。
    pub(crate) parent_key: Option<String>,
    pub(crate) name: String,
    pub(crate) desc: String,
    pub(crate) path: String,
    pub(crate) line: u32,
    pub(crate) anchor: String,
    /// 打开编辑表单时该书的「文件基线」：当时书签文件的原文（读不到为空）。
    /// 保存时若当前磁盘原文与它不一致，说明草稿已过期，不能静默写回。
    pub(crate) base_text: Option<String>,
    /// 打开编辑表单时该 id 对应的书签指向的文件（用于识别「同 id 换了书签」）。
    pub(crate) base_path: String,
}

impl Draft {
    /// 由已有书签生成编辑草稿；父节点 key 取自 store（找不到即为根目录）。
    /// 顺带记下当时书签文件的原文（`base_text`）与该节点指向的文件（`base_path`），
    /// 供保存时核对「草稿是否仍属于当初那个书签版本」。
    pub(crate) fn from_node(store: &Store, mark: &Node, base_text: Option<String>) -> Self {
        Self {
            id: Some(mark.id),
            parent_key: store
                .parent_of(mark.id)
                .and_then(|id| store.find_node(id))
                .map(Node::key),
            name: mark.name.clone(),
            desc: mark.desc.clone(),
            path: mark.path.clone(),
            line: mark.line,
            anchor: mark.anchor.clone(),
            base_text,
            base_path: mark.path.clone(),
        }
    }
}

/// 插件状态：树里最后选中的条目 key，以及正在编辑的表单草稿。
#[derive(Default)]
pub struct BookmarkPlugin {
    pub(crate) selected: Option<String>,
    pub(crate) draft: Option<Draft>,
    /// 展开状态的显式覆盖（key → 是否展开；g:/b:）。没有记录的节点用设置
    /// 「默认展开」（host::setting_bool("defaultExpanded")）的值。
    /// 「全部展开/收起」与单击单个分组的展开箭头都改这一份状态，刷新后保持一致；
    /// 设置页改了「默认展开」后清空覆盖，让新默认立即生效。
    pub(crate) expanded: HashMap<String, bool>,
    /// 是否已提示过「自动刷新装订区图标需要 ide.commands 权限」，避免每次保存都弹。
    refresh_warned: std::cell::Cell<bool>,
    /// 下次渲染「失效标记」时要扫描的范围（见 [`ScanScope`]）。
    /// 由 activate / 刷新按钮 / 事件各自设定，render 时据此决定查哪些文件。
    pub(crate) scan: ScanScope,
    /// 自绘 HTML 树上次报来的滚动位置（刷新重载 iframe 后据此恢复）。
    pub(crate) tree_scroll: u32,
    /// 自绘 HTML 树顶部搜索框的查询词（前端回传，重绘时放进 tree_state 回显）。
    pub(crate) tree_search: String,
}

/// 「失效标记」的扫描范围。
///
/// 全量扫描便宜不了多少、但会逐文件读盘，所以高频编辑时只扫「真正变了的那个文件」：
/// - `All`：进入面板、手动刷新、切分支/文件增删等结构变化，扫全部书签；
/// - `Only(paths)`：打字/保存单个文档时，只扫这些路径上的书签（通常就一个），
///   既准确又快，也不依赖 render 阶段去问宿主「哪些文件开着」。
#[derive(Clone)]
pub(crate) enum ScanScope {
    All,
    Only(HashSet<String>),
}

impl Default for ScanScope {
    fn default() -> Self {
        // 默认只扫空集合：未设范围时什么都不标失效，等 activate 设成全量。
        ScanScope::Only(HashSet::new())
    }
}

impl ScanScope {
    /// 该范围的路径集合；`None` 表示不限路径（全扫）。
    pub(crate) fn paths(&self) -> Option<&HashSet<String>> {
        match self {
            ScanScope::All => None,
            ScanScope::Only(paths) => Some(paths),
        }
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
        // 首次进入：全量扫描失效标记，保证打开面板就是完整状态。
        self.scan = ScanScope::All;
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
        // 设置变化：清掉展开覆盖，让「默认展开」的新值立即生效（见 handle_events）。
        let _ = host::subscribe(EventKind::SettingsChanged);
        Ok(())
    }

    /// 收到上述任一事件就刷新书签面板，让「失效」标记与当前文件内容保持一致。
    /// 打字/保存只扫「事件里那个文件」；切分支/文件增删这类结构变化才全量扫描。
    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        // 从本批事件推断扫描范围：只要出现结构性变化就全扫，否则只扫被改到的文件。
        let mut paths = HashSet::new();
        let mut all = false;
        // 设置变化不是结构变化：只清展开覆盖，不触发全量失效扫描。
        let mut settings_changed = false;
        for event in events {
            match event {
                Event::DocumentChanged(change) => {
                    paths.insert(change.path.clone());
                }
                Event::FileSaved(path) => {
                    paths.insert(path.clone());
                }
                // 设置页改动（本插件目前只有「默认展开」一项）：清掉显式展开覆盖，
                // 下次渲染按新默认计算每个节点的开合。
                Event::Other { kind, .. } if kind == "settings-changed" => {
                    settings_changed = true;
                }
                // 文件增删、分支切换：书签 json 可能被外部改写（如切分支），
                // 这类结构性变化统一标全量扫描，并在循环后让缓存失效。
                Event::FilesChanged(_) | Event::VcsChanged(_) => all = true,
                // 其他事件（未知类型、定时等）不能说明书签结构变了，忽略即可。
                _ => {}
            }
        }
        // 结构性变化（切分支/文件增删）后，书签文件可能已被外部改写，让缓存失效，
        // 避免下次保存时拿旧树覆盖当前分支的书签（PR #388 的 P1）。
        if all {
            crate::model::invalidate();
        }
        self.scan = if all {
            ScanScope::All
        } else if paths.is_empty() {
            // 没带路径（不该发生）：退回只扫当前编辑器，别全量读盘。
            ScanScope::Only(current_paths(_ctx))
        } else {
            ScanScope::Only(paths)
        };
        // 「默认展开」设置变了：显式覆盖全部作废，新默认对所有节点生效。
        if settings_changed {
            self.expanded.clear();
        }
        host::refresh_view(VIEW_ID);
    }
}

/// 当前编辑器打开的文件路径（最多一个）；没有编辑器时为空集合。
pub(crate) fn current_paths(ctx: &Invocation) -> HashSet<String> {
    ctx.editor()
        .map(|e| HashSet::from([e.path()]))
        .unwrap_or_default()
}

register_plugin!(BookmarkPlugin, views, language_features, providers);

#[cfg(test)]
mod tests;
