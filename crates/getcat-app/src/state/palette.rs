//! ⌘K 命令面板的数据：候选项（命令、已保存请求、文件夹、环境、历史）与按查询排序。
//!
//! 打分用 `getcat_core::fuzzy`；排序只在这里，渲染与键盘在 `ui::command_palette`。

use getcat_core::fuzzy;
use getcat_core::model::{RequestBadge, Ulid};
use gpui_kit::SharedString;

use crate::i18n::tr;

/// 结果上限：再多也看不过来，渲染也没必要。
pub const MAX_RESULTS: usize = 50;
/// 空查询时展示的最近历史条数。
const RECENT_HISTORY: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    NewTab,
    Save,
    Send,
    Settings,
    ToggleTheme,
    ToggleSidebar,
    ImportCurl,
    ImportCollection,
    Variables,
    Cookies,
    GlobalHeaders,
    CodeGen,
    McpServer,
    OpenHistory,
    ClearHistory,
}

impl PaletteCommand {
    pub const ALL: [PaletteCommand; 15] = [
        PaletteCommand::NewTab,
        PaletteCommand::Save,
        PaletteCommand::Send,
        PaletteCommand::Settings,
        PaletteCommand::ToggleTheme,
        PaletteCommand::ToggleSidebar,
        PaletteCommand::ImportCurl,
        PaletteCommand::ImportCollection,
        PaletteCommand::Variables,
        PaletteCommand::Cookies,
        PaletteCommand::GlobalHeaders,
        PaletteCommand::CodeGen,
        PaletteCommand::McpServer,
        PaletteCommand::OpenHistory,
        PaletteCommand::ClearHistory,
    ];

