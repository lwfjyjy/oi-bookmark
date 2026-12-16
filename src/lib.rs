//! oi-bookmark：插件入口。
//!
//! 负责命令分发与「新建 / 重命名 / 删除 / 跳转 / 导入」这些写操作。
//! 面板在 `ui`，编辑器标记在 `editor`，数据在 `model`，旧版解析在 `oi_bookmark`。
//!
//! 稳定性说明：本插件只在 `activate` 里**尽力**订阅少量事件（文档改动/保存/文件变化/
//! 分支切换），用于实时刷新书签树的「失效」标记；所有订阅都 `let _ =` 忽略失败并降级，
//! 不因缺权或异常而崩溃，写操作仍只在用户主动触发的命令里执行。

mod commands;
mod editor;
mod model;
mod oi_bookmark;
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
    pub id: Option<u64>,
    /// 父节点的完整路径名（空字符串表示根目录）。
    pub parent: String,
    pub name: String,
    pub desc: String,
    pub path: String,
    pub line: u32,
    pub anchor: String,
    /// 打开编辑表单时该书的「文件基线」：当时书签文件的原文（读不到为空）。
    /// 保存时若当前磁盘原文与它不一致，说明草稿已过期，不能静默写回。
    pub base_text: Option<String>,
    /// 打开编辑表单时该 id 对应的书签指向的文件（用于识别「同 id 换了书签」）。
    pub base_path: String,
}

