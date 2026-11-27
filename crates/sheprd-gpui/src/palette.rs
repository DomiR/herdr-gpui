// i18n: migrated
use crate::{
    OwnedNavigationTarget, Result, SheprdWindow,
    controls::{COMMANDS, Command},
    i18n::fl,
    keymap::Reach,
    menu::Page,
    search_input::{Changed, SearchInput},
};
use gpui::{prelude::*, *};
use serde_json::{Value, json};
use sheprd_client::{
    protocol::{ClientShellCommandAction, ClientShellSnapshot},
    scrollback::SelectionReadParams,
};
use std::sync::Arc;

mod activate;
mod agent_filter;
mod canonical;
mod doc;
mod error;
mod frecency;
pub(crate) use frecency::{Frecency, now as unix_now};
mod go_to;
#[cfg(test)]
mod interaction_tests;
mod keys;
mod last_seen;
pub(crate) use canonical::canonicalize;
pub(crate) use error::Error;
pub(crate) use last_seen::LastSeen;
mod preview;
mod project_create;
mod project_open;
mod projects;
pub(crate) use projects::launch_root;
mod render;
mod resume;
pub(crate) use resume::Resume;
mod search;
mod sections;
mod settings;
pub use settings::{PaletteConfig, ProjectConfig};

use agent_filter::AgentFilter;
use doc::DocAction;
use go_to::{destination_exists, go_to_entries, kept_go_to_entries, note_entries};
use sections::{Scan, Section};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    All,
    Navigation,
    Commands,
    Document,
    Projects,
    /// Checkouts the user keeps a note on.
    Notes,
}

impl Filter {
    const ALL: &[Self] = &[
        Self::All,
        Self::Navigation,
        Self::Commands,
        Self::Document,
        Self::Projects,
        Self::Notes,
    ];

    /// The English name its selectors use.
    fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Navigation => "navigation",
            Self::Commands => "commands",
            Self::Document => "document",
            Self::Projects => "projects",
            Self::Notes => "notes",
        }
    }

    fn label(self) -> String {
        match self {
            Self::All => fl!("palette-filter-all"),
            Self::Navigation => fl!("palette-filter-navigation"),
            Self::Commands => fl!("palette-filter-commands"),
            Self::Document => fl!("palette-filter-document"),
            Self::Projects => fl!("palette-filter-projects"),
            Self::Notes => fl!("palette-filter-notes"),
        }
    }

    /// What the query field offers to search while this filter is shown.
    fn placeholder(self) -> String {
        match self {
            Self::All => fl!("palette-placeholder"),
            Self::Navigation => fl!("palette-placeholder-navigation"),
            Self::Commands => fl!("palette-placeholder-commands"),
            Self::Document => fl!("palette-placeholder-document"),
            Self::Projects => fl!("palette-placeholder-projects"),
            Self::Notes => fl!("palette-placeholder-notes"),
        }
    }

    /// Projects are searched only in their own filter, which also lists the
    /// workspaces already open so a project there is found as its workspace.
    fn accepts(self, action: &Action) -> bool {
        let own = match action {
            Action::Native(_) | Action::Configured(..) | Action::Mod { .. } => Self::Commands,
            Action::Doc(_) => Self::Document,
            Action::Go {
                target: crate::NavigationTarget::Workspace(_),
                ..
            } if self == Self::Projects => return true,
                    Action::Go { .. } | Action::Core { .. } => Self::Navigation,
            Action::Project(_) | Action::NewProject(_) | Action::Section(_) => {
                return self == Self::Projects;
            }
            Action::Note { .. } => Self::Notes,
        };
        self == Self::All || self == own
    }
}