    pub fn title(self) -> SharedString {
        match self {
            PaletteCommand::NewTab => tr!("palette.cmd.new_tab"),
            PaletteCommand::Save => tr!("palette.cmd.save"),
            PaletteCommand::Send => tr!("palette.cmd.send"),
            PaletteCommand::Settings => tr!("palette.cmd.settings"),
            PaletteCommand::ToggleTheme => tr!("palette.cmd.toggle_theme"),
            PaletteCommand::ToggleSidebar => tr!("palette.cmd.toggle_sidebar"),
            PaletteCommand::ImportCurl => tr!("palette.cmd.import_curl"),
            PaletteCommand::ImportCollection => tr!("palette.cmd.import_collection"),
            PaletteCommand::Variables => tr!("palette.cmd.variables"),
            PaletteCommand::Cookies => tr!("palette.cmd.cookies"),
            PaletteCommand::GlobalHeaders => tr!("palette.cmd.global_headers"),
            PaletteCommand::CodeGen => tr!("palette.cmd.code_gen"),
            PaletteCommand::McpServer => tr!("palette.cmd.mcp_server"),
            PaletteCommand::OpenHistory => tr!("palette.cmd.open_history"),
            PaletteCommand::ClearHistory => tr!("palette.cmd.clear_history"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteItem {
    Command(PaletteCommand),
    Saved(Ulid),
    Folder(Ulid),
    /// None = 不使用环境。
    Environment(Option<Ulid>),
    History(Ulid),
    /// Built-in template id (from `crate::templates`).
    Template(&'static str),
}

/// 分组，也是同分时的排序先后。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PaletteGroup {
    Commands,
    Saved,
    Folders,
    Environments,
    History,
    Templates,
}

impl PaletteGroup {
    pub fn title(self) -> SharedString {
        match self {
            PaletteGroup::Commands => tr!("palette.group.commands"),
            PaletteGroup::Saved => tr!("palette.group.saved"),
            PaletteGroup::Folders => tr!("palette.group.folders"),
            PaletteGroup::Environments => tr!("palette.group.environments"),
            PaletteGroup::History => tr!("palette.group.history"),
            PaletteGroup::Templates => tr!("palette.group.templates"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub item: PaletteItem,
    pub group: PaletteGroup,
    pub title: SharedString,
    /// 副标题（已保存请求的文件夹路径、历史的状态码等）；也参与匹配，但分数打折。
    pub subtitle: Option<SharedString>,
    /// Request badge (saved request and history rows).
    pub badge: Option<RequestBadge>,
}

#[derive(Debug, Clone)]
pub struct PaletteEntry {
    pub candidate: Candidate,
    /// 标题里命中的字符下标（高亮用）；命中在副标题时为空。
    pub positions: Vec<usize>,
}

/// 按查询排序。空查询：全部命令 + 最近几条历史（候选里历史本来就是最新在前）。
pub fn rank(candidates: &[Candidate], query: &str) -> Vec<PaletteEntry> {
    if query.trim().is_empty() {
        let commands = candidates
            .iter()
            .filter(|c| c.group == PaletteGroup::Commands);
        let recent = candidates
            .iter()
            .filter(|c| c.group == PaletteGroup::History)
            .take(RECENT_HISTORY);
        return commands
            .chain(recent)
            .take(MAX_RESULTS)
            .map(|c| PaletteEntry {
                candidate: c.clone(),
                positions: Vec::new(),
            })
            .collect();
    }
    let mut scored: Vec<(u32, usize, PaletteEntry)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(ix, c)| {
            let title = fuzzy::score(query, &c.title);
            let sub = c
                .subtitle
                .as_ref()
                .and_then(|s| fuzzy::score(query, s))
                // 只在副标题里命中的排在标题命中之后
                .map(|m| m.score / 2);
            match (title, sub) {
                (Some(m), sub) if sub.is_none_or(|s| m.score >= s) => Some((
                    m.score,
                    ix,
                    PaletteEntry {
                        candidate: c.clone(),
                        positions: m.positions,
                    },
                )),
                (_, Some(s)) => Some((
                    s,
                    ix,
                    PaletteEntry {
                        candidate: c.clone(),
                        positions: Vec::new(),
                    },
                )),
                _ => None,
            }
        })
        .collect();
    // 分高在前；同分按分组、再按原顺序（历史最新在前、命令按固定顺序）
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.2.candidate.group.cmp(&b.2.candidate.group))
            .then(a.1.cmp(&b.1))
    });
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, _, e)| e)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(item: PaletteItem, group: PaletteGroup, title: &str, sub: Option<&str>) -> Candidate {
        Candidate {
            item,
            group,
            title: title.to_string().into(),
            subtitle: sub.map(|s| s.to_string().into()),
            badge: None,
        }
    }

    #[test]
    fn empty_query_shows_commands_and_recent_history() {
        let mut list = vec![cand(
            PaletteItem::Command(PaletteCommand::NewTab),
            PaletteGroup::Commands,
            "New tab",
            None,
        )];
        list.push(cand(
            PaletteItem::Saved(Ulid::generate()),
            PaletteGroup::Saved,
            "x",
            None,
        ));
        for i in 0..20 {
            list.push(cand(
                PaletteItem::History(Ulid::generate()),
                PaletteGroup::History,
                &format!("h{i}"),
                None,
            ));
        }
        let out = rank(&list, "  ");
        assert_eq!(out.len(), 1 + RECENT_HISTORY);
        assert_eq!(out[0].candidate.group, PaletteGroup::Commands);
        assert_eq!(out[1].candidate.title.as_ref(), "h0");
    }

    #[test]
    fn subtitle_matches_rank_below_title_matches() {
        let a = Ulid::generate();
        let b = Ulid::generate();
        let list = vec![
            cand(
                PaletteItem::Saved(a),
                PaletteGroup::Saved,
                "Get token",
                Some("Orders"),
            ),
            cand(
                PaletteItem::Saved(b),
                PaletteGroup::Saved,
                "Create order",
                Some("Orders"),
            ),
        ];
        let out = rank(&list, "order");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].candidate.item, PaletteItem::Saved(b));
        assert!(out[1].positions.is_empty(), "副标题命中不高亮标题");
        assert!(rank(&list, "zzz").is_empty());
    }
}