impl Draft {
    /// 由已有书签生成编辑草稿；父节点路径取自 store（找不到即为根目录）。
    /// 顺带记下当时书签文件的原文（`base_text`）与该节点指向的文件（`base_path`），
    /// 供保存时核对「草稿是否仍属于当初那个书签版本」。
    pub(crate) fn from_node(store: &Store, mark: &Node, base_text: Option<String>) -> Self {
        Self {
            id: Some(mark.id),
            parent: store
                .parent_of(mark.id)
                .and_then(|id| store.path_label(id))
                .unwrap_or_default(),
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
                _ => all = true,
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
mod tests {
    use super::*;
    use crate::editor::GUTTER_ICON;
    use crate::model::Kind;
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

    /// 渲染当前面板，取第一个书签（`b:` 条目）的「失效」detail（无则空串）。
    fn first_bookmark_detail(plugin: &mut BookmarkPlugin, host: &MockHost) -> String {
        match plugin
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
        }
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
    fn only_scan_event_path_skips_unrelated_file() {
        // 事件限定扫描范围时，只判断「事件那个文件」的书签，其他文件不读盘、不标失效。
        let host =
            MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
        host.set_project_root(Some("/proj"));
        host.add_file("/proj/a.rs", "fn main() {}\n");
        host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        // 把 a.rs 内容改坏（锚点消失）；扫描范围先只限 b.rs → a.rs 的书签不判断。
        host.open_editor("/proj/a.rs", "rust", "fn other() {}\n", &[(0, 0, 0, 0)]);
        plugin.scan = ScanScope::Only(HashSet::from(["/proj/b.rs".to_string()]));
        assert_eq!(
            first_bookmark_detail(&mut plugin, &host),
            "",
            "不在扫描范围内的文件不应被判断失效"
        );

        // 全扫描：读盘判断 → 标失效。
        plugin.scan = ScanScope::All;
        assert!(
            first_bookmark_detail(&mut plugin, &host).contains("失效"),
            "全扫描时应对该书签标失效"
        );
    }

    #[test]
    fn marks_stale_bookmark_in_tree_when_anchor_missing() {
        // 打签后把文件内容整行改掉（模拟切到别的分支），树的该书签条目应带「失效」detail。
        let host = mock();
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        // 文件变成完全不同的内容，锚点 "fn main() {}" 不再存在。
        host.open_editor("/proj/a.rs", "rust", "fn other() {}\n", &[(0, 0, 0, 0)]);
        let stale = first_bookmark_detail(&mut plugin, &host);
        assert!(
            stale.contains("失效"),
            "期望带「失效」标记，实际 detail={stale:?}"
        );
    }

    #[test]
    fn marks_only_unmatched_anchor_stale_among_same_file_bookmarks() {
        // 复刻真实场景：同一个打开的文件里 3 个书签，方法A锚点匹配、方法B不匹配、return null;匹配。
        // 非全扫描（默认）下，方法B应标失效，方法A/return null; 不标。
        let host =
            MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
        host.set_project_root(Some("/proj"));
        // 文件内容就是当前 fn-a 分支：function a(){ / return null; / }
        host.add_file("/proj/index.js", "function a(){\n  return null;\n}\n");
        host.open_editor(
            "/proj/index.js",
            "javascript",
            "function a(){\n  return null;\n}\n",
            &[(0, 0, 0, 0)],
        );

        // 直接构造 3 个书签（模拟已存在 json 的状态）
        let mut store = Store::load("/proj");
        let gid = store.default_group_id();
        let mk = |id: u64, name: &str, anchor: &str, line: u32| Node {
            id,
            name: name.into(),
            kind: crate::model::Kind::Bookmark,
            desc: String::new(),
            path: "/proj/index.js".into(),
            line,
            anchor: anchor.into(),
            ..Default::default()
        };
        store.add_node(Some(gid), mk(2, "方法A", "function a(){", 0));
        store.add_node(Some(gid), mk(3, "方法B", "function b(){", 0));
        store.add_node(Some(gid), mk(6, "return null;", "return null;", 1));
        store.save("/proj");

        let mut plugin = BookmarkPlugin {
            scan: ScanScope::Only(HashSet::from(["/proj/index.js".to_string()])),
            ..Default::default()
        };
        let items = match plugin
            .render("bookmarks", None, &host.invocation())
            .unwrap()
            .body
        {
            Body::Tree(items) => items,
            _ => panic!("应渲染为树"),
        };
        let details: Vec<(String, String)> = items
            .into_iter()
            .filter(|i| i.key.starts_with("b:"))
            .map(|i| (i.label, i.detail.unwrap_or_default()))
            .collect();
        let b = details.iter().find(|(l, _)| l.contains("方法B")).unwrap();
        assert!(b.1.contains("失效"), "方法B 应标失效，实际 {:?}", b.1);
        let a = details.iter().find(|(l, _)| l.contains("方法A")).unwrap();
        assert_eq!(a.1, "", "方法A 不应标失效");
    }

    #[test]
    fn marks_stale_bookmark_when_file_no_longer_exists() {
        // 书签指向的文件整个不存在（如切到没有该文件的分支）：也应标为失效。
        // 这里刻意不用 mock()（它会 add_file a.rs），改为临时建个没有该文件在磁盘的宿主：
        // 先打开 a.rs 建书签，再切到别的文件，使 a.rs 既非打开文件、也无磁盘内容 → 读不到。
        let host =
            MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
        host.set_project_root(Some("/proj"));
        host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 4, 0, 4)]);
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "入口", "");

        host.add_file("/proj/b.rs", "x\n");
        host.open_editor("/proj/b.rs", "rust", "x\n", &[(0, 0, 0, 0)]);
        // 文件不存在属于「全扫描」才判断的情形（进入面板/手动刷新），这里显式开启全扫描。
        plugin.scan = ScanScope::All;
        let detail = first_bookmark_detail(&mut plugin, &host);
        assert!(
            detail.contains("失效"),
            "文件不存在也应失效，实际 detail={detail:?}"
        );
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
        assert!(subs.contains(&EventKind::SettingsChanged));