#[derive(Clone)]
enum Action {
    Native(Command),
    /// A Go To destination, qualified by the host and daemon boot it was listed from.
    Go {
        endpoint: String,
        boot: String,
        target: OwnedNavigationTarget,
    },
    Configured(String, ClientShellCommandAction),
    Project(projects::Project),
    /// A new project directory to create or clone, named by the query.
    NewProject(project_create::NewProject),
    /// A workspace whose checkout has a note, gone to as Go To goes to it.
    Note {
        endpoint: String,
        boot: String,
        workspace: String,
    },
    /// A Herdr 2 (herdr-core) tab, or one of its panes, shown with the
    /// keyboard.
    Core {
        tab: crate::browser::TabId,
        terminal: Option<sheprd_backend::TerminalId>,
    },
    /// A command a mod declares; choosing it sends the mod `command:<id>`.
    Mod {
        name: String,
        id: String,
    },
    Doc(DocAction),
    /// A heading of the Projects filter, never chosen.
    Section(Section),
}

#[derive(Clone)]
struct Entry {
    label: SharedString,
    detail: SharedString,
    badge: SharedString,
    action: Action,
    /// Index of the earlier row this one nests under, indented only while
    /// that row is visible so a search never leaves it hanging beneath nothing.
    parent: Option<usize>,
    /// The daemon-reported status of a Go To row's agent, if it has one.
    status: Option<sheprd_client::protocol::AgentStatus>,
    /// How choosing this row is remembered, for rows ranked by frecency.
    frecency: Option<frecency::Key>,
    /// Ranking points from how often and recently the row was chosen.
    boost: u32,
    fields: search::Fields,
}

impl Entry {
    fn new(
        label: String,
        detail: String,
        badge: impl Into<SharedString>,
        action: Action,
        parent: Option<usize>,
    ) -> Self {
        Self::with_keywords(label, detail, badge, action, parent, "")
    }

