use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const GROUP_COLORS: &[&str] = &[
    "#ff6b35", "#38bdf8", "#34d399", "#a78bfa", "#fbbf24", "#f472b6", "#2dd4bf", "#fb7185",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedPopup {
    pub url: String,
    pub blocked_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tab {
    pub id: String,
    #[serde(default)]
    pub numeric_id: u32,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub favicon: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub bookmark_id: Option<String>,
    pub sleeping: bool,
    pub pinned: bool,
    #[serde(default)]
    pub audible: bool,
    #[serde(default)]
    pub mpv_active: bool,
    #[serde(default)]
    pub loading: bool,
    pub last_active_ms: i64,
    #[serde(default)]
    pub blocked_ads: u32,
    #[serde(default)]
    pub blocked_popups: u32,
    #[serde(default)]
    pub recent_blocked_popups: Vec<BlockedPopup>,
    #[serde(default)]
    pub custom_title: Option<String>,
    #[serde(default)]
    pub mpv_launch: Option<MpvLaunchSpec>,
    #[serde(default)]
    pub pending_workflow_sync: bool,
    /// Vesper paused and muted this tab because it is in the background.
    #[serde(default)]
    pub auto_paused: bool,
    /// Ask sites for their phone version (a mobile user agent).
    #[serde(default)]
    pub mobile: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvLaunchSpec {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub audio_url: Option<String>,
    #[serde(default)]
    pub relay_token: Option<String>,
    /// Where libmpv writes its log, so a stream that won't play can be diagnosed.
    #[serde(default)]
    pub log_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabGroup {
    pub id: String,
    pub title: String,
    pub color: String,
    pub collapsed: bool,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub workflow_root_id: Option<String>,
    #[serde(default)]
    pub dirty: bool,
    /// Split layout shown when a tab of this group is in view:
    /// "cols2", "rows2", "main-side" or "grid4". None = one tab at a time.
    #[serde(default)]
    pub layout: Option<String>,
    /// Where the dividers sit, as a fraction of the page area.
    #[serde(default = "half")]
    pub split_x: f64,
    #[serde(default = "half")]
    pub split_y: f64,
    /// The group's split view: which tabs share the page and how. It stays
    /// as made until a tab is taken out or the view is separated.
    #[serde(default)]
    pub view: Option<SplitNode>,
}

/// A split view is a tree of rows and columns. A pane holds one tab (an
/// empty id is a free space waiting for a tab); a split lays any number of
/// parts side by side ("h") or above each other ("v"), each with its share.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SplitNode {
    Leaf {
        tab_id: String,
        /// Kept as it is by the "equal sizes" and "same size as" tools.
        #[serde(default)]
        locked: bool,
        /// Other tabs sharing this pane, hidden behind the one shown.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        stack: Vec<String>,
    },
    Split {
        dir: String,
        #[serde(default)]
        children: Vec<SplitNode>,
        /// Share of each child, adding up to 1.
        #[serde(default)]
        sizes: Vec<f64>,
        // The first version stored two sides and one ratio; read, never written.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        a: Option<Box<SplitNode>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        b: Option<Box<SplitNode>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ratio: Option<f64>,
    },
}

pub type PaneRect = (i32, i32, u32, u32);

const MIN_SHARE: f64 = 0.05;

/// "0.2:1" names the border after part 1 of the split reached by taking
/// part 0, then part 2. The root split has an empty first half (":0").
fn parse_border(path: &str) -> Option<(Vec<usize>, usize)> {
    let (node, idx) = path.rsplit_once(':')?;
    let idx = idx.parse().ok()?;
    let steps = if node.is_empty() {
        Vec::new()
    } else {
        node.split('.').map(|s| s.parse().ok()).collect::<Option<Vec<usize>>>()?
    };
    Some((steps, idx))
}

fn normalise(sizes: &mut Vec<f64>, n: usize) {
    if sizes.len() != n || sizes.iter().any(|s| !s.is_finite() || *s <= 0.0) {
        *sizes = vec![1.0 / n.max(1) as f64; n];
    }
    let sum: f64 = sizes.iter().sum();
    if sum > 0.0 {
        for s in sizes.iter_mut() {
            *s /= sum;
        }
    }
}

impl SplitNode {
    pub fn leaf(id: &str) -> SplitNode {
        SplitNode::Leaf { tab_id: id.to_string(), locked: false, stack: Vec::new() }
    }

    fn split(dir: &str, children: Vec<SplitNode>) -> SplitNode {
        let n = children.len();
        SplitNode::Split {
            dir: dir.to_string(),
            children,
            sizes: vec![1.0 / n.max(1) as f64; n],
            a: None,
            b: None,
            ratio: None,
        }
    }

    /// Bring the tree into its plain form: old two-sided splits converted, a
    /// row inside a row folded into one row, one-part splits removed.
    pub fn tidy(self) -> SplitNode {
        match self {
            SplitNode::Leaf { .. } => self,
            SplitNode::Split { dir, mut children, mut sizes, a, b, ratio } => {
                if let (Some(a), Some(b)) = (a, b) {
                    let r = ratio.unwrap_or(0.5).clamp(MIN_SHARE, 1.0 - MIN_SHARE);
                    children = vec![*a, *b];
                    sizes = vec![r, 1.0 - r];
                }
                let n = children.len();
                normalise(&mut sizes, n);
                let mut out_c = Vec::new();
                let mut out_s = Vec::new();
                for (child, size) in children.into_iter().zip(sizes) {
                    match child.tidy() {
                        SplitNode::Split { dir: d2, children: c2, sizes: s2, .. } if d2 == dir => {
                            for (c, s) in c2.into_iter().zip(s2) {
                                out_c.push(c);
                                out_s.push(s * size);
                            }
                        }
                        SplitNode::Split { children: c2, .. } if c2.is_empty() => {}
                        other => {
                            out_c.push(other);
                            out_s.push(size);
                        }
                    }
                }
                if out_c.len() == 1 {
                    return out_c.remove(0);
                }
                let n = out_c.len();
                normalise(&mut out_s, n);
                SplitNode::Split { dir, children: out_c, sizes: out_s, a: None, b: None, ratio: None }
            }
        }
    }

    /// Every pane's tab id in order; free spaces give an empty id.
    fn cells(&self, out: &mut Vec<String>) {
        match self {
            SplitNode::Leaf { tab_id, .. } => out.push(tab_id.clone()),
            SplitNode::Split { children, a, b, .. } => {
                for c in children {
                    c.cells(out);
                }
                for c in [a, b].into_iter().flatten() {
                    c.cells(out);
                }
            }
        }
    }

    /// The tabs in the view, in pane order (free spaces left out).
    pub fn leaf_ids(&self) -> Vec<String> {
        let mut v = Vec::new();
        self.cells(&mut v);
        v.retain(|id| !id.is_empty());
        v
    }

    /// Every tab of the view: the shown ones and those stacked behind them.
    pub fn all_ids(&self) -> Vec<String> {
        fn go(n: &SplitNode, out: &mut Vec<String>) {
            match n {
                SplitNode::Leaf { tab_id, stack, .. } => {
                    if !tab_id.is_empty() {
                        out.push(tab_id.clone());
                    }
                    out.extend(stack.iter().cloned());
                }
                SplitNode::Split { children, .. } => children.iter().for_each(|c| go(c, out)),
            }
        }
        let mut v = Vec::new();
        go(self, &mut v);
        v
    }

    fn leaf_with_mut(&mut self, id: &str) -> Option<&mut SplitNode> {
        match self {
            SplitNode::Leaf { tab_id, stack, .. } => {
                (!id.is_empty() && (tab_id == id || stack.iter().any(|t| t == id))).then_some(self)
            }
            SplitNode::Split { children, .. } => children.iter_mut().find_map(|c| c.leaf_with_mut(id)),
        }
    }

    /// The tabs of the pane holding `id`: the shown one first.
    pub fn pane_tabs(&mut self, id: &str) -> Vec<String> {
        match self.leaf_with_mut(id) {
            Some(SplitNode::Leaf { tab_id, stack, .. }) => {
                let mut v = vec![tab_id.clone()];
                v.extend(stack.iter().cloned());
                v
            }
            _ => Vec::new(),
        }
    }

    /// Show a stacked tab in its pane; the one shown goes behind it.
    pub fn bring_forward(&mut self, id: &str) -> bool {
        if let Some(SplitNode::Leaf { tab_id, stack, .. }) = self.leaf_with_mut(id) {
            if let Some(i) = stack.iter().position(|t| t == id) {
                let old = std::mem::replace(tab_id, stack.remove(i));
                stack.insert(0, old);
                return true;
            }
        }
        false
    }

    /// Add `new_id` to the pane of `target` and show it there.
    pub fn stack_onto(&mut self, target: &str, new_id: &str) -> bool {
        if let Some(SplitNode::Leaf { tab_id, stack, .. }) = self.leaf_with_mut(target) {
            let old = std::mem::replace(tab_id, new_id.to_string());
            stack.insert(0, old);
            return true;
        }
        false
    }

    /// Leave only the shown tab in the pane of `id`.
    pub fn clear_stack(&mut self, id: &str) {
        if let Some(SplitNode::Leaf { stack, .. }) = self.leaf_with_mut(id) {
            stack.clear();
        }
    }

    /// The same arrangement with every tab id translated (tab id to bookmark
    /// id for saving, and back for opening). Tabs that have no translation
    /// are left out; a pane left with none disappears.
    pub fn map_ids(&self, f: &dyn Fn(&str) -> Option<String>) -> Option<SplitNode> {
        match self {
            SplitNode::Leaf { tab_id, locked, stack } => {
                if tab_id.is_empty() {
                    return Some(SplitNode::leaf(""));
                }
                let mut ids: Vec<String> =
                    std::iter::once(tab_id).chain(stack.iter()).filter_map(|id| f(id)).collect();
                if ids.is_empty() {
                    return None;
                }
                let first = ids.remove(0);
                Some(SplitNode::Leaf { tab_id: first, locked: *locked, stack: ids })
            }
            SplitNode::Split { dir, children, sizes, .. } => {
                let mut c2 = Vec::new();
                let mut s2 = Vec::new();
                for (c, s) in children.iter().zip(sizes.iter()) {
                    if let Some(m) = c.map_ids(f) {
                        c2.push(m);
                        s2.push(*s);
                    }
                }
                if c2.is_empty() {
                    return None;
                }
                let n = c2.len();
                normalise(&mut s2, n);
                Some(SplitNode::Split { dir: dir.clone(), children: c2, sizes: s2, a: None, b: None, ratio: None }.tidy())
            }
        }
    }

    /// Panes and free spaces together.
    pub fn cell_count(&self) -> usize {
        let mut v = Vec::new();
        self.cells(&mut v);
        v.len()
    }

    pub fn contains(&self, id: &str) -> bool {
        !id.is_empty() && self.leaf_ids().iter().any(|t| t == id)
    }

    /// The tree without that tab; the other parts of its row share the space.
    pub fn without(self, id: &str) -> Option<SplitNode> {
        match self.tidy() {
            SplitNode::Leaf { tab_id, locked, mut stack } => {
                if tab_id == id {
                    // The next tab of the pane's stack takes over, if any.
                    if stack.is_empty() {
                        None
                    } else {
                        let next = stack.remove(0);
                        Some(SplitNode::Leaf { tab_id: next, locked, stack })
                    }
                } else {
                    stack.retain(|t| t != id);
                    Some(SplitNode::Leaf { tab_id, locked, stack })
                }
            }
            SplitNode::Split { dir, children, sizes, .. } => {
                let mut c2 = Vec::new();
                let mut s2 = Vec::new();
                for (c, s) in children.into_iter().zip(sizes) {
                    if let Some(kept) = c.without(id) {
                        c2.push(kept);
                        s2.push(s);
                    }
                }
                if c2.is_empty() {
                    return None;
                }
                let n = c2.len();
                normalise(&mut s2, n);
                Some(SplitNode::Split { dir, children: c2, sizes: s2, a: None, b: None, ratio: None }.tidy())
            }
        }
    }

    /// Put `new_id` on the given side of the pane of `target`: as a new
    /// neighbour in its row when the row runs that way, otherwise by
    /// splitting that pane in two.
    pub fn insert_at(&mut self, target: &str, new_id: &str, side: &str) -> bool {
        let want = if side == "left" || side == "right" { "h" } else { "v" };
        let first = side == "left" || side == "top";
        let pair = |old: SplitNode| {
            let new = SplitNode::leaf(new_id);
            SplitNode::split(want, if first { vec![new, old] } else { vec![old, new] })
        };
        match self {
            SplitNode::Leaf { tab_id, .. } => {
                if tab_id != target {
                    return false;
                }
                let old = self.clone();
                *self = pair(old);
                true
            }
            SplitNode::Split { dir, children, sizes, .. } => {
                let hit = children
                    .iter()
                    .position(|c| matches!(c, SplitNode::Leaf { tab_id, .. } if tab_id == target));
                if let Some(i) = hit {
                    if dir == want {
                        let half = sizes[i] / 2.0;
                        sizes[i] = half;
                        let at = if first { i } else { i + 1 };
                        children.insert(at, SplitNode::leaf(new_id));
                        sizes.insert(at, half);
                    } else {
                        let old = children[i].clone();
                        children[i] = pair(old);
                    }
                    return true;
                }
                children.iter_mut().any(|c| c.insert_at(target, new_id, side))
            }
        }
    }

    /// Fill the n-th free space with a tab.
    pub fn fill_slot(&mut self, n: usize, id: &str) -> bool {
        fn go(node: &mut SplitNode, left: &mut usize, id: &str) -> bool {
            match node {
                SplitNode::Leaf { tab_id, .. } => {
                    if !tab_id.is_empty() {
                        return false;
                    }
                    if *left == 0 {
                        *tab_id = id.to_string();
                        return true;
                    }
                    *left -= 1;
                    false
                }
                SplitNode::Split { children, .. } => children.iter_mut().any(|c| go(c, left, id)),
            }
        }
        let mut left = n;
        go(self, &mut left, id)
    }

    /// The same arrangement with every pane emptied: a layout to save.
    pub fn blank(&self) -> SplitNode {
        match self.clone().tidy() {
            SplitNode::Leaf { .. } => SplitNode::leaf(""),
            SplitNode::Split { dir, children, sizes, .. } => SplitNode::Split {
                dir,
                children: children.iter().map(|c| c.blank()).collect(),
                sizes,
                a: None,
                b: None,
                ratio: None,
            },
        }
    }

    /// Pixel extents of the parts of a split along its direction.
    fn spans(sizes: &[f64], start: i32, extent: u32, gap: u32) -> Vec<(i32, u32)> {
        let n = sizes.len();
        let avail = extent.saturating_sub(gap * n.saturating_sub(1) as u32) as f64;
        let mut out = Vec::with_capacity(n);
        let mut pos = start;
        let mut used = 0u32;
        for (i, s) in sizes.iter().enumerate() {
            let len = if i + 1 == n {
                (avail as u32).saturating_sub(used).max(30)
            } else {
                ((avail * s).round() as u32).max(30)
            };
            out.push((pos, len));
            used += len;
            pos += (len + gap) as i32;
        }
        out
    }

    /// Where each pane goes inside the given area (free spaces have an empty id).
    pub fn rects(&self, x: i32, y: i32, w: u32, h: u32, gap: u32, out: &mut Vec<(String, PaneRect)>) {
        match self {
            SplitNode::Leaf { tab_id, .. } => out.push((tab_id.clone(), (x, y, w, h))),
            SplitNode::Split { dir, children, sizes, .. } => {
                let horizontal = dir == "h";
                let spans = if horizontal { Self::spans(sizes, x, w, gap) } else { Self::spans(sizes, y, h, gap) };
                for (c, (pos, len)) in children.iter().zip(spans) {
                    if horizontal {
                        c.rects(pos, y, len, h, gap, out);
                    } else {
                        c.rects(x, pos, w, len, gap, out);
                    }
                }
            }
        }
    }

    /// Every border: its path, direction, its own rectangle and the
    /// rectangle of the row or column it belongs to.
    pub fn dividers(&self, x: i32, y: i32, w: u32, h: u32, gap: u32, path: &str, out: &mut Vec<(String, String, PaneRect, PaneRect)>) {
        if let SplitNode::Split { dir, children, sizes, .. } = self {
            let horizontal = dir == "h";
            let spans = if horizontal { Self::spans(sizes, x, w, gap) } else { Self::spans(sizes, y, h, gap) };
            for (i, (c, (pos, len))) in children.iter().zip(spans).enumerate() {
                if i + 1 < children.len() {
                    let rd = if horizontal { (pos + len as i32, y, gap, h) } else { (x, pos + len as i32, w, gap) };
                    out.push((format!("{path}:{i}"), dir.clone(), rd, (x, y, w, h)));
                }
                let child_path = if path.is_empty() { i.to_string() } else { format!("{path}.{i}") };
                if horizontal {
                    c.dividers(pos, y, len, h, gap, &child_path, out);
                } else {
                    c.dividers(x, pos, w, len, gap, &child_path, out);
                }
            }
        }
    }

    fn node_mut(&mut self, steps: &[usize]) -> Option<&mut SplitNode> {
        match steps.split_first() {
            None => Some(self),
            Some((i, rest)) => match self {
                SplitNode::Split { children, .. } => children.get_mut(*i)?.node_mut(rest),
                _ => None,
            },
        }
    }

    fn node(&self, steps: &[usize]) -> Option<&SplitNode> {
        match steps.split_first() {
            None => Some(self),
            Some((i, rest)) => match self {
                SplitNode::Split { children, .. } => children.get(*i)?.node(rest),
                _ => None,
            },
        }
    }

    /// The two parts next to a border, as (sizes, index of the first).
    fn border_mut(&mut self, path: &str) -> Option<(&mut Vec<SplitNode>, &mut Vec<f64>, usize)> {
        let (steps, i) = parse_border(path)?;
        match self.node_mut(&steps)? {
            SplitNode::Split { children, sizes, .. } if i + 1 < children.len() => Some((children, sizes, i)),
            _ => None,
        }
    }

    /// Move a border to `value`, its place (0..1) within its row or column.
    /// Only the two parts next to it change.
    pub fn set_ratio(&mut self, path: &str, value: f64) {
        if let Some((_, sizes, i)) = self.border_mut(path) {
            let before: f64 = sizes[..i].iter().sum();
            let pair = sizes[i] + sizes[i + 1];
            let min = MIN_SHARE.min(pair / 2.0);
            let first = (value - before).clamp(min, pair - min);
            sizes[i] = first;
            sizes[i + 1] = pair - first;
        }
    }

    /// The two parts next to a border get the same size; nothing else moves.
    pub fn equalize_pair(&mut self, path: &str) {
        if let Some((_, sizes, i)) = self.border_mut(path) {
            let half = (sizes[i] + sizes[i + 1]) / 2.0;
            sizes[i] = half;
            sizes[i + 1] = half;
        }
    }

    /// Swap the two parts next to a border; the sizes stay where they are.
    pub fn swap(&mut self, path: &str) {
        if let Some((children, _, i)) = self.border_mut(path) {
            children.swap(i, i + 1);
        }
    }

    fn is_locked(&self) -> bool {
        matches!(self, SplitNode::Leaf { locked: true, .. })
    }

    fn equalize_here(&mut self) {
        if let SplitNode::Split { children, sizes, .. } = self {
            let locked: f64 = children.iter().zip(sizes.iter()).filter(|(c, _)| c.is_locked()).map(|(_, s)| *s).sum();
            let free = children.iter().filter(|c| !c.is_locked()).count();
            if free == 0 {
                return;
            }
            let each = ((1.0 - locked) / free as f64).max(MIN_SHARE);
            for (c, s) in children.iter().zip(sizes.iter_mut()) {
                if !c.is_locked() {
                    *s = each;
                }
            }
            let n = children.len();
            normalise(sizes, n);
        }
    }

    /// Equal shares for every unlocked part of the row or column a border is in.
    pub fn equalize_run(&mut self, path: &str) {
        if let Some((steps, _)) = parse_border(path) {
            if let Some(node) = self.node_mut(&steps) {
                node.equalize_here();
            }
        }
    }

    /// Equal shares in every row and column of the whole view.
    pub fn equalize_all(&mut self) {
        self.equalize_here();
        if let SplitNode::Split { children, .. } = self {
            for c in children {
                c.equalize_all();
            }
        }
    }

    pub fn dir_at(&self, path: &str) -> Option<String> {
        let (steps, _) = parse_border(path)?;
        match self.node(&steps)? {
            SplitNode::Split { dir, .. } => Some(dir.clone()),
            _ => None,
        }
    }

    /// Put the two parts next to a border the other way round: side by side
    /// becomes above each other, or back. Only those two change; the rest of
    /// the row or column stays where it is.
    pub fn turn(&mut self, path: &str) {
        if let Some((steps, i)) = parse_border(path) {
            if let Some(SplitNode::Split { dir, children, sizes, .. }) = self.node_mut(&steps) {
                let other = if dir == "h" { "v" } else { "h" };
                if children.len() == 2 {
                    *dir = other.to_string();
                } else if i + 1 < children.len() {
                    let b = children.remove(i + 1);
                    let a = children.remove(i);
                    let (sa, sb) = (sizes[i], sizes.remove(i + 1));
                    let sum = sa + sb;
                    sizes[i] = sum;
                    children.insert(
                        i,
                        SplitNode::Split {
                            dir: other.to_string(),
                            children: vec![a, b],
                            sizes: vec![sa / sum, sb / sum],
                            a: None,
                            b: None,
                            ratio: None,
                        },
                    );
                }
            }
        }
        *self = self.clone().tidy();
    }

    /// Swap two panes, wherever they are; sizes stay with the places.
    pub fn swap_panes(&mut self, x: &str, y: &str) -> bool {
        let (Some(p), Some(q)) = (self.path_of(x), self.path_of(y)) else {
            return false;
        };
        if p == q {
            return false;
        }
        let (Some(a), Some(b)) = (self.node(&p).cloned(), self.node(&q).cloned()) else {
            return false;
        };
        if let Some(n) = self.node_mut(&p) {
            *n = b;
        }
        if let Some(n) = self.node_mut(&q) {
            *n = a;
        }
        true
    }

    /// The given panes take the width (`axis` "h") or height ("v") of the
    /// pane `model`, one of them. Unpicked, unlocked panes beside them make
    /// room. Two picked panes alone in a row can only share it equally.
    pub fn same_size_as(&mut self, ids: &[String], model: &str, axis: &str) -> bool {
        if ids.len() < 2 || !ids.iter().any(|i| i == model) {
            return false;
        }
        let was: Vec<bool> = ids.iter().map(|id| self.locked(id)).collect();
        for id in ids {
            self.set_locked(id, true);
        }
        let mut ok = true;
        for id in ids.iter().filter(|i| *i != model) {
            if !self.match_axis(id, model, axis) {
                ok &= self.share_axis(id, model, axis);
            }
        }
        for (id, w) in ids.iter().zip(was) {
            self.set_locked(id, w);
        }
        ok
    }

    /// Where the width (or height) of a pane is decided: the nearest row
    /// (or column) above it, as (path of that split, index in it).
    fn axis_parent(&self, path: &[usize], axis: &str) -> Option<(Vec<usize>, usize)> {
        (0..path.len()).rev().find_map(|k| match self.node(&path[..k]) {
            Some(SplitNode::Split { dir, .. }) if dir == axis => Some((path[..k].to_vec(), path[k])),
            _ => None,
        })
    }

    /// Give the part holding `id` the width or height of pane `other`.
    /// Unlocked parts beside it give or take the difference.
    pub fn match_axis(&mut self, id: &str, other: &str, axis: &str) -> bool {
        let (Some(p), Some(q)) = (self.path_of(id), self.path_of(other)) else {
            return false;
        };
        let Some((parent, idx)) = self.axis_parent(&p, axis) else {
            return false;
        };
        let (pw, ph) = self.extent(&parent);
        let (ow, oh) = self.extent(&q);
        // A part that holds the model itself must not be squeezed to fit.
        let holds_model = q.len() > parent.len() && q[..parent.len()] == parent[..];
        let model_idx = if holds_model { Some(q[parent.len()]) } else { None };
        if model_idx == Some(idx) {
            return true;
        }
        let Some(SplitNode::Split { children, sizes, .. }) = self.node_mut(&parent) else {
            return false;
        };
        let n = children.len();
        let want = if axis == "h" { ow / pw } else { oh / ph };
        let want = want.clamp(MIN_SHARE, 1.0 - MIN_SHARE * (n as f64 - 1.0));
        let givers: Vec<usize> = (0..n)
            .filter(|i| *i != idx && Some(*i) != model_idx && !children[*i].is_locked())
            .collect();
        if givers.is_empty() {
            return false;
        }
        let fixed: f64 = (0..n).filter(|i| *i != idx && !givers.contains(i)).map(|i| sizes[i]).sum();
        let room = 1.0 - fixed - want;
        if room < MIN_SHARE * givers.len() as f64 {
            return false;
        }
        let had: f64 = givers.iter().map(|i| sizes[*i]).sum();
        for i in &givers {
            sizes[*i] = if had > 0.0 { sizes[*i] / had * room } else { room / givers.len() as f64 };
        }
        sizes[idx] = want;
        true
    }

    /// Two panes decided by the same row or column split what they have.
    fn share_axis(&mut self, id: &str, other: &str, axis: &str) -> bool {
        let (Some(p), Some(q)) = (self.path_of(id), self.path_of(other)) else {
            return false;
        };
        let (Some((pa, i)), Some((qa, j))) = (self.axis_parent(&p, axis), self.axis_parent(&q, axis)) else {
            return false;
        };
        if pa != qa || i == j {
            return i == j;
        }
        if let Some(SplitNode::Split { sizes, .. }) = self.node_mut(&pa) {
            let each = (sizes[i] + sizes[j]) / 2.0;
            sizes[i] = each;
            sizes[j] = each;
            return true;
        }
        false
    }

    /// The given panes get the same size. In one row or column they share
    /// what they have together; otherwise the others match the first one.
    pub fn same_size(&mut self, ids: &[String]) -> bool {
        let paths: Vec<Vec<usize>> = ids.iter().filter_map(|id| self.path_of(id)).collect();
        if paths.len() < 2 || paths.len() != ids.len() || paths.iter().any(|p| p.is_empty()) {
            return false;
        }
        let parent = &paths[0][..paths[0].len() - 1];
        if paths.iter().all(|p| &p[..p.len() - 1] == parent) {
            if let Some(SplitNode::Split { sizes, .. }) = self.node_mut(parent) {
                let idx: Vec<usize> = paths.iter().map(|p| p[p.len() - 1]).collect();
                let each = idx.iter().map(|i| sizes[*i]).sum::<f64>() / idx.len() as f64;
                for i in idx {
                    sizes[i] = each;
                }
                return true;
            }
            return false;
        }
        // Across rows: hold the chosen panes still while each one is matched.
        let was: Vec<bool> = ids.iter().map(|id| self.locked(id)).collect();
        for id in ids {
            self.set_locked(id, true);
        }
        let mut ok = true;
        for id in &ids[1..] {
            ok &= self.match_size(id, &ids[0]);
        }
        for (id, w) in ids.iter().zip(was) {
            self.set_locked(id, w);
        }
        ok
    }

    fn path_of(&self, id: &str) -> Option<Vec<usize>> {
        match self {
            SplitNode::Leaf { tab_id, .. } => (tab_id == id && !id.is_empty()).then(Vec::new),
            SplitNode::Split { children, .. } => children.iter().enumerate().find_map(|(i, c)| {
                c.path_of(id).map(|mut p| {
                    p.insert(0, i);
                    p
                })
            }),
        }
    }

    pub fn locked(&self, id: &str) -> bool {
        self.path_of(id).and_then(|p| self.node(&p)).map(|n| n.is_locked()).unwrap_or(false)
    }

    pub fn set_locked(&mut self, id: &str, on: bool) {
        if let Some(p) = self.path_of(id) {
            if let Some(SplitNode::Leaf { locked, .. }) = self.node_mut(&p) {
                *locked = on;
            }
        }
    }

    /// Width and height of the part at `steps`, as shares of the whole view.
    fn extent(&self, steps: &[usize]) -> (f64, f64) {
        let (mut w, mut h) = (1.0, 1.0);
        let mut node = self;
        for i in steps {
            if let SplitNode::Split { dir, children, sizes, .. } = node {
                let s = sizes.get(*i).copied().unwrap_or(1.0);
                if dir == "h" {
                    w *= s;
                } else {
                    h *= s;
                }
                match children.get(*i) {
                    Some(c) => node = c,
                    None => break,
                }
            }
        }
        (w, h)
    }

    /// Give the pane of `id` the same size as the pane of `other`, measured
    /// along the row or column `id` sits in. The unlocked neighbours of
    /// `id` make room. False when it is not possible.
    pub fn match_size(&mut self, id: &str, other: &str) -> bool {
        let (Some(p), Some(q)) = (self.path_of(id), self.path_of(other)) else {
            return false;
        };
        let Some((&idx, parent)) = p.split_last() else {
            return false;
        };
        let (pw, ph) = self.extent(parent);
        let (ow, oh) = self.extent(&q);
        let Some(SplitNode::Split { dir, children, sizes, .. }) = self.node_mut(parent) else {
            return false;
        };
        let n = children.len();
        let want = if dir == "h" { ow / pw } else { oh / ph };
        let want = want.clamp(MIN_SHARE, 1.0 - MIN_SHARE * (n as f64 - 1.0));
        // Who gives or takes the difference: unlocked neighbours, else all.
        let mut givers: Vec<usize> = (0..n).filter(|i| *i != idx && !children[*i].is_locked()).collect();
        if givers.is_empty() {
            givers = (0..n).filter(|i| *i != idx).collect();
        }
        let fixed: f64 = (0..n).filter(|i| *i != idx && !givers.contains(i)).map(|i| sizes[i]).sum();
        let room = 1.0 - fixed - want;
        if room < MIN_SHARE * givers.len() as f64 {
            return false;
        }
        let had: f64 = givers.iter().map(|i| sizes[*i]).sum();
        for i in &givers {
            sizes[*i] = if had > 0.0 { sizes[*i] / had * room } else { room / givers.len() as f64 };
        }
        sizes[idx] = want;
        true
    }

    /// A ready-made arrangement of the given tabs.
    pub fn preset(layout: &str, ids: &[String]) -> Option<SplitNode> {
        let l = |i: usize| SplitNode::leaf(&ids[i]);
        match (layout, ids.len()) {
            (_, 0) | (_, 1) => None,
            ("rows2", _) => Some(Self::split("v", vec![l(0), l(1)])),
            ("main-side", n) if n >= 3 => Some(Self::split("h", vec![l(0), Self::split("v", vec![l(1), l(2)])])),
            ("grid4", n) if n >= 4 => Some(Self::split("v", vec![Self::split("h", vec![l(0), l(1)]), Self::split("h", vec![l(2), l(3)])])),
            ("grid4", 3) => Some(Self::split("h", vec![l(0), Self::split("v", vec![l(1), l(2)])])),
            _ => Some(Self::split("h", vec![l(0), l(1)])),
        }
    }
}

fn half() -> f64 {
    0.5
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosedTab {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub favicon: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub bookmark_id: Option<String>,
    pub closed_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub tabs: Vec<Tab>,
    pub groups: Vec<TabGroup>,
    #[serde(default)]
    pub active_tab_id: Option<String>,
    #[serde(default)]
    pub active_workflow_group_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStateView {
    pub tabs: Vec<Tab>,
    pub groups: Vec<TabGroup>,
    pub active_tab_id: Option<String>,
    pub active_workflow_group_id: Option<String>,
    pub closed_count: usize,
    pub recent_closed: Vec<ClosedTab>,
    pub sidebar_open: bool,
    pub sidebar_panel: String,
    pub tp_panel_open: bool,
    pub fullscreen: bool,
    pub mode: String,
    pub home_connected: bool,
    pub home_username: String,
    pub tabpaladin_connected: bool,
    /// The edition for everyone: the UI leaves out Home and server options.
    pub public_edition: bool,
    pub sleeping_count: usize,
    pub awake_count: usize,
    pub total_blocked_ads: u64,
    pub total_blocked_popups: u64,
}

pub struct TabManager {
    pub tabs: Vec<Tab>,
    pub groups: Vec<TabGroup>,
    pub active_tab_id: Option<String>,
    pub active_workflow_group_id: Option<String>,
    pub last_normal_tab_id: Option<String>,
    pub last_non_tp_tab_id: Option<String>,
    pub closed_tabs: Vec<ClosedTab>,
    pub sidebar_open: bool,
    pub sidebar_panel: String,
    pub tp_panel_open: bool,
    pub fullscreen: bool,
    pub next_numeric_id: u32,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn internal_newtab_url() -> String {
    if cfg!(target_os = "windows") {
        "http://tauri.localhost/newtab.html".to_string()
    } else {
        "tauri://localhost/newtab.html".to_string()
    }
}

pub fn internal_mpv_player_url(tab_id: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("http://tauri.localhost/mpv-player.html?tabId={tab_id}")
    } else {
        format!("tauri://localhost/mpv-player.html?tabId={tab_id}")
    }
}

pub fn webview_label(tab_id: &str) -> String {
    format!("tab_{tab_id}")
}

impl TabManager {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            groups: Vec::new(),
            active_tab_id: None,
            active_workflow_group_id: None,
            last_normal_tab_id: None,
            last_non_tp_tab_id: None,
            closed_tabs: Vec::new(),
            sidebar_open: false,
            sidebar_panel: "bitwarden".to_string(),
            tp_panel_open: false,
            fullscreen: false,
            next_numeric_id: 100,
        }
    }

    pub fn load_session(path: &Path) -> Option<SessionSnapshot> {
        let raw = fs::read_to_string(path).ok()?;
        let mut snap = serde_json::from_str::<SessionSnapshot>(&raw).ok()?;
        for tab in &mut snap.tabs {
            tab.sleeping = true;
            tab.loading = false;
            tab.audible = false;
            tab.mpv_active = false;
            tab.auto_paused = false;
            tab.recent_blocked_popups.clear();
        }
        if snap.tabs.is_empty() {
            return None;
        }
        Some(snap)
    }

    pub fn save_session(&self, path: &Path) -> Result<(), String> {
        let tabs: Vec<Tab> = self
            .tabs
            .iter()
            .filter(|t| t.mpv_launch.is_none())
            .cloned()
            .map(|mut t| {
                t.sleeping = true;
                t.loading = false;
                t.audible = false;
                t.mpv_active = false;
                t.auto_paused = false;
                t.recent_blocked_popups.clear();
                t
            })
            .collect();
        let snap = SessionSnapshot {
            tabs,
            groups: self.groups.clone(),
            active_tab_id: self.active_tab_id.clone(),
            active_workflow_group_id: self.active_workflow_group_id.clone(),
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let json = serde_json::to_string_pretty(&snap)
            .map_err(|e| format!("Failed to serialize session: {e}"))?;
        fs::write(path, json).map_err(|e| format!("Failed to save session: {e}"))
    }

    pub fn restore_from_snapshot(&mut self, snap: SessionSnapshot) {
        self.tabs = snap.tabs;
        self.groups = snap.groups;
        let mut max_num = 99u32;
        for t in &self.tabs {
            if t.numeric_id > max_num {
                max_num = t.numeric_id;
            }
        }
        for t in &mut self.tabs {
            if t.numeric_id == 0 {
                max_num += 1;
                t.numeric_id = max_num;
            }
        }
        self.next_numeric_id = max_num + 1;
        self.active_tab_id = snap
            .active_tab_id
            .filter(|id| self.tabs.iter().any(|t| &t.id == id))
            .or_else(|| self.tabs.first().map(|t| t.id.clone()));
        self.active_workflow_group_id = snap
            .active_workflow_group_id
            .filter(|gid| self.groups.iter().any(|g| &g.id == gid) && self.tabs.iter().any(|t| t.group_id.as_deref() == Some(gid.as_str())));
        self.last_normal_tab_id = self
            .tabs
            .iter()
            .find(|t| t.group_id.is_none())
            .map(|t| t.id.clone());
    }

    pub fn new_tab_record(
        &mut self,
        url: String,
        title: Option<String>,
        group_id: Option<String>,
        workflow_id: Option<String>,
        bookmark_id: Option<String>,
        lazy: bool,
    ) -> Tab {
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let numeric_id = self.next_numeric_id.max(100);
        self.next_numeric_id = numeric_id + 1;
        let fallback_title = title.clone().unwrap_or_else(|| {
            url::Url::parse(&url)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.to_string()))
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| "New Tab".to_string())
        });
        Tab {
            id,
            numeric_id,
            title: fallback_title,
            url,
            favicon: None,
            group_id,
            workflow_id,
            bookmark_id,
            sleeping: lazy,
            pinned: false,
            audible: false,
            mpv_active: false,
            loading: !lazy,
            last_active_ms: now_ms(),
            blocked_ads: 0,
            blocked_popups: 0,
            recent_blocked_popups: Vec::new(),
            custom_title: title,
            mpv_launch: None,
            pending_workflow_sync: false,
            auto_paused: false,
            mobile: false,
        }
    }

    pub fn create_group_record(
        &mut self,
        title: String,
        color: Option<String>,
        workflow_id: Option<String>,
        workflow_root_id: Option<String>,
    ) -> TabGroup {
        let id = uuid::Uuid::new_v4().simple().to_string()[..10].to_string();
        let chosen_color = color.unwrap_or_else(|| {
            let idx = self.groups.len() % GROUP_COLORS.len();
            GROUP_COLORS[idx].to_string()
        });
        let g = TabGroup {
            id,
            title,
            color: chosen_color,
            collapsed: false,
            workflow_id,
            workflow_root_id,
            dirty: false,
            layout: None,
            split_x: 0.5,
            split_y: 0.5,
            view: None,
        };
        self.groups.push(g.clone());
        g
    }

    pub fn find_tab(&self, tab_id: &str) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == tab_id)
    }

    pub fn find_tab_mut(&mut self, tab_id: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == tab_id)
    }

    pub fn can_auto_unload(&self, tab: &Tab) -> bool {
        if self.active_tab_id.as_deref() == Some(tab.id.as_str()) {
            return false;
        }
        !tab.sleeping && !tab.pinned && !tab.audible && !tab.mpv_active
    }

    pub fn idle_unload_candidates(&self, cutoff_ms: i64, active_download_tabs: &[String]) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| self.can_auto_unload(t))
            .filter(|t| !active_download_tabs.iter().any(|id| id == &t.id))
            .filter(|t| t.last_active_ms < cutoff_ms)
            .map(|t| t.id.clone())
            .collect()
    }

    pub fn open_lazy_workflow(
        &mut self,
        title: String,
        workflow_id: String,
        workflow_root_id: Option<String>,
        items: Vec<(String, String, String)>, // (bookmark_id, title, url)
    ) -> (TabGroup, Vec<Tab>) {
        // Create workflow group collapsed into a single pill by default.
        let mut group = self.create_group_record(
            title,
            None,
            Some(workflow_id.clone()),
            workflow_root_id,
        );
        group.collapsed = true;
        if let Some(stored) = self.groups.iter_mut().find(|g| g.id == group.id) {
            stored.collapsed = true;
        }
        let mut created = Vec::with_capacity(items.len());
        for (bookmark_id, item_title, url) in items {
            let tab = self.new_tab_record(
                url,
                Some(item_title),
                Some(group.id.clone()),
                Some(workflow_id.clone()),
                Some(bookmark_id),
                true,
            );
            created.push(tab.clone());
            self.tabs.push(tab);
        }
        (group, created)
    }

    pub fn snapshot_view(
        &self,
        mode: &str,
        home_connected: bool,
        home_username: String,
        tabpaladin_connected: bool,
        total_blocked_ads: u64,
        total_blocked_popups: u64,
    ) -> BrowserStateView {
        let sleeping_count = self.tabs.iter().filter(|t| t.sleeping).count();
        let awake_count = self.tabs.len().saturating_sub(sleeping_count);
        let recent_closed = self.closed_tabs.iter().rev().take(12).cloned().collect();
        let sidebar_panel = if (self.sidebar_panel == "apps" && !home_connected)
            || (self.sidebar_panel == "tabpaladin" && !tabpaladin_connected)
        {
            "bitwarden".to_string()
        } else {
            self.sidebar_panel.clone()
        };
        BrowserStateView {
            tabs: self.tabs.clone(),
            groups: self.groups.clone(),
            active_tab_id: self.active_tab_id.clone(),
            active_workflow_group_id: self.active_workflow_group_id.clone(),
            closed_count: self.closed_tabs.len(),
            recent_closed,
            sidebar_open: self.sidebar_open,
            sidebar_panel,
            tp_panel_open: self.tp_panel_open,
            fullscreen: self.fullscreen,
            mode: mode.to_string(),
            home_connected,
            home_username,
            tabpaladin_connected,
            public_edition: crate::config::PUBLIC,
            sleeping_count,
            awake_count,
            total_blocked_ads,
            total_blocked_popups,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_opens_all_tabs_sleeping_in_group() {
        let mut mgr = TabManager::new();
        let items = vec![
            ("b1".into(), "One".into(), "https://example.com/1".into()),
            ("b2".into(), "Two".into(), "https://example.com/2".into()),
            ("b3".into(), "Three".into(), "https://example.com/3".into()),
        ];
        let (group, created) =
            mgr.open_lazy_workflow("Research".into(), "wf_1".into(), Some("root_1".into()), items);
        assert_eq!(created.len(), 3);
        assert_eq!(mgr.tabs.len(), 3);
        assert!(mgr.tabs.iter().all(|t| t.sleeping));
        assert!(mgr.tabs.iter().all(|t| t.group_id.as_deref() == Some(group.id.as_str())));
        assert_eq!(group.workflow_id.as_deref(), Some("wf_1"));
    }

    #[test]
    fn idle_unload_protects_active_pinned_audible_and_mpv() {
        let mut mgr = TabManager::new();
        let old = now_ms() - 3_600_000;
        let mut t1 = mgr.new_tab_record("https://a.com".into(), None, None, None, None, false);
        t1.last_active_ms = old;
        let mut t2 = mgr.new_tab_record("https://b.com".into(), None, None, None, None, false);
        t2.last_active_ms = old;
        t2.pinned = true;
        let mut t3 = mgr.new_tab_record("https://c.com".into(), None, None, None, None, false);
        t3.last_active_ms = old;
        t3.audible = true;
        let mut t4 = mgr.new_tab_record("https://d.com".into(), None, None, None, None, false);
        t4.last_active_ms = old;
        t4.mpv_active = true;
        let mut t5 = mgr.new_tab_record("https://e.com".into(), None, None, None, None, false);
        t5.last_active_ms = old;
        let t5_id = t5.id.clone();

        mgr.active_tab_id = Some(t1.id.clone());
        mgr.tabs = vec![t1, t2, t3, t4, t5];

        let candidates = mgr.idle_unload_candidates(now_ms() - 600_000, &[]);
        assert_eq!(candidates, vec![t5_id]);
    }

    #[test]
    fn workflow_opens_collapsed_by_default() {
        let mut mgr = TabManager::new();
        let items = vec![
            ("b1".into(), "One".into(), "https://example.com/1".into()),
            ("b2".into(), "Two".into(), "https://example.com/2".into()),
        ];
        let (group, created) =
            mgr.open_lazy_workflow("Shopping".into(), "wf_shop".into(), None, items);
        assert!(group.collapsed);
        assert!(mgr.groups.iter().find(|g| g.id == group.id).unwrap().collapsed);
        assert_eq!(created.len(), 2);
        assert!(mgr.tabs.iter().all(|t| t.sleeping));
    }

    #[test]
    fn reorder_and_workflow_view_state() {
        let mut mgr = TabManager::new();
        let normal = mgr.new_tab_record("https://example.com".into(), None, None, None, None, false);
        mgr.tabs.push(normal.clone());
        let (group, _) = mgr.open_lazy_workflow(
            "Shop".into(),
            "wf_1".into(),
            None,
            vec![("b1".into(), "One".into(), "https://a.com".into())],
        );
        mgr.active_workflow_group_id = Some(group.id.clone());
        mgr.active_tab_id = Some(normal.id.clone());

        let snap = SessionSnapshot {
            tabs: mgr.tabs.clone(),
            groups: mgr.groups.clone(),
            active_tab_id: mgr.active_tab_id.clone(),
            active_workflow_group_id: mgr.active_workflow_group_id.clone(),
        };
        let mut restored = TabManager::new();
        restored.restore_from_snapshot(snap);
        assert_eq!(restored.active_workflow_group_id.as_deref(), Some(group.id.as_str()));

        // Missing group clears active_workflow_group_id cleanly
        let bad_snap = SessionSnapshot {
            tabs: vec![normal],
            groups: vec![],
            active_tab_id: None,
            active_workflow_group_id: Some("missing_grp".into()),
        };
        let mut restored_missing = TabManager::new();
        restored_missing.restore_from_snapshot(bad_snap);
        assert_eq!(restored_missing.active_workflow_group_id, None);
    }
}

#[cfg(test)]
mod split_tests {
    use super::SplitNode;

    fn widths(v: &SplitNode, w: u32) -> Vec<u32> {
        let mut r = Vec::new();
        v.rects(0, 0, w, 800, 0, &mut r);
        r.iter().map(|x| x.1 .2).collect()
    }

    #[test]
    fn rows_of_panes() {
        // a | b | c | d as one row of four
        let mut v = SplitNode::leaf("a");
        assert!(v.insert_at("a", "b", "right"));
        assert!(v.insert_at("b", "c", "right"));
        assert!(v.insert_at("c", "d", "right"));
        assert_eq!(v.leaf_ids(), vec!["a", "b", "c", "d"]);
        let mut ds = Vec::new();
        v.dividers(0, 0, 4000, 800, 0, "", &mut ds);
        assert_eq!(ds.iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), vec![":0", ":1", ":2"]);
        v.equalize_all();
        assert_eq!(widths(&v, 4000), vec![1000, 1000, 1000, 1000]);
        // dragging the middle border only changes b and c
        v.set_ratio(":1", 0.35);
        assert_eq!(widths(&v, 4000), vec![1000, 400, 1600, 1000]);
        // "these two equal" on that border: b and c only
        v.equalize_pair(":1");
        assert_eq!(widths(&v, 4000), vec![1000, 1000, 1000, 1000]);
        // a locked pane keeps its size when the row is equalised
        v.set_ratio(":0", 0.1);
        v.set_locked("a", true);
        v.equalize_run(":2");
        assert_eq!(widths(&v, 4000), vec![400, 1200, 1200, 1200]);
        // d the same size as a; b and c make room
        assert!(v.match_size("d", "a"));
        assert_eq!(widths(&v, 4000), vec![400, 1600, 1600, 400]);
        v.swap(":0");
        assert_eq!(v.leaf_ids(), vec!["b", "a", "c", "d"]);
    }

    #[test]
    fn nesting_turning_and_removing() {
        let mut v = SplitNode::leaf("a");
        v.insert_at("a", "b", "right");
        v.insert_at("b", "c", "bottom");
        let mut ds = Vec::new();
        v.dividers(0, 0, 1000, 800, 6, "", &mut ds);
        assert_eq!(ds.iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), vec![":0", "1:0"]);
        // turning the inner column makes one row of three
        v.turn("1:0");
        assert_eq!(v.dir_at(":1").as_deref(), Some("h"));
        assert_eq!(v.cell_count(), 3);
        // turning one border of that row stacks only its two panes
        v.turn(":1");
        let mut ds = Vec::new();
        v.dividers(0, 0, 1000, 800, 6, "", &mut ds);
        assert_eq!(ds.iter().map(|d| format!("{}{}", d.0, d.1)).collect::<Vec<_>>(), vec![":0h", "1:0v"]);
        assert_eq!(widths(&v, 900), vec![450, 450, 450]);
        v.turn("1:0");
        assert_eq!(widths(&v, 900), vec![450, 225, 225]);
        assert!(v.swap_panes("a", "c"));
        assert_eq!(v.leaf_ids(), vec!["c", "b", "a"]);
        assert!(v.swap_panes("a", "c"));
        v.set_ratio(":0", 0.1);
        assert!(v.same_size(&["a".to_string(), "c".to_string()]));
        let w = widths(&v, 900);
        v.set_ratio(":0", 0.1);
        assert!(v.same_size_as(&["a".to_string(), "c".to_string()], "a", "h"));
        assert_eq!(widths(&v, 900), vec![90, 720, 90]);
        assert!((w[0] as i32 - w[2] as i32).abs() <= 1);
        let v = v.without("b").unwrap();
        assert_eq!(v.leaf_ids(), vec!["a", "c"]);
        assert_eq!(v.without("a").unwrap().leaf_ids(), vec!["c"]);
    }

    #[test]
    fn layout_travels_with_other_ids() {
        let mut v = SplitNode::leaf("t1");
        v.insert_at("t1", "t2", "right");
        v.insert_at("t2", "t3", "bottom");
        v.stack_onto("t1", "t4");
        v.set_locked("t4", true);
        v.set_ratio(":0", 0.3);
        // to bookmark ids; t3 has none (not a web page)
        let saved = v
            .map_ids(&|id| if id == "t3" { None } else { Some(id.replace('t', "b")) })
            .unwrap();
        assert_eq!(saved.all_ids(), vec!["b4", "b1", "b2"]);
        let json = serde_json::to_string(&saved).unwrap();
        // and back to new tab ids
        let back: SplitNode = serde_json::from_str(&json).unwrap();
        let opened = back.tidy().map_ids(&|id| Some(id.replace('b', "n"))).unwrap();
        assert_eq!(opened.leaf_ids(), vec!["n4", "n2"]);
        assert!(opened.locked("n4"));
        assert_eq!(widths(&opened, 1000), vec![300, 700]);
    }

    #[test]
    fn width_and_height_apart() {
        // a | (b above c) | d
        let mut v = SplitNode::leaf("a");
        v.insert_at("a", "b", "right");
        v.insert_at("b", "d", "right");
        v.insert_at("b", "c", "bottom");
        v.equalize_all();
        v.set_ratio("1:0", 0.25); // b is a quarter of the column
        let ids = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // a pane of a two-part column picked with its neighbour: they share
        assert!(v.same_size_as(&ids(&["b", "c"]), "b", "v"));
        let mut r = Vec::new();
        v.rects(0, 0, 900, 800, 0, &mut r);
        assert_eq!(r[1].1 .3, r[2].1 .3);
        // width of b (the middle column) follows a; d makes room
        v.set_ratio(":0", 0.2);
        assert!(v.same_size_as(&ids(&["b", "a"]), "a", "h"));
        let mut r = Vec::new();
        v.rects(0, 0, 900, 800, 0, &mut r);
        assert_eq!(r[0].1 .2, 180);
        assert_eq!(r[1].1 .2, 180);
        assert_eq!(r[3].1 .2, 540);
        // a has no column above it: its height cannot be set
        assert!(!v.match_axis("a", "b", "v"));
    }

    #[test]
    fn old_views_and_saved_layouts() {
        let old: SplitNode = serde_json::from_str(
            r#"{"kind":"split","dir":"h","ratio":0.25,"a":{"kind":"leaf","tabId":"x"},
                "b":{"kind":"split","dir":"h","ratio":0.5,"a":{"kind":"leaf","tabId":"y"},"b":{"kind":"leaf","tabId":"z"}}}"#,
        )
        .unwrap();
        let v = old.tidy();
        assert_eq!(v.leaf_ids(), vec!["x", "y", "z"]);
        assert_eq!(widths(&v, 4000), vec![1000, 1500, 1500]);
        let mut blank = v.blank();
        assert_eq!(blank.leaf_ids().len(), 0);
        assert_eq!(blank.cell_count(), 3);
        assert!(blank.fill_slot(1, "q"));
        assert!(blank.fill_slot(0, "p"));
        assert_eq!(blank.leaf_ids(), vec!["p", "q"]);
        // a pane can hold a stack of tabs
        assert!(blank.stack_onto("p", "p2"));
        assert_eq!(blank.leaf_ids(), vec!["p2", "q"]);
        assert_eq!(blank.pane_tabs("p"), vec!["p2", "p"]);
        assert!(blank.bring_forward("p"));
        assert_eq!(blank.all_ids(), vec!["p", "p2", "q"]);
        let mut blank = blank.without("p").unwrap();
        assert_eq!(blank.leaf_ids(), vec!["p2", "q"]);
        assert!(blank.stack_onto("p2", "p"));
        blank.clear_stack("p");
        assert_eq!(blank.all_ids(), vec!["p", "q"]);
        let json = serde_json::to_value(&blank).unwrap();
        assert_eq!(json["children"][0]["tabId"], "p");
        assert!(json.get("ratio").is_none());
    }
}
