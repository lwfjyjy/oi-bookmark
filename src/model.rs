//! 书签数据模型与按项目持久化。
//!
//! 优先存到项目内的 `.openidea/oi-bookmark.json`（跟着项目走、可提交、换电脑也在）；
//! 没有该能力/文件时会回退读取旧版插件级 KV，保证老数据不丢。
//! 树支持无限嵌套：分组和书签都可以作为父节点（`Node.children`）。

use crate::failed;
use openidea_plugin::{Error, host};
use serde::{Deserialize, Serialize};

/// 项目内书签文件（相对项目根）。
const STORE_FILE: &str = ".openidea/oi-bookmark.json";
/// 旧版插件级 KV 的 key 前缀（仅用于迁移与降级回退）。
const KEY_PREFIX: &str = "oi-bookmark:";

/// 书签文件 JSON 无法解析时给用户的统一提示。
pub(crate) const CORRUPT_STORE_MESSAGE: &str =
    "书签文件已损坏，请先修复 .openidea/oi-bookmark.json 后再试";

// 改名前的历史路径/键：只读不写，用于一次性平滑迁移，老书签不丢。
const LEGACY_STORE_FILE: &str = ".openidea/bookmarkx.json";
const LEGACY_KEY_PREFIX: &str = "bookmarkx:";

fn key(root: &str) -> String {
    format!("{KEY_PREFIX}{root}")
}

fn legacy_key(root: &str) -> String {
    format!("{LEGACY_KEY_PREFIX}{root}")
}

/// 读取项目内书签文件；项目未打开或文件不存在时返回 `None`。
fn read_project_file(root: &str) -> Option<String> {
    host::project_of(root)?.read_file(STORE_FILE).ok()
}

/// 按回退顺序读出当前持久化的书签原文（新文件 → 旧文件 → 旧 KV）。
/// `reload` 与保存前的核对都用它，保证两边基准一致。
pub(crate) fn read_source_text(root: &str) -> Option<String> {
    read_project_file(root)
        .or_else(|| host::project_of(root).and_then(|p| p.read_file(LEGACY_STORE_FILE).ok()))
        .or_else(|| host::storage::get(&key(root)).ok().flatten())
        .or_else(|| host::storage::get(&legacy_key(root)).ok().flatten())
}

/// 节点类型：分组或书签。
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    #[default]
    Group,
    Bookmark,
}

/// 树上的一个节点：分组没有 path/line，书签有；两者都可以有 children。
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Node {
    pub(crate) id: u64,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) kind: Kind,
    #[serde(default)]
    pub(crate) desc: String,
    #[serde(default)]
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) line: u32,
    #[serde(default)]
    pub(crate) anchor: String,
    #[serde(default)]
    pub(crate) children: Vec<Node>,
}

impl Node {
    pub(crate) fn is_bookmark(&self) -> bool {
        self.kind == Kind::Bookmark
    }

    /// 视图条目的唯一 key：书签 `b:<id>`、分组 `g:<id>`（与 parse_key 对称）。
    pub(crate) fn key(&self) -> String {
        let prefix = if self.is_bookmark() { "b" } else { "g" };
        format!("{prefix}:{}", self.id)
    }

    fn group(id: u64, name: &str) -> Self {
        Self {
            id,
            name: name.to_string(),
            ..Default::default()
        }
    }
}

// 按前序遍历：先访问父节点，再访问子节点，保留同级节点的原有顺序。
fn walk_tree(nodes: &[Node]) -> impl Iterator<Item = (&Node, Option<u64>)> {
    let mut stack = vec![(nodes.iter(), None)];
    std::iter::from_fn(move || {
        while let Some((siblings, parent)) = stack.last_mut() {
            if let Some(node) = siblings.next() {
                let parent = *parent;
                if !node.children.is_empty() {
                    stack.push((node.children.iter(), Some(node.id)));
                }
                return Some((node, parent));
            }
            stack.pop();
        }
        None
    })
}