    /// `keywords` are searchable but never shown, such as an agent's kind.
    fn with_keywords(
        label: String,
        detail: String,
        badge: impl Into<SharedString>,
        action: Action,
        parent: Option<usize>,
        keywords: &str,
    ) -> Self {
        let badge = badge.into();
        let id = match &action {
            Action::Configured(id, _) => id.as_str(),
            _ => "",
        };
        // The detail leads the context so match indices map back onto it.
        let fields = search::Fields::new(&label, &format!("{detail} {badge} {id} {keywords}"));
        Self {
            label: label.into(),
            detail: detail.into(),
            badge,
            action,
            parent,
            status: None,
            frecency: None,
            boost: 0,
            fields,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Identity {
    Native(Command),
    Go(String, OwnedNavigationTarget),
    Configured(String),
    Project(std::path::PathBuf),
    NewProject(std::path::PathBuf),
    Note(String, String),
    Core(crate::browser::TabId, Option<sheprd_backend::TerminalId>),
    Mod(String, String),
    Doc(DocAction),
    Section(Section),
}

impl SheprdWindow {
    /// One row per command each running mod declares, named `mod: title`.
    fn mod_palette_entries(&self) -> Vec<Entry> {
        self.mods
            .entries()
            .filter_map(|(name, entry)| Some((name, entry.manifest.as_ref()?)))
            .flat_map(|(name, manifest)| {
                manifest.commands.iter().map(move |command| {
                    Entry::new(
                        format!("{name}: {}", command.title),
                        String::new(),
                        fl!("palette-badge-mod"),
                        Action::Mod {
                            name: name.to_owned(),
                            id: command.id.clone(),
                        },
                        None,
                    )
                })
            })
            .collect()
    }
}

impl Action {
    fn identity(&self) -> Identity {
        match self {
            Self::Native(command) => Identity::Native(*command),
            Self::Go {
                endpoint, target, ..
            } => Identity::Go(endpoint.clone(), target.clone()),
            Self::Configured(id, _) => Identity::Configured(id.clone()),
            Self::Project(project) => Identity::Project(project.path.clone()),
            Self::NewProject(project) => Identity::NewProject(project.path.clone()),
            Self::Note {
                endpoint,
                workspace,
                ..
            } => Identity::Note(endpoint.clone(), workspace.clone()),
            Self::Core { tab, terminal } => Identity::Core(*tab, terminal.clone()),
            Self::Mod { name, id } => Identity::Mod(name.clone(), id.clone()),
            Self::Doc(action) => Identity::Doc(*action),
            Self::Section(section) => Identity::Section(*section),
        }
    }
}

#[derive(Clone)]
struct Target {
    boot: String,
    workspace: Option<String>,
    tab: Option<String>,
    pane: Option<String>,
    /// The focused pane's highlight when the target was captured, which a
    /// plugin action receives as its selected text.
    selection: Option<SelectionReadParams>,
}

impl Target {
    fn capture(snapshot: &ClientShellSnapshot, selection: Option<SelectionReadParams>) -> Self {
        Self {
            boot: snapshot.boot_id.clone(),
            workspace: snapshot.focused_workspace_id.clone(),
            tab: snapshot.focused_tab_id.clone(),
            pane: snapshot.focused_pane_id.clone(),
            selection,
        }
    }

    fn validate_boot(&self, snapshot: &ClientShellSnapshot) -> Result<()> {
        if self.boot.is_empty() || self.boot != snapshot.boot_id {
            return Err(Error::SessionChanged.into());
        }
        Ok(())
    }

    fn workspace_exists(&self, snapshot: &ClientShellSnapshot, id: &str) -> Result<()> {
        self.validate_boot(snapshot)?;
        if !snapshot.workspaces.iter().any(|w| w.workspace_id == id) {
            return Err(Error::WorkspaceRemoved.into());
        }
        Ok(())
    }

    fn invocation(
        &self,
        snapshot: &ClientShellSnapshot,
        id: &str,
        action: ClientShellCommandAction,
    ) -> Result<Value> {
        self.validate_boot(snapshot)?;
        if action == ClientShellCommandAction::Unknown {
            return Err(crate::Error::UnsupportedCommand);
        }
        if !snapshot
            .commands
            .iter()
            .any(|c| c.command_id == id && c.action == action)
        {
            return Err(Error::CommandChanged.into());
        }
        if let Some(id) = &self.workspace {
            self.workspace_exists(snapshot, id)?;
        }
        if let Some(id) = &self.tab
            && !snapshot
                .tabs
                .iter()
                .any(|t| t.tab_id == *id && self.workspace.as_ref() == Some(&t.workspace_id))
        {
            return Err(Error::TabRemoved.into());
        }
        if let Some(id) = &self.pane
            && !snapshot.panes.iter().any(|p| {
                p.pane_id == *id
                    && self.workspace.as_ref() == Some(&p.workspace_id)
                    && self.tab.as_ref() == Some(&p.tab_id)
            })
        {
            return Err(Error::PaneRemoved.into());
        }
        let mut params = json!({"command_id": id});
        for (key, value) in [
            ("workspace_id", &self.workspace),
            ("tab_id", &self.tab),
            ("pane_id", &self.pane),
        ] {
            if let Some(value) = value {
                params[key] = json!(value);
            }
        }
        // Herdr reads the selection only for plugin actions, and only from
        // the pane the command targets.
        if action == ClientShellCommandAction::PluginAction
            && let Some(selection) = &self.selection
            && self.pane.as_ref() == Some(&selection.pane_id)
        {
            params["selection"] = serde_json::to_value(selection)?;
        }
        Ok(params)
    }
}

/// Whether ranking may keep the previously shown selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    First,
    Keep,
}

pub(super) struct Palette {
    pub search: Entity<SearchInput>,
    /// The entries `filtered` indexes. A ranking still running on the
    /// background executor keeps these on screen until it replaces both.
    entries: Arc<[Entry]>,
    filtered: Vec<search::Hit>,
    /// The newest entries, ranked by the next query.
    pending: Arc<[Entry]>,
    /// `pending` without the row the current query would create, so that row can
    /// be rebuilt as the query changes instead of accumulating.
    base: Arc<[Entry]>,
    matcher: nucleo_matcher::Matcher,
    match_task: Option<Task<()>>,
    selected: usize,
    scroll: UniformListScrollHandle,
    target: Option<Target>,
    doc: Option<Entity<crate::doc_view::DocEditor>>,
    doc_entries: Vec<Entry>,
    pub(super) filter: Filter,
    /// Narrows Go To to agents in one status; other filters ignore it.
    agent_filter: AgentFilter,
    query: String,
    error: Option<String>,
    projects: projects::Collection,
    /// Projects are looked for only once their filter is first shown.
    scan: Scan,
    project_task: Option<Task<()>>,
    _scan: projects::Cancellation,
    sources: Vec<Source>,
    local_target: Option<LocalTarget>,
    project_operation: ProjectOperation,
    configuration: PaletteConfig,
    keymap: crate::keymap::Keymap,
    supports_clear: bool,
    supports_edit_scrollback: bool,
    /// What the Herdr 2 rows showed when the entries were prepared.
    core_rows: Vec<go_to::CoreRow>,
    /// The herdr-core pane that held the keyboard as the palette opened. It
    /// clears and edits its history itself, whatever Herdr 1 supports, and
    /// takes the keyboard back to run the command chosen.
    pub(crate) core_view: Option<Entity<crate::core_terminals::CoreTerminalView>>,
    /// The notes revision the entries were prepared from.
    notes_revision: Option<u64>,
    /// Paints Go To's preview at its own size, apart from the terminal's
    /// painter so neither reshapes the other's glyphs.
    preview_painter: std::rc::Rc<std::cell::RefCell<crate::terminal_painter::TerminalPainter>>,
    /// Frecency points taken when the palette opened.
    boosts: frecency::Boosts,
    /// The row a resumed palette selects again once a ranking lists it,
    /// until the user picks another row, filter, or query.
    restore: Option<Identity>,
    _subscription: Subscription,
}

/// Metadata snapshots, not surface updates, invalidate the prepared entries.
struct Source {
    endpoint: String,
    generation: u64,
    enabled: bool,
    snapshot: Option<Arc<ClientShellSnapshot>>,
}

#[derive(Clone)]
struct LocalTarget {
    generation: u64,
    boot: String,
}

#[derive(Default)]
enum ProjectOperation {
    #[default]
    Idle,
    Validating {
        _task: Task<()>,
    },
    Awaiting(String),
}

impl Palette {
    fn selected_identity(&self) -> Option<Identity> {
        self.filtered
            .get(self.selected)
            .map(|hit| self.entries[hit.index].action.identity())
    }

    fn selected_entry(&self) -> Option<&Entry> {
        self.filtered
            .get(self.selected)
            .map(|hit| &self.entries[hit.index])
    }

    /// Shows `filtered` rows of `entries`, selecting a resumed row once it is
    /// listed, else keeping the selected destination when asked and it is
    /// still listed.
    fn apply(&mut self, entries: Arc<[Entry]>, filtered: Vec<search::Hit>, selection: Selection) {
        let kept = match selection {
            Selection::Keep => self.selected_identity(),
            Selection::First => None,
        };
        self.entries = entries;
        self.filtered = filtered;
        let position = |identity: &Identity| {
            self.filtered
                .iter()
                .position(|hit| self.entries[hit.index].action.identity() == *identity)
        };
        let restored = self.restore.as_ref().and_then(position);
        if restored.is_some() {
            self.restore = None;
        }
        self.selected = restored
            .or_else(|| kept.as_ref().and_then(position))
            .unwrap_or_else(|| sections::first_row(&self.entries, &self.filtered));
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
    }

    fn busy(&self) -> bool {
        !matches!(self.project_operation, ProjectOperation::Idle)
    }
}

/// Ranks the `filter`'s rows. Projects are listed under their headings,
/// which are placed rather than ranked.
fn rank_rows(
    filter: Filter,
    status: AgentFilter,
    entries: &[Entry],
    candidates: Vec<usize>,
    query: &search::Query,
    matcher: &mut nucleo_matcher::Matcher,
) -> Vec<search::Hit> {
    if filter != Filter::Projects {
        return status.rank(entries, candidates, query, matcher);
    }
    let candidates = candidates
        .into_iter()
        .filter(|index| !matches!(entries[*index].action, Action::Section(_)))
        .collect();
    let hits = status.rank(entries, candidates, query, matcher);
    sections::sectioned(entries, hits, query.is_empty())
}

impl SheprdWindow {
    pub(crate) fn palette_default_filter(&self, window: &Window, cx: &App) -> Filter {
        if self.focused_doc(window, cx).is_some() {
            Filter::Document
        } else {
            Filter::All
        }
    }

    /// Ranks for `query`. A new query starts from the best row; the same
    /// query again, such as a resumed one echoed by its field, keeps the row.
    pub(super) fn filter_palette(&mut self, query: &str, cx: &mut Context<Self>) {
        let roots = self.config.palette.project_roots.clone();
        let mut selection = Selection::Keep;
        if let Some(palette) = &mut self.menu.palette {
            if palette.query != query {
                palette.restore = None;
                selection = Selection::First;
            }
            palette.query = query.to_owned();
            palette.rebuild_pending(&roots);
        }
        self.rank_palette(selection, cx);
    }

    pub(super) fn set_palette_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        if let Some(palette) = &mut self.menu.palette {
            palette.filter = filter;
            palette.restore = None;
            if filter == Filter::Projects && palette.scan == Scan::Waiting {
                palette.scan = Scan::Loading;
            }
            palette.search.update(cx, |input, cx| {
                input.set_placeholder(&filter.placeholder(), cx);
            });
        }
        self.rank_palette(Selection::First, cx);
        self.load_palette_projects(cx);
    }

    /// Ranks the newest entries against the query. Short lists are ranked
    /// inline; longer ones on the background executor, so typing never waits
    /// on them. A newer ranking drops an unfinished one with its task.
    fn rank_palette(&mut self, selection: Selection, cx: &mut Context<Self>) {
        let Some(palette) = &mut self.menu.palette else {
            return;
        };
        let entries = palette.pending.clone();
        let filter = palette.filter;
        let status = match filter {
            Filter::Navigation => palette.agent_filter,
            _ => AgentFilter::All,
        };
        let candidates: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| filter.accepts(&entry.action) && status.accepts(entry.status))
            .map(|(index, _)| index)
            .collect();
        let query = search::Query::parse(&palette.query);
        if candidates.len() <= search::INLINE_CANDIDATES {
            palette.match_task = None;
            let filtered = rank_rows(
                filter,
                status,
                &entries,
                candidates,
                &query,
                &mut palette.matcher,
            );
            palette.apply(entries, filtered, selection);
            cx.notify();
            return;
        }
        let ranking = cx.background_spawn({
            let entries = entries.clone();
            async move {
                rank_rows(
                    filter,
                    status,
                    &entries,
                    candidates,
                    &query,
                    &mut search::matcher(),
                )
            }
        });
        let token = palette.search.clone();
        palette.match_task = Some(cx.spawn(async move |this, cx| {
            let filtered = ranking.await;
            let _ = this.update(cx, |this, cx| {
                let Some(palette) = &mut this.menu.palette else {
                    return;
                };
                if palette.search != token || !Arc::ptr_eq(&palette.pending, &entries) {
                    return;
                }
                palette.match_task = None;
                palette.apply(entries, filtered, selection);
                cx.notify();
            });
        }));
    }