        // 收到事件后应请求刷新书签视图。
        plugin.handle_events(&[], &host.invocation());
        assert!(host.refreshed_views().iter().any(|v| v == VIEW_ID));
    }

    #[test]
    fn activate_degrades_without_events_capability() {
        // 没有 events 权限时 activate 也不能崩，只是不订阅。
        let host =
            MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
        host.set_project_root(Some("/proj"));
        let mut plugin = BookmarkPlugin::default();
        assert!(plugin.activate(&host.context("lwf.oi-bookmark")).is_ok());
        assert!(host.subscriptions().is_empty());
    }

    #[test]
    fn vcs_change_invalidates_cache_so_save_keeps_other_branch_bookmarks() {
        // 复现 PR #388 的 P1：分支 A 有书签 A，切到含书签 B 的分支 B 后新增保存 C，
        // 不能把旧树（A）写回覆盖掉 B。收到 vcs-changed 时必须让缓存失效。
        let host = MockHost::install().with_capabilities(&[
            "project.read",
            "project.write",
            "editor.read",
            "storage",
            "events",
        ]);
        host.set_project_root(Some("/proj"));
        host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 0, 0, 0)]);

        // 分支 A：写入书签 A（同时建立内存缓存基线）。
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "书签A", "");
        assert_eq!(Store::load("/proj").count_bookmarks(), 1);

        // 模拟切到分支 B：git 把磁盘上的书签文件换成了只有「书签B」的内容。
        let branch_b = r#"{"next_id":1,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":0,"name":"书签B","kind":"bookmark","path":"/proj/a.rs","line":5,"anchor":"fn other() {}"}]}]}"#;
        host.add_file(".openidea/oi-bookmark.json", branch_b);

        // 若没有事件：缓存仍是分支 A 的旧树，新增保存会把 B 覆盖成 A+C（bug）。
        // 收到 vcs-changed 后应失效缓存 → 读到 B，新增 C 得 B+C。
        plugin.handle_events(
            &[openidea_plugin::Event::VcsChanged("/proj".into())],
            &host.invocation(),
        );
        add(&mut plugin, &host, "书签C", "");

        let names: Vec<String> = Store::load("/proj")
            .nodes()
            .iter()
            .flat_map(|g| g.children.iter().map(|c| c.name.clone()))
            .collect();
        assert!(names.contains(&"书签B".to_string()), "B 应保留：{names:?}");
        assert!(names.contains(&"书签C".to_string()), "C 应新增：{names:?}");
        assert!(
            !names.contains(&"书签A".to_string()),
            "A 属分支 A，不应残留：{names:?}"
        );
    }

    #[test]
    fn refuses_to_save_when_file_changed_externally() {
        // 磁盘被外部改过（内容与缓存基线不同）时，保存必须拒绝覆盖并提示，而不是静默写回旧树。
        let host = MockHost::install().with_capabilities(&[
            "project.read",
            "project.write",
            "editor.read",
            "storage",
        ]);
        host.set_project_root(Some("/proj"));
        host.open_editor("/proj/a.rs", "rust", "fn main() {}\n", &[(0, 0, 0, 0)]);
        let mut plugin = BookmarkPlugin::default();
        add(&mut plugin, &host, "书签A", "");

        // 外部（如切分支）把文件改成别的书签，但没收到事件、缓存仍为 A。
        let external = r#"{"next_id":1,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":0,"name":"外部","kind":"bookmark","path":"/proj/a.rs","line":0,"anchor":"fn main() {}"}]}]}"#;
        host.add_file(".openidea/oi-bookmark.json", external);

        // 再新增一个书签：应被拒绝（返回错误并提示），且磁盘仍是外部内容、没被旧树覆盖。
        plugin.create_bookmark(&host.invocation(), None).unwrap();
        let draft = plugin.draft.as_mut().unwrap();
        draft.name = "书签C".into();
        assert!(plugin.save_draft(&host.invocation()).is_err());
        // 磁盘上不应出现旧树里的「书签A」被写回覆盖。
        let reloaded = Store::reload("/proj");
        let names: Vec<String> = reloaded
            .nodes()
            .iter()
            .flat_map(|g| g.children.iter().map(|c| c.name.clone()))
            .collect();
        assert!(
            names.contains(&"外部".to_string()),
            "应保留外部内容：{names:?}"
        );
        assert!(
            !names.contains(&"书签A".to_string()),
            "不应把旧树 A 写回：{names:?}"
        );
    }

    #[test]
    fn stale_edit_draft_is_refused_after_branch_switch() {
        // 复现 PR #388 [P2]：分支 A 打开 id=2 书签的编辑表单 → 切到分支 B（id=2 是另一个书签）
        // → 保存原表单。必须作废表单并提示，绝不能把 A 的编辑静默写到 B 上。
        let host = MockHost::install().with_capabilities(&[
            "project.read",
            "project.write",
            "editor.read",
            "storage",
            "events",
        ]);
        host.set_project_root(Some("/proj"));
        host.open_editor("/proj/a.rs", "rust", "fn a() {}\n", &[(0, 0, 0, 0)]);

        // 分支 A：一个 id=2 的书签，指向 a.rs。
        let branch_a = r#"{"next_id":2,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":2,"name":"书签A","kind":"bookmark","path":"/proj/a.rs","line":0,"anchor":"fn a() {}"}]}]}"#;
        host.add_file(".openidea/oi-bookmark.json", branch_a);
        let mut plugin = BookmarkPlugin::default();
        // 打开 id=2 的编辑表单（此时基线 = 分支 A 的原文）。
        plugin
            .edit_bookmark(&host.invocation(), Some("b:2"))
            .unwrap();
        let draft = plugin.draft.as_mut().unwrap();
        draft.name = "A的新名字".into();
        draft.desc = "A的新备注".into();

        // 切到分支 B：磁盘换成另一个 id=2 的书签，指向 b.rs，带原备注。
        let branch_b = r#"{"next_id":2,"nodes":[{"id":0,"name":"默认","kind":"group","children":[{"id":2,"name":"书签B","kind":"bookmark","path":"/proj/b.rs","line":0,"anchor":"fn b() {}","desc":"Critical notes on branch B"}]}]}"#;
        host.add_file(".openidea/oi-bookmark.json", branch_b);
        plugin.handle_events(
            &[openidea_plugin::Event::VcsChanged("/proj".into())],
            &host.invocation(),
        );

        // 保存原表单：应被拒绝（表单已失效），B 保持原样。
        assert!(
            plugin.save_draft(&host.invocation()).is_err(),
            "切分支后保存旧表单应被拒绝"
        );
        assert!(plugin.draft.is_none(), "失效表单应被作废");
        let b = Store::reload("/proj").find_bookmark(2).cloned().unwrap();
        assert_eq!(b.path, "/proj/b.rs", "B 仍应指向 b.rs");
        assert_eq!(b.name, "书签B", "B 的名字不应被 A 表单覆盖");
        assert_eq!(b.desc, "Critical notes on branch B", "B 的备注不应丢失");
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
    fn default_expanded_false_starts_collapsed_and_toggles_still_work() {
        // 设置「默认展开」= false：带子节点的分组初始收起；
        // 展开箭头 / 全部展开 / 全部收起 在该默认值下仍然各自正确。
        let host = mock();
        host.set_setting("defaultExpanded", "false");
        let ctx = host.invocation();
        let mut store = Store::load("/proj");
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

        let group_key = format!("g:{group}");
        let expanded_of =
            |p: &mut BookmarkPlugin| match &p.render(VIEW_ID, None, &ctx).unwrap().body {
                Body::Tree(items) => items.iter().find(|i| i.key == group_key).unwrap().expanded,
                _ => panic!("应为树"),
            };

        // 默认收起。
        assert!(!expanded_of(&mut plugin));
        // 点展开箭头 → 展开（显式覆盖）。
        plugin
            .handle(VIEW_ID, ViewEvent::Expand(group_key.clone()), &ctx)
            .unwrap();
        assert!(expanded_of(&mut plugin));
        // 全部收起 → 即使默认是收起，也写显式覆盖，仍是收起。
        plugin
            .handle(VIEW_ID, ViewEvent::Button("collapse-all".into()), &ctx)
            .unwrap();
        assert!(!expanded_of(&mut plugin));
        // 全部展开 → 默认收起时必须写显式覆盖（不能只清空），分组才真的展开。
        plugin
            .handle(VIEW_ID, ViewEvent::Button("expand-all".into()), &ctx)
            .unwrap();
        assert!(expanded_of(&mut plugin));
    }

    #[test]
    fn settings_changed_resets_expanded_overrides() {
        // 收到 settings-changed 事件（设置页改了「默认展开」）：
        // 清掉显式展开覆盖并刷新视图，新默认对下一次渲染生效；且不当作结构变化（不标失效）。
        let host = mock();
        host.set_setting("defaultExpanded", "false");
        let ctx = host.invocation();
        let mut store = Store::load("/proj");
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

        let group_key = format!("g:{group}");
        let expanded_of =
            |p: &mut BookmarkPlugin| match &p.render(VIEW_ID, None, &ctx).unwrap().body {
                Body::Tree(items) => items.iter().find(|i| i.key == group_key).unwrap().expanded,
                _ => panic!("应为树"),
            };

        // 先把分组显式展开（覆盖了默认收起）。
        plugin
            .handle(VIEW_ID, ViewEvent::Expand(group_key.clone()), &ctx)
            .unwrap();
        assert!(expanded_of(&mut plugin));

        // 设置变化事件到达：覆盖被清空，回到新默认（false → 收起），视图被刷新。
        plugin.handle_events(
            &[Event::Other {
                kind: "settings-changed".into(),
                data: r#"["defaultExpanded"]"#.into(),
            }],
            &ctx,
        );
        assert!(!expanded_of(&mut plugin), "设置变化后应回到新默认（收起）");
        assert!(host.refreshed_views().iter().any(|v| v == VIEW_ID));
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
    fn edit_bookmark_accepts_tree_key_and_plain_id() {
        // 回归：树右键「编辑书签」传的是 b:<id>（不是纯数字），此前按数字解析失败导致没反应。
        // 用两行文件、光标停在第 2 行、书签在第 1 行：让「按光标行兜底」也无法命中，
        // 从而只有靠 arg（b:<id> 或纯数字）定位才成功，能真正覆盖这个 bug。
        let host =
            MockHost::install().with_capabilities(&["project.read", "editor.read", "storage"]);
        host.set_project_root(Some("/proj"));
        host.add_file("/proj/a.rs", "fn main() {}\nfn other() {}\n");
        host.open_editor(
            "/proj/a.rs",
            "rust",
            "fn main() {}\nfn other() {}\n",
            &[(1, 0, 1, 0)],
        );
        let mut plugin = BookmarkPlugin::default();
        // 在第 1 行（line 0）加书签。
        host.open_editor(
            "/proj/a.rs",
            "rust",
            "fn main() {}\nfn other() {}\n",
            &[(0, 0, 0, 0)],
        );
        add(&mut plugin, &host, "入口", "");
        // 光标移回第 2 行，使 ctx.editor 的当前行（1）上没有书签。
        host.open_editor(
            "/proj/a.rs",
            "rust",
            "fn main() {}\nfn other() {}\n",
            &[(1, 0, 1, 0)],
        );

        // 从树里取书签 key（b:<id>）。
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

        // 用树 key 形式打开编辑表单：应进入编辑态且表单里是「入口」。
        plugin
            .edit_bookmark(&host.invocation(), Some(&key))
            .unwrap();
        let draft = plugin.draft.as_ref().expect("按树 key 应打开编辑表单");
        assert!(draft.id.is_some(), "按树 key 应定位到书签");
        assert_eq!(draft.name, "入口");
        plugin.cancel_draft(&host.invocation());

        // 纯数字形式（行号槽操作菜单的来源）也应能打开。
        let id = key.strip_prefix("b:").unwrap();
        plugin.edit_bookmark(&host.invocation(), Some(id)).unwrap();
        assert!(
            plugin.draft.as_ref().and_then(|d| d.id).is_some(),
            "按纯数字也应定位到书签"
        );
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