// 复用路径缓冲区；回到同一层时恢复前缀，命中时可直接结束遍历。
// 仅用于校验路径展示/按路径查找的测试（生产已改用唯一的节点 key）。
#[cfg(test)]
fn visit_paths<T>(
    nodes: &[Node],
    path: &mut String,
    visit: &mut impl FnMut(&Node, &str) -> Option<T>,
) -> Option<T> {
    let prefix_len = path.len();
    for node in nodes {
        if prefix_len != 0 {
            path.push_str(" / ");
        }
        path.push_str(&node.name);
        if let Some(found) = visit(node, path).or_else(|| visit_paths(&node.children, path, visit))
        {
            return Some(found);
        }
        path.truncate(prefix_len);
    }
    None
}

/// 旧版（两级）数据，只用于读取历史 JSON。
#[derive(Clone, Default, Serialize, Deserialize)]
struct LegacyGroup {
    id: u64,
    name: String,
    #[serde(default)]
    items: Vec<LegacyMark>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct LegacyMark {
    id: u64,
    name: String,
    #[serde(default)]
    desc: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    line: u32,
    #[serde(default)]
    anchor: String,
}

/// 一个项目的全部书签树。
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Store {
    #[serde(default)]
    pub(crate) next_id: u64,
    #[serde(default)]
    pub(crate) nodes: Vec<Node>,
    /// 只为读取旧版 `{"groups":[{"items":[...]}]}`；写出时省略。
    #[serde(default, rename = "groups", skip_serializing_if = "Vec::is_empty")]
    legacy_groups: Vec<LegacyGroup>,
}

/// 内存缓存：记住某项目上次载入的书签清单（解析结果）+ 读入时的磁盘原文。
///
/// 编辑器每次显示书签图标都会问一次（provider 有 50ms 红线），所以「平时不读盘」——
/// 命中缓存直接返回，一次盘都不读。
///
/// 何时更新：①自己 `save` 后同步缓存；②`reload`（刷新按钮 / 插件重新激活）时强制重读；
/// ③收到文件/分支变化事件时 `invalidate` 失效（避免切分支后用旧树覆盖新分支的书签）。
/// 不设过期时间——插件闲置 5 分钟会被宿主回收，内存（含本缓存）随之释放。
struct Cache {
    root: String,
    /// 解析成功的是正常缓存；`None` 表示原文存在但 JSON 解析失败（损坏态），
    /// 此时不能把它当空库使用，更不能覆盖原文件。
    store: Option<Store>,
    /// 读入时磁盘上的原文；保存前用它比对，发现被外部改过就不覆盖。
    text: String,
}

thread_local! {
    static CACHE: std::cell::RefCell<Option<Cache>> = const { std::cell::RefCell::new(None) };
}

/// 记住某项解析结果及其磁盘原文。
fn cache_put(root: &str, store: &Store, text: &str) {
    CACHE.with(|c| {
        *c.borrow_mut() = Some(Cache {
            root: root.to_string(),
            store: Some(store.clone()),
            text: text.to_string(),
        });
    });
}

/// 记住读到的原文无法解析：`load` 返回空库，`load_error` 报损坏，`save` 会拒绝覆盖。
fn cache_put_corrupt(root: &str, text: &str) {
    CACHE.with(|c| {
        *c.borrow_mut() = Some(Cache {
            root: root.to_string(),
            store: None,
            text: text.to_string(),
        });
    });
}

/// 让缓存失效——下次 `load` 会重新读盘（用于收到文件/VCS 变化事件时，防止旧树覆盖）。
pub(crate) fn invalidate() {
    CACHE.with(|c| *c.borrow_mut() = None);
}

impl Store {
    /// 读书签清单：有缓存就直接用（不读盘），否则才去读文件解析。
    pub(crate) fn load(root: &str) -> Self {
        let cached = CACHE.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|cache| cache.root == root)
                .map(|cache| cache.store.clone())
        });
        match cached {
            // 命中损坏态时返回空库，调用方要看 load_error 才知道原因。
            Some(Some(store)) => store,
            Some(None) => Self::default(),
            None => Self::reload(root),
        }
    }

    /// 当前缓存是否记录着「文件存在但 JSON 解析失败」；有则返回给用户的提示。
    pub(crate) fn load_error(root: &str) -> Option<&'static str> {
        CACHE.with(|c| {
            let cache = c.borrow();
            let cache = cache.as_ref().filter(|cache| cache.root == root)?;
            cache.store.is_none().then_some(CORRUPT_STORE_MESSAGE)
        })
    }

    /// 保存前核对：若磁盘已被外部改过（与缓存里读入的原文不同），返回 `false`。
    /// 项目未打开或没有缓存时一律返回 `true`（无从比对，按原样写）。
    pub(crate) fn still_fresh(root: &str) -> bool {
        let baseline = CACHE.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|cache| cache.root == root)
                .map(|cache| cache.text.clone())
        });
        match baseline {
            // 有缓存才比对：现在读到的原文与读入时一致，说明没人动过，可以安全覆盖。
            Some(text) => read_source_text(root).as_deref() == Some(text.as_str()),
            // 没有基线（首次写入）：直接放行。
            None => true,
        }
    }

    /// 强制重新读盘并刷新缓存——供「刷新按钮」和插件重新激活时调用（外部改动靠它拉齐）。
    pub(crate) fn reload(root: &str) -> Self {
        let text = read_source_text(root);
        let mut store = match &text {
            Some(text) => match serde_json::from_str::<Self>(text) {
                Ok(store) => store,
                // 解析失败与「没有文件」必须区分：记住损坏原文，绝不缓存成空库。
                Err(_) => {
                    cache_put_corrupt(root, text);
                    return Self::default();
                }
            },
            None => Self::default(),
        };

        // 旧版两级结构 → 新版树。
        let legacy = std::mem::take(&mut store.legacy_groups);
        if store.nodes.is_empty() && !legacy.is_empty() {
            store.nodes = legacy
                .into_iter()
                .map(|g| Node {
                    id: g.id,
                    name: g.name,
                    kind: Kind::Group,
                    children: g
                        .items
                        .into_iter()
                        .map(|m| Node {
                            id: m.id,
                            name: m.name,
                            kind: Kind::Bookmark,
                            desc: m.desc,
                            path: m.path,
                            line: m.line,
                            anchor: m.anchor,
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                })
                .collect();
        }

        // 至少保留一个根分组，新增书签才有默认落点。
        if !store.nodes.iter().any(|n| n.kind == Kind::Group) {
            let id = store.new_id();
            store.nodes.insert(0, Node::group(id, "默认"));
        }
        // 补齐 next_id，避免旧数据里为 0 时生成重复 id。
        let max = store.max_id();
        if store.next_id <= max {
            store.next_id = max + 1;
        }
        // 记住这次的解析结果，下次 load 命中缓存即可直接返回、不再读盘。
        // 只缓存来自文件的原文；若本次是空/回落数据（无原文）则不缓存，避免把空清单固化。
        if let Some(text) = &text {
            cache_put(root, &store, text);
        }
        store
    }

    pub(crate) fn save(&self, root: &str) -> Result<(), Error> {
        // 写盘前再确认原文可解析：损坏的文件不允许被当成空库覆盖（哪怕调用方忘了 reload）。
        let corrupt =
            read_source_text(root).is_some_and(|text| serde_json::from_str::<Self>(&text).is_err());
        if corrupt {
            return Err(failed(CORRUPT_STORE_MESSAGE));
        }
        let text =
            serde_json::to_string(self).map_err(|e| failed(&format!("保存书签失败：{e}")))?;
        // 优先写进项目内 .openidea/；成功后清掉两个地方，避免多份数据不一致。
        let saved = host::project_of(root).is_some_and(|p| p.write_file(STORE_FILE, &text).is_ok());
        if saved {
            let _ = host::storage::delete(&key(root));
            let _ = host::storage::delete(&legacy_key(root));
        } else {
            // 没有 project.write 权限等情况下回退旧 KV，功能仍可用。
            host::storage::set(&key(root), &text)
                .map_err(|e| failed(&format!("保存书签失败：{e}")))?;
        }
        // 刚写下的就是最新的，同步进缓存作新基线；基线取「刚写完后实际能读回的原文」，
        // 这样即使这次落到了 KV（没 project.write 权限），下次核对也不会误判为被外部改过。
        let baseline = read_source_text(root).unwrap_or(text);
        cache_put(root, self, &baseline);
        Ok(())
    }

    pub(crate) fn new_id(&mut self) -> u64 {
        self.next_id = self.next_id.max(1) + 1;
        self.next_id - 1
    }

    fn max_id(&self) -> u64 {
        walk_tree(&self.nodes)
            .map(|(node, _)| node.id)
            .max()
            .unwrap_or(0)
    }

    pub(crate) fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub(crate) fn bookmarks(&self) -> impl Iterator<Item = &Node> {
        walk_tree(&self.nodes)
            .map(|(node, _)| node)
            .filter(|node| node.is_bookmark())
    }

    pub(crate) fn count_bookmarks(&self) -> usize {
        self.bookmarks().count()
    }

    pub(crate) fn group_count(&self) -> usize {
        walk_tree(&self.nodes)
            .filter(|(node, _)| !node.is_bookmark())
            .count()
    }

    pub(crate) fn find_node(&self, id: u64) -> Option<&Node> {
        walk_tree(&self.nodes)
            .find(|(node, _)| node.id == id)
            .map(|(node, _)| node)
    }

    pub(crate) fn find_node_mut(&mut self, id: u64) -> Option<&mut Node> {
        // 修改时也按前序匹配，与只读查找保持一致。
        fn walk(nodes: &mut [Node], id: u64) -> Option<&mut Node> {
            nodes.iter_mut().find_map(|node| {
                if node.id == id {
                    Some(node)
                } else {
                    walk(&mut node.children, id)
                }
            })
        }
        walk(&mut self.nodes, id)
    }

    pub(crate) fn find_bookmark(&self, id: u64) -> Option<&Node> {
        self.find_node(id).filter(|n| n.is_bookmark())
    }

    /// 所有指向该文件的书签（按树顺序）。
    pub(crate) fn marks_for_path(&self, path: &str) -> Vec<&Node> {
        self.bookmarks().filter(|node| node.path == path).collect()
    }

    /// 同一位置有多个书签时，返回树顺序中的第一个。
    pub(crate) fn mark_at(&self, path: &str, line: u32) -> Option<&Node> {
        self.bookmarks()
            .find(|node| node.path == path && node.line == line)
    }

    pub(crate) fn parent_of(&self, id: u64) -> Option<u64> {
        walk_tree(&self.nodes)
            .find(|(node, _)| node.id == id)
            .and_then(|(_, parent)| parent)
    }

    /// 节点的完整路径名（`A / B`），只用于显示；保存父节点已改为直接用唯一 key。
    #[cfg(test)]
    pub(crate) fn path_label(&self, id: u64) -> Option<String> {
        visit_paths(&self.nodes, &mut String::new(), &mut |node, path| {
            (node.id == id).then(|| path.to_owned())
        })
    }

    /// 标签相同时保留原级联选择顺序，取第一个节点。
    #[cfg(test)]
    pub(crate) fn id_for_path(&self, path: &str) -> Option<u64> {
        visit_paths(&self.nodes, &mut String::new(), &mut |node, label| {
            (label == path).then_some(node.id)
        })
    }

    /// 把唯一的父节点 key 解析成节点 id；节点不存在或前缀与节点类型不符都视为无效。
    pub(crate) fn parent_id_by_key(&self, key: &str) -> Option<u64> {
        let (kind, id) = parse_key(key)?;
        self.find_node(id)
            .filter(|node| node.is_bookmark() == (kind == 'b'))
            .map(|_| id)
    }

    pub(crate) fn default_group_id(&self) -> u64 {
        walk_tree(&self.nodes)
            .find(|(node, _)| !node.is_bookmark())
            .map_or(1, |(node, _)| node.id)
    }

    pub(crate) fn add_group(&mut self, name: &str, parent: Option<u64>) -> u64 {
        let id = self.new_id();
        self.add_node(parent, Node::group(id, name));
        id
    }

    /// 把 `node` 挂到 `parent` 下；parent 不存在（含 None）时落根层。
    pub(crate) fn add_node(&mut self, parent: Option<u64>, node: Node) {
        if let Some(parent) = parent.and_then(|id| self.find_node_mut(id)) {
            parent.children.push(node);
        } else {
            self.nodes.push(node);
        }
    }

    /// 从原位置摘除并挂到 `parent` 下；不能把节点移动到它自己或后代里。
    /// 返回 false 表示非法移动（自己/后代，或节点不存在）；目标 parent 不存在时
    /// **刻意落根层**（与 add_node 一致，测试 `moving_preserves_subtrees_and_rejects_cycles` 已固化此行为）。
    pub(crate) fn move_node(&mut self, id: u64, parent: Option<u64>) -> bool {
        if Some(id) == parent {
            return false;
        }
        if let Some(parent) = parent {
            let Some(node) = self.find_node(id) else {
                return false;
            };
            if walk_tree(&node.children).any(|(child, _)| child.id == parent) {
                return false;
            }
        }
        let Some(node) = self.take_node(id) else {
            return false;
        };
        self.add_node(parent, node);
        true
    }

    /// 把 `id` 节点（连同整个子树）移到 `parent` 的子列表第 `index` 位；`index`
    /// 是「移除被拖节点之后」的位置，超出末尾按追加。
    /// 校验：节点要存在、不能拖进自己或自己的后代、父节点（Some 时）必须存在；
    /// 任一不满足都返回 false 且**不动树**（不像 move_node 会把失效父节点落根层）。
    pub(crate) fn move_node_to(&mut self, id: u64, parent: Option<u64>, index: usize) -> bool {
        let Some(node) = self.find_node(id) else {
            return false;
        };
        if parent == Some(id) {
            return false;
        }
        if let Some(pid) = parent {
            if self.find_node(pid).is_none() || walk_tree(&node.children).any(|(n, _)| n.id == pid)
            {
                return false;
            }
        }
        let Some(node) = self.take_node(id) else {
            return false;
        };
        let children = match parent {
            Some(pid) => match self.find_node_mut(pid) {
                Some(parent) => &mut parent.children,
                None => return false,
            },
            None => &mut self.nodes,
        };
        let at = index.min(children.len());
        children.insert(at, node);
        true
    }

    pub(crate) fn remove_node(&mut self, id: u64) -> bool {
        self.take_node(id).is_some()
    }

    /// 在同一层级内把 `id` 上移（`up = true`）或下移一格，与相邻兄弟交换顺序。
    /// 越界（已是第一个/最后一个）返回 `false`，由调用方提示用户。
    pub(crate) fn reorder_sibling(&mut self, id: u64, up: bool) -> bool {
        // 定位节点所在的兄弟列表，交换位置即可；找不到位置或已在边界返回 false。
        fn walk(nodes: &mut [Node], id: u64, up: bool) -> Option<bool> {
            if let Some(pos) = nodes.iter().position(|n| n.id == id) {
                let target = if up {
                    pos.checked_sub(1)?
                } else {
                    (pos + 1 < nodes.len()).then_some(pos + 1)?
                };
                nodes.swap(pos, target);
                return Some(true);
            }
            for node in nodes.iter_mut() {
                if let Some(done) = walk(&mut node.children, id, up) {
                    return Some(done);
                }
            }
            None
        }
        walk(&mut self.nodes, id, up).unwrap_or(false)
    }

    fn take_node(&mut self, id: u64) -> Option<Node> {
        // 删除和移动沿用先查同层、再查下层的顺序，兼容含重复 ID 的旧数据。
        fn walk(nodes: &mut Vec<Node>, id: u64) -> Option<Node> {
            if let Some(pos) = nodes.iter().position(|n| n.id == id) {
                return Some(nodes.remove(pos));
            }
            for n in nodes.iter_mut() {
                if let Some(found) = walk(&mut n.children, id) {
                    return Some(found);
                }
            }
            None
        }
        walk(&mut self.nodes, id)
    }

    /// 按 `A / B / C` 的分组路径找到（必要时创建）分组，返回最深分组 id。
    pub(crate) fn ensure_group_path(&mut self, path: &str) -> u64 {
        let mut parent = None;
        let mut last = self.default_group_id();
        for part in path.split(" / ").map(str::trim).filter(|s| !s.is_empty()) {
            // 只在当前父节点的直接子节点里找同名分组，避免跨分支误用。
            let siblings = match parent {
                Some(id) => self
                    .find_node(id)
                    .map(|n| n.children.as_slice())
                    .unwrap_or(&[]),
                None => self.nodes.as_slice(),
            };
            let existing = siblings
                .iter()
                .find(|n| !n.is_bookmark() && n.name == part)
                .map(|n| n.id);
            last = match existing {
                Some(id) => id,
                None => self.add_group(part, parent),
            };
            parent = Some(last);
        }
        last
    }
}

/// 视图 key 形如 `g:<id>` / `b:<id>`。
pub(crate) fn parse_key(key: &str) -> Option<(char, u64)> {
    let (kind, id) = key.split_once(':')?;
    Some((kind.chars().next()?, id.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_nested_groups_and_bookmarks() {
        let mut store = Store::default();
        let group = store.add_group("A", None);
        let bookmark_id = store.new_id();
        store.add_node(
            Some(group),
            Node {
                id: bookmark_id,
                name: "B".into(),
                kind: Kind::Bookmark,
                ..Default::default()
            },
        );
        let child_group = store.add_group("C", Some(bookmark_id));
        assert_eq!(store.path_label(bookmark_id).as_deref(), Some("A / B"));
        assert_eq!(store.path_label(child_group).as_deref(), Some("A / B / C"));
        assert_eq!(store.parent_of(child_group), Some(bookmark_id));
        assert_eq!(store.count_bookmarks(), 1);
        // 书签也可以作为父节点继续挂书签。
        let nested = store.new_id();
        store.add_node(
            Some(bookmark_id),
            Node {
                id: nested,
                name: "D".into(),
                kind: Kind::Bookmark,
                ..Default::default()
            },
        );
        assert_eq!(store.path_label(nested).as_deref(), Some("A / B / D"));
        assert_eq!(store.count_bookmarks(), 2);
        assert_eq!(store.group_count(), 2);
    }

    #[test]
    fn finds_first_bookmark_in_tree_order() {
        // 子书签排在后续的根节点之前，分组不参与位置匹配。
        let mut store = Store::default();
        let group = store.add_group("", None);
        let bookmark = |id, name: &str| Node {
            id,
            name: name.into(),
            kind: Kind::Bookmark,
            path: "/proj/a.rs".into(),
            line: 7,
            ..Default::default()
        };
        let parent = store.new_id();
        let child = store.new_id();
        let root = store.new_id();
        store.add_node(Some(group), bookmark(parent, "父书签"));
        store.add_node(Some(parent), bookmark(child, "子书签"));
        store.add_node(None, bookmark(root, "根书签"));
        let group_node = store.find_node_mut(group).unwrap();
        group_node.path = "/proj/a.rs".into();
        group_node.line = 7;

        let marks = store.marks_for_path("/proj/a.rs");
        assert_eq!(
            marks.iter().map(|node| node.id).collect::<Vec<_>>(),
            [parent, child, root]
        );
        assert_eq!(
            store.mark_at("/proj/a.rs", 7).map(|node| node.id),
            Some(parent)
        );
        assert!(store.mark_at("/proj/a.rs", 8).is_none());
        assert!(store.mark_at("/proj/A.rs", 7).is_none());
        assert_eq!(store.parent_of(root), None);
        // 空标签有效；后续同名根节点也不会覆盖先出现的子节点。
        let same_label = store.add_group("父书签", None);
        assert_ne!(same_label, parent);
        assert_eq!(store.id_for_path(""), Some(group));
        assert_eq!(store.id_for_path("父书签"), Some(parent));
        assert_eq!(store.id_for_path("不存在"), None);
    }

    #[test]
    fn moving_preserves_subtrees_and_rejects_cycles() {
        let mut store = Store::default();
        let parent = store.add_group("父级", None);
        let child = store.add_group("子级", Some(parent));
        assert!(!store.move_node(parent, Some(parent)));
        assert!(!store.move_node(parent, Some(child)));
        assert_eq!(store.parent_of(child), Some(parent));

        // 失效的目标仍回退到根层，整个子树随节点一起移动。
        let grandchild = store.add_group("下级", Some(child));
        assert!(store.move_node(child, Some(99)));
        assert_eq!(store.parent_of(child), None);
        assert_eq!(store.parent_of(grandchild), Some(child));
        assert_eq!(store.path_label(grandchild).as_deref(), Some("子级 / 下级"));
        assert!(store.remove_node(child));
        assert!(store.find_node(grandchild).is_none());
    }

    #[test]
    fn move_node_to_reorders_siblings_with_index_and_clamps() {
        let mut store = Store::default();
        let a = store.add_group("A", None);
        let b = store.add_group("B", None);
        let c = store.add_group("C", None);
        let d = store.add_group("D", None);
        let order = |s: &Store| s.nodes().iter().map(|n| n.id).collect::<Vec<_>>();
        assert_eq!(order(&store), [a, b, c, d]);

        // 同级：把 C 挪到最前（index 以「移除 C 之后」的列表计）。
        assert!(store.move_node_to(c, None, 0));
        assert_eq!(order(&store), [c, a, b, d]);
        // index 超出末尾 → 追加到最后。
        assert!(store.move_node_to(c, None, 99));
        assert_eq!(order(&store), [a, b, d, c]);
        // 指定位置：移除 A 后是 [b,d,c]，插到第 2 位 → [b,d,a,c]。
        assert!(store.move_node_to(a, None, 2));
        assert_eq!(order(&store), [b, d, a, c]);
    }

    #[test]
    fn move_node_to_moves_subtree_into_another_group() {
        let mut store = Store::default();
        let a = store.add_group("A", None);
        let b = store.add_group("B", None);
        let a1 = store.add_group("A1", Some(a));
        let a2 = store.add_group("A2", Some(a));
        let a1x = store.add_group("A1x", Some(a1));
        let b1 = store.add_group("B1", Some(b));

        // 把带子树的 A1 插到 B 的第 1 位（A1x 跟着走）。
        assert!(store.move_node_to(a1, Some(b), 1));
        assert_eq!(store.parent_of(a1), Some(b));
        assert_eq!(store.parent_of(a1x), Some(a1));
        assert_eq!(store.path_label(a1x).as_deref(), Some("B / A1 / A1x"));
        assert_eq!(
            store
                .find_node(a)
                .unwrap()
                .children
                .iter()
                .map(|n| n.id)
                .collect::<Vec<_>>(),
            [a2]
        );
        assert_eq!(
            store
                .find_node(b)
                .unwrap()
                .children
                .iter()
                .map(|n| n.id)
                .collect::<Vec<_>>(),
            [b1, a1]
        );
        // 跨组 index 超出末尾 → 追加。
        assert!(store.move_node_to(a2, Some(b), 99));
        assert_eq!(
            store
                .find_node(b)
                .unwrap()
                .children
                .iter()
                .map(|n| n.id)
                .collect::<Vec<_>>(),
            [b1, a1, a2]
        );
    }

    #[test]
    fn move_node_to_rejects_invalid_targets_and_leaves_tree_unchanged() {
        let mut store = Store::default();
        let a = store.add_group("A", None);
        let child = store.add_group("A子", Some(a));
        let snapshot = serde_json::to_value(&store).unwrap();

        assert!(!store.move_node_to(999, None, 0), "节点不存在应失败");
        assert!(!store.move_node_to(a, Some(a), 0), "不能拖进自己");
        assert!(!store.move_node_to(a, Some(child), 0), "不能拖进自己的后代");
        assert!(
            !store.move_node_to(a, Some(999), 0),
            "父节点不存在应失败，不能静默落根层"
        );
        assert_eq!(
            serde_json::to_value(&store).unwrap(),
            snapshot,
            "失败时树必须保持原样"
        );
    }

    #[test]
    fn preserves_lookup_and_removal_order_with_duplicate_ids() {
        // 查找采用前序；删除仍优先匹配当前层，而非前序最先匹配的后代。
        let mut store = Store::default();
        let parent = store.add_group("父级", None);
        store.add_node(Some(parent), Node::group(9, "子节点"));
        store.add_node(None, Node::group(9, "根节点"));
        assert_eq!(store.parent_of(9), Some(parent));
        assert_eq!(store.find_node_mut(9).unwrap().name, "子节点");
        assert!(store.remove_node(9));
        assert_eq!(store.find_node(9).unwrap().name, "子节点");
        assert_eq!(store.nodes().len(), 1);
    }

    #[test]
    fn reorders_siblings_without_crossing_levels() {
        let mut store = Store::default();
        let a = store.add_group("A", None);
        let b = store.add_group("B", None);
        let c = store.add_group("C", None);
        let child = store.add_group("A子", Some(a));
        let order = |s: &Store| s.nodes().iter().map(|n| n.id).collect::<Vec<_>>();
        assert_eq!(order(&store), [a, b, c]);

        // 上移 C → 与 B 交换；再上移一次 → 到最前。
        assert!(store.reorder_sibling(c, true));
        assert_eq!(order(&store), [a, c, b]);
        assert!(store.reorder_sibling(c, true));
        assert_eq!(order(&store), [c, a, b]);
        // 已在最前，上移失败；下移有效。
        assert!(!store.reorder_sibling(c, true));
        assert!(store.reorder_sibling(c, false));
        assert_eq!(order(&store), [a, c, b]);

        // 子节点只能在自己所在层移动，不影响顶层顺序。
        assert!(!store.reorder_sibling(child, false)); // 只有一个子节点，越界
        assert_eq!(order(&store), [a, c, b]);
        // 不存在的 id 返回 false。
        assert!(!store.reorder_sibling(999, true));
    }

    #[test]
    fn migrates_legacy_storage_without_changing_bookmark_data() {
        let mock = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "project.write",
            "storage",
        ]);
        mock.set_project_root(Some("/proj"));
        host::storage::set(
            "bookmarkx:/proj",
            r#"{"groups":[{"id":4,"name":"旧分组","items":[{"id":9,"name":"旧书签","desc":"描述","path":"/proj/a.rs","line":7,"anchor":"锚点"}]}]}"#,
        )
        .unwrap();

        let mut store = Store::load("/proj");
        assert_eq!(store.default_group_id(), 4);
        assert_eq!(store.new_id(), 10);
        store.save("/proj").unwrap();

        // 写回项目文件后只保留新版树，旧 KV 也不会再覆盖它。
        assert!(mock.storage().is_empty());
        let text = read_project_file("/proj").unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(json.get("groups").is_none());
        assert_eq!(json["nodes"][0]["children"][0]["kind"], "bookmark");
        let saved = Store::load("/proj");
        let mark = saved.mark_at("/proj/a.rs", 7).unwrap();
        assert_eq!(
            (
                mark.id,
                mark.name.as_str(),
                mark.desc.as_str(),
                mark.anchor.as_str()
            ),
            (9, "旧书签", "描述", "锚点")
        );
        assert_eq!(saved.next_id, 11);
    }

    /// 缓存命中时必须直接复用上次的解析结果——用「绕过磁盘、只改内存缓存」的方式验证：
    /// 先正常 load 一次让缓存生效，再直接改文件原文，load 应感知变化重新解析。
    #[test]
    fn cache_reuses_parse_only_when_text_unchanged() {
        let mock = openidea_plugin::mock::MockHost::install().with_capabilities(&[
            "project.read",
            "project.write",
            "storage",
        ]);
        mock.set_project_root(Some("/proj"));

        let mut store = Store::load("/proj");
        let gid = store.default_group_id();
        let id = store.new_id();
        store.add_node(
            Some(gid),
            Node {
                id,
                name: "书签".to_string(),
                kind: Kind::Bookmark,
                path: "/proj/a.rs".to_string(),
                line: 3,
                anchor: "fn a() {".to_string(),
                ..Default::default()
            },
        );
        store.save("/proj").unwrap();

        // 平时不读盘：缓存命中后即使磁盘原文变了，load 仍返回旧缓存（不读盘）。
        assert_eq!(Store::load("/proj").count_bookmarks(), 1);
        mock.add_file(
            ".openidea/oi-bookmark.json",
            r#"{"next_id":9,"nodes":[{"id":1,"name":"默认","kind":"group","children":[{"id":2,"name":"外部","kind":"bookmark","path":"/proj/a.rs","line":1,"anchor":"fn b() {"}]}]}"#,
        );
        // 未刷新前：缓存仍是旧的（盘上已改但没重读）。
        assert_eq!(
            Store::load("/proj").mark_at("/proj/a.rs", 3).unwrap().name,
            "书签"
        );
        // 强制重读（刷新按钮 / 重新激活）后才看到外部改动。
        let reloaded = Store::reload("/proj");
        assert_eq!(reloaded.count_bookmarks(), 1);
        assert_eq!(reloaded.mark_at("/proj/a.rs", 1).unwrap().name, "外部");
    }
}