    pub(super) fn open_palette(
        &mut self,
        filter: Filter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Read before the menu takes the keyboard.
        let core_view = self.core_terminals.focused_view(window, cx);
        let doc = matches!(filter, Filter::All | Filter::Document)
            .then(|| self.focused_doc(window, cx))
            .flatten();
        let filter = if filter == Filter::Document && doc.is_none() {
            Filter::All
        } else {
            filter
        };
        if !self.open_menu(window, cx) {
            return;
        }
        self.menu.page = Some(Page::Palette);
        let search = cx.new(SearchInput::new);
        let subscription = cx.subscribe(&search, |this, search, _: &Changed, cx| {
            let query = search.read(cx).text().to_owned();
            this.filter_palette(&query, cx);
        });
        // Captured with the target, before the palette's own input could
        // change what is highlighted.
        let selection = self.plugin_selection();
        let target = self
            .live
            .snapshot
            .as_ref()
            .map(|snapshot| Target::capture(snapshot, selection));
        let doc_entries = doc
            .as_ref()
            .map(|editor| doc::doc_entries(editor, self.config.documents.theme, cx))
            .unwrap_or_default();
        let local_target = self
            .endpoints
            .iter()
            .position(|endpoint| endpoint.id == crate::endpoint::LOCAL)
            .and_then(|index| {
                let live = if index == self.selected_endpoint {
                    &self.live
                } else {
                    &self.endpoints[index].live
                };
                live.snapshot.as_ref().map(|snapshot| LocalTarget {
                    generation: self.endpoints[index].generation,
                    boot: snapshot.boot_id.clone(),
                })
            });
        search.update(cx, |input, cx| {
            input.set_placeholder(&filter.placeholder(), cx);
            input.set_frameless(cx);
            input.set_appearance(render::search_font(&self.config.ui), self.theme.clone(), cx);
            window.focus(&input.focus, cx);
        });
        let mut palette = Palette {
            search,
            entries: Arc::new([]),
            filtered: Vec::new(),
            pending: Arc::new([]),
            base: Arc::new([]),
            matcher: search::matcher(),
            match_task: None,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            target,
            doc,
            doc_entries,
            filter,
            agent_filter: AgentFilter::All,
            query: String::new(),
            error: None,
            projects: projects::Collection::default(),
            scan: Scan::initial(&self.config.palette, filter),
            project_task: None,
            _scan: projects::Cancellation::default(),
            sources: Vec::new(),
            local_target,
            project_operation: ProjectOperation::Idle,
            configuration: self.config.palette.clone(),
            keymap: self.keymap().clone(),
            supports_clear: self.live.supports_pane_clear,
            supports_edit_scrollback: self.live.supports_edit_scrollback,
            core_rows: Vec::new(),
            core_view,
            notes_revision: None,
            restore: None,
            preview_painter: Default::default(),
            boosts: Frecency::of(cx)
                .map_or_else(Default::default, |history| history.boosts(frecency::now())),
            _subscription: subscription,
        };
        self.prepare_palette_entries(&mut palette, crate::worktree_notes::Notes::of(cx), cx);
        self.menu.palette = Some(palette);
        self.rank_palette(Selection::Keep, cx);
        self.load_palette_projects(cx);
        cx.notify();
    }

    fn palette_sources(&self) -> Vec<Source> {
        std::iter::once(self.selected_endpoint)
            .chain((0..self.endpoints.len()).filter(|index| *index != self.selected_endpoint))
            .map(|index| {
                let endpoint = &self.endpoints[index];
                let live = if index == self.selected_endpoint {
                    &self.live
                } else {
                    &endpoint.live
                };
                Source {
                    endpoint: endpoint.id.clone(),
                    generation: endpoint.generation,
                    enabled: endpoint.enabled && live.status.is_connected(),
                    snapshot: live.snapshot.clone(),
                }
            })
            .collect()
    }

    /// Rebuilds the entries; the caller ranks them once the palette is back
    /// in the menu.
    fn prepare_palette_entries(
        &self,
        palette: &mut Palette,
        notes: Option<&crate::worktree_notes::Notes>,
        cx: &App,
    ) {
        let mut entries = Vec::new();
        let sources = self.palette_sources();
        if let Some(notes) = notes {
            note_entries(notes, &sources, &self.endpoints, &mut entries);
        }
        for source in &sources {
            let Some(snapshot) = source.snapshot.as_ref().filter(|_| source.enabled) else {
                continue;
            };
            let host = self
                .endpoints
                .iter()
                .find(|endpoint| endpoint.id == source.endpoint)
                .map(|endpoint| endpoint.label.as_str());
            go_to_entries(&source.endpoint, host, snapshot, &mut entries);
        }
        // The kept workspaces of this computer and of each saved host,
        // whichever host is shown.
        let remote = self
            .endpoints
            .iter()
            .enumerate()
            .filter(|(_, endpoint)| endpoint.connection.target.is_remote())
            .map(|(index, _)| index);
        for index in self.core_host().into_iter().chain(remote) {
            let Some(core) = self.sessions(index).core else {
                continue;
            };
            let endpoint = &self.endpoints[index];
            let host = (self.endpoints.len() > 1).then_some(endpoint.label.as_str());
            kept_go_to_entries(&endpoint.id, host, &core, &mut entries);
        }
        // Their rows nest under rows of their own: counted from here.
        let core = self.core_palette_entries(cx);
        let core_rows = go_to::core_rows(&core);
        let base = entries.len();
        entries.extend(core.into_iter().map(|mut entry| {
            entry.parent = entry.parent.map(|parent| parent + base);
            entry
        }));
        entries.extend(
            COMMANDS
                .iter()
                .filter(|info| !matches!(info.command, Command::Palette | Command::ResumePalette))
                .filter(|info| match info.command {
                    Command::ClearPane => {
                        self.live.supports_pane_clear || palette.core_view.is_some()
                    }
                    Command::EditScrollback => {
                        self.live.supports_edit_scrollback || palette.core_view.is_some()
                    }
                    Command::ToggleMenuBar => crate::menus::IN_WINDOW,
                    Command::OpenMachine | Command::NewMachine => cfg!(target_os = "macos"),
                    _ => true,
                })
                .map(|info| {
                    // A translated name still answers to its English one.
                    let label = crate::i18n::command(info);
                    let english = crate::i18n::command_english(info);
                    Entry::with_keywords(
                        label.clone(),
                        self.keymap().primary(info.command).into(),
                        fl!("palette-badge-command"),
                        Action::Native(info.command),
                        None,
                        if english == label { "" } else { &english },
                    )
                }),
        );
        let doc_offset = entries.len();
        entries.extend(palette.doc_entries.iter().cloned().map(|mut entry| {
            entry.parent = entry.parent.map(|parent| doc_offset + parent);
            entry
        }));
        if let Some(snapshot) = self
            .live
            .snapshot
            .as_ref()
            .filter(|_| self.live.status.is_connected())
        {
            let bindings = self.keymap().custom_bindings(&snapshot.commands);
            entries.extend(
                snapshot
                    .commands
                    .iter()
                    .zip(bindings)
                    .map(|(command, bindings)| {
                        let bindings: Vec<_> = bindings
                            .into_iter()
                            .filter(|binding| binding.reach == Reach::Runs)
                            .map(|binding| binding.label)
                            .collect();
                        let host = &self.endpoints[self.selected_endpoint].label;
                        let workspace = palette
                            .target
                            .as_ref()
                            .and_then(|target| target.workspace.as_deref())
                            .and_then(|id| {
                                snapshot
                                    .workspaces
                                    .iter()
                                    .find(|workspace| workspace.workspace_id == id)
                            })
                            .map(|workspace| workspace.label.as_str());
                        let context = [Some(host.as_str()), workspace]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join("  ");
                        let detail = if bindings.is_empty() {
                            context
                        } else {
                            format!("{context}  {}", bindings.join(", "))
                        };
                        Entry::new(
                            command
                                .description
                                .as_ref()
                                .filter(|text| !text.trim().is_empty())
                                .unwrap_or(&command.command_id)
                                .clone(),
                            detail,
                            fl!("palette-badge-herdr-command"),
                            Action::Configured(command.command_id.clone(), command.action),
                            None,
                        )
                    }),
            );
        }
        entries.extend(self.mod_palette_entries());
        entries.extend([Section::Open.entry(), Section::NotOpen.entry()]);
        // A project open in a workspace is listed as that workspace.
        let open = self.open_project_roots(&sources);
        let closed = palette
            .projects
            .projects
            .iter()
            .filter(|project| !open.contains(&project.path));
        entries.extend(closed.map(|project| {
            let mut entry = Entry::new(
                project.label.clone(),
                fl!(
                    "palette-projects-local",
                    path = project.path.display().to_string()
                ),
                fl!("palette-badge-project"),
                Action::Project(project.clone()),
                None,
            );
            entry.frecency = Some(frecency::Key::Project {
                path: project.path.clone(),
            });
            entry
        }));
        for entry in &mut entries {
            entry.boost = palette.boosts.of(entry.frecency.as_ref());
        }
        palette.base = entries.clone().into();
        palette.rebuild_pending(&self.config.palette.project_roots);
        palette.sources = sources;
        palette.keymap = self.keymap().clone();
        palette.supports_clear = self.live.supports_pane_clear;
        palette.supports_edit_scrollback = self.live.supports_edit_scrollback;
        palette.core_rows = core_rows;
        palette.notes_revision = notes.map(crate::worktree_notes::Notes::revision);
    }

    pub(crate) fn refresh_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_palette_project(window, cx);
        if self.drop_closed_palette_doc(cx) {
            return;
        }
        let Some(palette) = self.menu.palette.as_ref() else {
            return;
        };
        if palette.configuration != self.config.palette {
            if let Some(mut palette) = self.menu.palette.take() {
                palette.project_task = None;
                if matches!(
                    palette.project_operation,
                    ProjectOperation::Validating { .. }
                ) {
                    palette.project_operation = ProjectOperation::Idle;
                }
                palette._scan = projects::Cancellation::default();
                palette.configuration = self.config.palette.clone();
                palette.projects = projects::Collection::default();
                palette.scan = Scan::initial(&self.config.palette, palette.filter);
                self.prepare_palette_entries(
                    &mut palette,
                    crate::worktree_notes::Notes::of(cx),
                    cx,
                );
                self.menu.palette = Some(palette);
                self.rank_palette(Selection::Keep, cx);
                self.load_palette_projects(cx);
                cx.notify();
            }
            return;
        }
        let sources = self.palette_sources();
        let notes = crate::worktree_notes::Notes::of(cx);
        let changed = palette.notes_revision != notes.map(crate::worktree_notes::Notes::revision)
            || palette.keymap != *self.keymap()
            || palette.supports_clear != self.live.supports_pane_clear
            || palette.supports_edit_scrollback != self.live.supports_edit_scrollback
            || go_to::core_rows(&self.core_palette_entries(cx)) != palette.core_rows
            || sources.len() != palette.sources.len()
            || sources.iter().zip(&palette.sources).any(|(a, b)| {
                a.endpoint != b.endpoint
                    || a.generation != b.generation
                    || a.enabled != b.enabled
                    || match (&a.snapshot, &b.snapshot) {
                        (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                        (None, None) => false,
                        _ => true,
                    }
            });
        if changed && let Some(mut palette) = self.menu.palette.take() {
            self.prepare_palette_entries(&mut palette, notes, cx);
            self.menu.palette = Some(palette);
            self.rank_palette(Selection::Keep, cx);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) fn fixture_window(window: &mut Window, cx: &mut Context<SheprdWindow>) -> SheprdWindow {
    let mut view = crate::sidebar::layout_tests::fixture_window(window, cx);
    view.live.snapshot = Some(Arc::new(
        serde_json::from_str(include_str!(
            "../../sheprd-protocol/tests/fixtures/endpoint-snapshot-v1.json"
        ))
        .unwrap(),
    ));
    view.live.status = crate::state::ConnectionStatus::Connected;
    view.live.supports_surface = true;
    view.endpoints[0].live = view.live.clone();
    view
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
