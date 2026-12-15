//! The GPUI shell.
//!
//! The shell owns no protocol or terminal logic. It provides the `ui-host`
//! service, renders the services plugins publish, and forwards user intent as
//! commands. Plugins can be reloaded without touching this file.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use base64::Engine as _;
use gpui::prelude::*;
use gpui::{
    div, point, px, rgb, size, Bounds, ClipboardItem, Context, CursorStyle, Div, DragMoveEvent,
    Entity, Focusable, Font, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent,
    PathPromptOptions, Render, Rgba, ScrollDelta, ScrollHandle, ScrollWheelEvent, SharedString,
    Stateful, Timer, TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use tokio::sync::broadcast::error::RecvError;
use xcord_cordis::{Context as PluginContext, Kernel, PluginInfo, PluginState};
use xcord_plugin_api::{
    services, Ai, AiMessageView, AiSnapshot, Automation, AutomationEvent, Command, CommandHistory,
    Commands, ConnectionTest, Ftp, FtpEntry, FtpEvent, FtpSnapshot, Highlights, I18n, McpStatus,
    NoticeLevel, OpenRequest, RunStatus, Runtime, ScriptDiagnostic, ScriptInfo, ScriptLogLevel,
    ScriptRunSnapshot, Sessions, TabInfo, TabStatus, TerminalId, Theme, Themes, Ui, UiCommand,
    UiHost, Workspace, WorkspaceEvent,
};
use xcord_store::{AuthKind, HostKeyPolicy, SessionProfile, Settings, Snippet, SnippetAction};

use crate::detached_terminal::DetachedTerminal;
use crate::script_editor::ScriptEditor;
use crate::selectable_text::SelectableText;
use crate::terminal_view::TerminalView;
use crate::text_input::TextInput;
use crate::transfer::{self, PortableProfile};

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthMode {
    Password,
    PublicKey,
}

struct SessionForm {
    editing: Option<String>,
    name: Entity<TextInput>,
    group: Entity<TextInput>,
    host: Entity<TextInput>,
    port: Entity<TextInput>,
    user: Entity<TextInput>,
    secret: Entity<TextInput>,
    key_path: Entity<TextInput>,
    login_script: Entity<ScriptEditor>,
    auth: AuthMode,
    save_secret: bool,
    logging: bool,
    error: Option<String>,
}

struct GroupForm {
    name: Entity<TextInput>,
    editing: Option<String>,
    error: Option<String>,
}

#[derive(Clone)]
enum LoginStep {
    Send(String),
    Expect(String, u64),
    Wait(u64),
}

struct LoginExpect {
    pattern: String,
    deadline: Instant,
}

struct LoginRun {
    name: String,
    steps: Vec<LoginStep>,
    index: usize,
    wait_until: Option<Instant>,
    expect: Option<LoginExpect>,
}

#[derive(Clone)]
struct DraggedSession {
    id: String,
    name: String,
}

#[derive(Clone)]
struct DraggedQuickAccess {
    id: String,
    name: String,
}

struct QuickAccessDragPreview {
    name: String,
    theme: Theme,
}

impl Render for QuickAccessDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(rgbc(self.theme.accent))
            .bg(rgbc(self.theme.panel_alt))
            .text_size(px(11.))
            .text_color(rgbc(self.theme.foreground))
            .child(self.name.clone())
    }
}

struct DragHover {
    group: String,
    target: Option<String>,
    after: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResizeKind {
    Sidebar,
    Automation,
    AutomationLog,
    QuickBar,
    Ai,
    CommandHistory,
}

#[derive(Clone, Copy)]
struct ResizeState {
    kind: ResizeKind,
    start_x: f32,
    start_y: f32,
    start_value: f32,
}

struct ResizeDrag;

struct ResizeDragPreview;

impl Render for ResizeDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(1.)).h(px(1.))
    }
}

struct SessionDragPreview {
    name: String,
    theme: Theme,
}

#[derive(Clone)]
struct DraggedGroup {
    name: String,
}

struct GroupDragPreview {
    name: String,
    theme: Theme,
}

#[derive(Clone)]
struct DraggedTab {
    id: TerminalId,
    name: String,
}

#[derive(Clone)]
struct TabGroupState {
    id: String,
    name: String,
}

struct TabGroupForm {
    name: Entity<TextInput>,
    error: Option<String>,
}

struct TabRenameForm {
    tab_id: TerminalId,
    name: Entity<TextInput>,
    error: Option<String>,
}

struct TabDragPreview {
    name: String,
    theme: Theme,
}

impl Render for TabDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(rgbc(self.theme.accent))
            .bg(rgbc(self.theme.panel_alt))
            .text_size(px(11.))
            .text_color(rgbc(self.theme.foreground))
            .child(self.name.clone())
    }
}

impl Render for GroupDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(rgbc(self.theme.accent))
            .bg(rgbc(self.theme.panel_alt))
            .text_size(px(10.))
            .font_weight(gpui::FontWeight::BOLD)
            .text_color(rgbc(self.theme.foreground))
            .child(self.name.clone())
    }
}

impl Render for SessionDragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(rgbc(self.theme.accent))
            .bg(rgbc(self.theme.panel_alt))
            .text_size(px(11.5))
            .text_color(rgbc(self.theme.foreground))
            .child(self.name.clone())
    }
}

struct SettingsForm {
    theme_id: String,
    language: String,
    font_size: f32,
    scrollback: usize,
    copy_on_select: bool,
    compose_bar: bool,
    logging: bool,
    log_retention_days: u64,
    command_history_limit: usize,
    log_retention_input: Entity<TextInput>,
    command_history_limit_input: Entity<TextInput>,
    highlight: bool,
    strict_host_keys: bool,
    download_dir: Entity<TextInput>,
    download_ask: bool,
    download_reveal: bool,
    error: Option<String>,
}

struct PaletteState {
    input: Entity<TextInput>,
    selected: usize,
}

struct AiConfigForm {
    base_url: Entity<TextInput>,
    model: Entity<TextInput>,
    api_key: Entity<TextInput>,
    allow_writes: bool,
    include_terminal: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingFocus {
    Terminal,
    DialogName,
    DialogSecret,
    GroupName,
    TabGroupName,
    TabRename,
    Compose,
    Palette,
    AiInput,
    AiBase,
}

struct NoticeState {
    level: NoticeLevel,
    message: String,
    at: Instant,
    /// True only for the transient "connecting" status. Kept as a semantic
    /// flag so localized messages still clear when the tab connects.
    connecting: bool,
}

struct UiHostImpl {
    sender: async_channel::Sender<UiCommand>,
}

impl UiHost for UiHostImpl {
    fn send(&self, command: UiCommand) {
        let _ = self.sender.try_send(command);
    }
}

struct HistoryTooltip {
    text: String,
    theme: Theme,
}

impl Render for HistoryTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgbc(self.theme.panel))
            .border_1()
            .border_color(rgbc(self.theme.border))
            .text_size(px(10.))
            .text_color(rgbc(self.theme.foreground))
            .child(self.text.clone())
    }
}

pub struct XcordApp {
    kernel: Kernel,
    ctx: PluginContext,
    runtime: Runtime,
    workspace: Workspace,
    sessions: Sessions,
    commands: Commands,
    themes: Themes,
    highlights: Highlights,
    i18n: I18n,
    ai: Ai,
    ftp: Ftp,
    mcp: McpStatus,
    command_history: CommandHistory,

    ui_rx: Receiver<UiCommand>,
    terminal: Entity<TerminalView>,
    search: Entity<TextInput>,
    history_search: Entity<TextInput>,
    compose: Entity<TextInput>,
    ai_input: Entity<ScriptEditor>,
    ai_input_history: RefCell<Vec<String>>,
    ai_input_history_index: Cell<Option<usize>>,
    ai_input_draft: RefCell<String>,
    ai_scroll: ScrollHandle,
    ai_follow: Cell<bool>,
    ai_jump_target: Cell<Option<usize>>,
    ai_selected_message: Cell<Option<usize>>,
    ai_menu_open: Cell<bool>,
    ai_last_messages: Cell<usize>,
    ai_last_chars: Cell<usize>,
    ai_text_entities: RefCell<Vec<Entity<SelectableText>>>,
    ai_markdown_views: RefCell<Vec<crate::markdown::MarkdownView>>,
    ai_selection_owner: Rc<Cell<Option<usize>>>,

    b64_upload_open: bool,
    b64_upload_source: Option<PathBuf>,
    b64_upload_size: u64,
    b64_upload_temp_input: Entity<TextInput>,
    b64_upload_dest_input: Entity<TextInput>,
    b64_upload_error: Option<String>,
    b64_uploading: bool,
    b64_upload_status: Option<String>,
    b64_upload_cancel: Rc<Cell<bool>>,
    b64_upload_temp_path: Option<String>,
    b64_upload_tab: Option<TerminalId>,

    base64_target: Option<TerminalId>,
    base64_capturing: bool,
    base64_last_output: Option<Instant>,
    base64_started: Option<Instant>,
    base64_timeout_generation: Cell<u64>,
    base64_error: Option<String>,
    base64_prompt: Option<String>,
    base64_filename: Option<String>,

    quick_commands_open: bool,
    quick_search: Entity<TextInput>,
    quick_name: Entity<TextInput>,
    quick_command: Entity<TextInput>,
    quick_editing: Option<String>,
    quick_action: SnippetAction,
    quick_script: Option<String>,
    quick_script_file: Option<String>,
    quick_error: Option<String>,
    detached_windows: usize,
    detached_tabs: Rc<RefCell<HashSet<TerminalId>>>,
    transfer_open: bool,
    transfer_status: Option<String>,
    tearoff_watch: Cell<bool>,
    session_scroll: ScrollHandle,
    tab_scroll: ScrollHandle,
    pending_session_scroll: RefCell<Option<String>>,
    located_session: RefCell<Option<String>>,
    login_runs: RefCell<HashMap<TerminalId, LoginRun>>,
    login_started: RefCell<HashSet<TerminalId>>,
    resize: Option<ResizeState>,
    last_terminal_dims: Cell<Option<(TerminalId, u16, u16)>>,

    automation: Automation,
    automation_open: bool,
    automation_scripts: Vec<ScriptInfo>,
    automation_selected: Option<String>,
    automation_source: String,
    automation_run: Option<ScriptRunSnapshot>,
    automation_run_id: Option<u64>,
    automation_error: Option<String>,
    automation_fullscreen: bool,
    automation_editor: Option<Entity<ScriptEditor>>,
    automation_log: Option<Entity<SelectableText>>,
    automation_log_owner: Rc<Cell<Option<usize>>>,
    automation_help: Entity<SelectableText>,
    automation_diagnostic: Option<ScriptDiagnostic>,
    automation_editor_revision: u64,
    automation_help_open: bool,

    ftp_open: bool,
    ftp_profile: Option<String>,
    ftp_snapshot: Option<FtpSnapshot>,
    ftp_remote_selected: HashSet<String>,
    ftp_local_selected: HashSet<String>,
    ftp_remote_input: Entity<TextInput>,
    ftp_local_input: Entity<TextInput>,
    ftp_new_dir: Entity<TextInput>,

    session_form: Option<SessionForm>,
    session_menu: Option<String>,
    session_group_picker: Option<String>,
    session_group_ready: bool,
    group_menu: Option<String>,
    sidebar_menu: bool,
    group_form: Option<GroupForm>,
    tab_groups: RefCell<Vec<TabGroupState>>,
    tab_group_of: RefCell<HashMap<TerminalId, String>>,
    collapsed_tab_groups: RefCell<HashSet<String>>,
    tab_menu: Option<TerminalId>,
    tab_group_menu: Option<String>,
    tab_group_pending: Option<TerminalId>,
    tab_group_form: Option<TabGroupForm>,
    tab_rename: Option<TabRenameForm>,
    tab_titles: RefCell<HashMap<TerminalId, String>>,
    next_tab_group: Cell<u64>,
    collapsed_groups: RefCell<HashSet<String>>,
    drag_hover: RefCell<Option<DragHover>>,
    quick_access_hover: RefCell<Option<(String, bool)>>,
    group_drag_hover: RefCell<Option<(String, bool)>>,
    tab_drag_hover: RefCell<Option<(TerminalId, bool)>>,
    last_session_open: RefCell<Option<(String, Instant)>>,
    settings_form: Option<SettingsForm>,
    ai_config: Option<AiConfigForm>,
    test_id: Option<u64>,
    test_result: Option<ConnectionTest>,
    test_pending: bool,
    palette: Option<PaletteState>,
    plugins_panel: bool,
    ai_open: bool,
    history_open: bool,
    history_filter: Option<String>,
    history_filter_open: bool,
    ai_history_open: bool,
    ai_active_seen: Cell<Option<TerminalId>>,
    plugin_infos: Vec<PluginInfo>,

    tabs: Vec<TabInfo>,
    active: Option<TerminalId>,
    terminal_active: Option<TerminalId>,
    theme: Rc<Theme>,
    settings: Settings,

    notice: Option<NoticeState>,
    pending_focus: Option<PendingFocus>,
}

impl XcordApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kernel = Kernel::new();
        let ctx = kernel.context();

        let (ui_tx, ui_rx) = async_channel::unbounded();
        let host: Rc<dyn UiHost> = Rc::new(UiHostImpl {
            sender: ui_tx.clone(),
        });
        ctx.provide(services::UI_HOST, Ui(host))
            .expect("ui-host service");

        xcord_builtins::install(&ctx);

        let runtime = (*ctx
            .require::<Runtime>(services::RUNTIME)
            .expect("runtime plugin did not start"))
        .clone();
        let workspace = (*ctx
            .require::<Workspace>(services::WORKSPACE)
            .expect("workspace plugin did not start"))
        .clone();
        let sessions = (*ctx
            .require::<Sessions>(services::SESSIONS)
            .expect("sessions plugin did not start"))
        .clone();
        let commands = (*ctx
            .require::<Commands>(services::COMMANDS)
            .expect("commands plugin did not start"))
        .clone();
        let themes = (*ctx
            .require::<Themes>(services::THEMES)
            .expect("themes plugin did not start"))
        .clone();
        let highlights = (*ctx
            .require::<Highlights>(services::HIGHLIGHTS)
            .expect("highlights plugin did not start"))
        .clone();
        let ui = (*ctx
            .require::<Ui>(services::UI_HOST)
            .expect("ui-host service missing"))
        .clone();
        let ai = (*ctx
            .require::<Ai>(services::AI)
            .expect("ai plugin did not start"))
        .clone();
        let ftp = (*ctx
            .require::<Ftp>(services::FTP)
            .expect("ftp plugin did not start"))
        .clone();
        let automation = (*ctx
            .require::<Automation>(services::AUTOMATION)
            .expect("automation plugin did not start"))
        .clone();
        let mcp = (*ctx
            .require::<McpStatus>(services::MCP_STATUS)
            .expect("mcp plugin did not start"))
        .clone();
        let command_history = (*ctx
            .require::<CommandHistory>(services::COMMAND_HISTORY)
            .expect("command-history plugin did not start"))
        .clone();
        let i18n = (*ctx
            .require::<I18n>(services::I18N)
            .expect("localization plugin did not start"))
        .clone();

        let settings = sessions.settings();
        let theme = themes.active();
        let window_title = i18n.t("app", "Xcord — plugin-first SSH");
        let search = Self::make_input(&theme, &i18n.t("app", "Search sessions"), false, cx);
        let history_search =
            Self::make_input(&theme, &i18n.t("app", "Search command history"), false, cx);
        let compose = Self::make_input(
            &theme,
            &i18n.t("app", "Send a command to the active session…"),
            false,
            cx,
        );
        let ai_input = cx.new(|cx| {
            let mut editor = ScriptEditor::new_plain(
                rgbc(theme.foreground).into(),
                rgbc(theme.muted).into(),
                rgbc(theme.accent).into(),
                rgbc(theme.danger).into(),
                cx,
            );
            editor.set_placeholder(i18n.t("app", "Ask about this session…"), cx);
            editor
        });
        let ftp_remote_input = Self::make_input(&theme, "/", false, cx);
        let ftp_local_input = Self::make_input(&theme, &i18n.t("app", "Local folder"), false, cx);
        let ftp_new_dir = Self::make_input(&theme, &i18n.t("app", "New folder"), false, cx);
        let b64_upload_temp_input = Self::make_input(&theme, "/tmp", false, cx);
        let b64_upload_dest_input =
            Self::make_input(&theme, &i18n.t("app", "Destination file"), false, cx);
        let quick_search =
            Self::make_input(&theme, &i18n.t("app", "Search quick commands"), false, cx);
        let quick_name = Self::make_input(&theme, &i18n.t("app", "Name"), false, cx);
        let quick_command = Self::make_input(
            &theme,
            &i18n.t("app", "Command (supports \\n, \\t, \\xNN)"),
            false,
            cx,
        );
        crate::ime::ensure_imm_context(window);
        let automation_help_owner = Rc::new(Cell::new(None));
        let automation_help = cx.new(|cx| {
            let mut help = SelectableText::new(
                0,
                automation_help_owner.clone(),
                Self::automation_help_plain_text(),
                rgbc(theme.foreground),
                10.0,
                rgbc(theme.selection),
                cx,
            );
            help.set_monospace(true, cx);
            help
        });
        let terminal = cx.new(|cx| {
            TerminalView::new(
                workspace.clone(),
                themes.clone(),
                highlights.clone(),
                ui.clone(),
                settings.clone(),
                cx,
            )
        });

        let mut app = Self {
            kernel,
            ctx,
            runtime,
            workspace,
            sessions,
            commands,
            themes,
            highlights,
            i18n,
            ai,
            ftp,
            mcp,
            command_history,
            ui_rx,
            terminal,
            search,
            history_search,
            compose,
            ai_input,
            ai_input_history: RefCell::new(Vec::new()),
            ai_input_history_index: Cell::new(None),
            ai_input_draft: RefCell::new(String::new()),
            ai_scroll: ScrollHandle::new(),
            ai_follow: Cell::new(true),
            ai_jump_target: Cell::new(None),
            ai_selected_message: Cell::new(None),
            ai_menu_open: Cell::new(false),
            ai_last_messages: Cell::new(0),
            ai_last_chars: Cell::new(0),
            ai_text_entities: RefCell::new(Vec::new()),
            ai_markdown_views: RefCell::new(Vec::new()),
            ai_selection_owner: Rc::new(Cell::new(None)),
            b64_upload_open: false,
            b64_upload_source: None,
            b64_upload_size: 0,
            b64_upload_temp_input,
            b64_upload_dest_input,
            b64_upload_error: None,
            b64_uploading: false,
            b64_upload_status: None,
            b64_upload_cancel: Rc::new(Cell::new(false)),
            b64_upload_temp_path: None,
            b64_upload_tab: None,
            base64_target: None,
            base64_capturing: false,
            base64_last_output: None,
            base64_started: None,
            base64_timeout_generation: Cell::new(0),
            base64_error: None,
            base64_prompt: None,
            base64_filename: None,
            quick_commands_open: false,
            quick_search,
            quick_name,
            quick_command,
            quick_editing: None,
            quick_action: SnippetAction::Command,
            quick_script: None,
            quick_script_file: None,
            quick_error: None,
            detached_windows: 0,
            detached_tabs: Rc::new(RefCell::new(HashSet::new())),
            transfer_open: false,
            transfer_status: None,
            tearoff_watch: Cell::new(false),
            session_scroll: ScrollHandle::new(),
            tab_scroll: ScrollHandle::new(),
            pending_session_scroll: RefCell::new(None),
            located_session: RefCell::new(None),
            login_runs: RefCell::new(HashMap::new()),
            login_started: RefCell::new(HashSet::new()),
            resize: None,
            last_terminal_dims: Cell::new(None),
            automation,
            automation_open: false,
            automation_scripts: Vec::new(),
            automation_selected: None,
            automation_source: String::new(),
            automation_run: None,
            automation_run_id: None,
            automation_error: None,
            automation_fullscreen: false,
            automation_editor: None,
            automation_log: None,
            automation_log_owner: Rc::new(Cell::new(None)),
            automation_help,
            automation_diagnostic: None,
            automation_editor_revision: 0,
            automation_help_open: false,

            ftp_open: false,
            ftp_profile: None,
            ftp_snapshot: None,
            ftp_remote_selected: HashSet::new(),
            ftp_local_selected: HashSet::new(),
            ftp_remote_input,
            ftp_local_input,
            ftp_new_dir,
            session_form: None,
            session_menu: None,
            session_group_picker: None,
            session_group_ready: false,
            group_menu: None,
            sidebar_menu: false,
            group_form: None,
            tab_groups: RefCell::new(Vec::new()),
            tab_group_of: RefCell::new(HashMap::new()),
            collapsed_tab_groups: RefCell::new(HashSet::new()),
            tab_menu: None,
            tab_group_menu: None,
            tab_group_pending: None,
            tab_group_form: None,
            tab_rename: None,
            tab_titles: RefCell::new(HashMap::new()),
            next_tab_group: Cell::new(1),
            collapsed_groups: RefCell::new(HashSet::new()),
            drag_hover: RefCell::new(None),
            quick_access_hover: RefCell::new(None),
            group_drag_hover: RefCell::new(None),
            tab_drag_hover: RefCell::new(None),
            last_session_open: RefCell::new(None),
            settings_form: None,
            ai_config: None,
            test_id: None,
            test_result: None,
            test_pending: false,
            palette: None,
            plugins_panel: false,
            ai_open: false,
            history_open: true,
            history_filter: None,
            history_filter_open: false,
            ai_history_open: false,
            ai_active_seen: Cell::new(None),
            plugin_infos: Vec::new(),
            tabs: Vec::new(),
            active: None,
            terminal_active: None,
            theme,
            settings,
            notice: None,
            pending_focus: Some(PendingFocus::Terminal),
        };
        cx.observe(&app.ai_input, |_, _, cx| cx.notify()).detach();
        cx.observe(&app.history_search, |_, _, cx| cx.notify())
            .detach();
        window.on_window_should_close(cx, |_, cx| {
            cx.quit();
            true
        });
        app.sync(cx);
        app.seed_ai_input_history(cx);
        app.start_pumps(cx);
        window.set_window_title(&window_title);
        if let Ok(session_id) = std::env::var("XCORD_AUTOCONNECT") {
            if !session_id.trim().is_empty() {
                app.connect_profile(session_id, window, cx, false);
            }
        }
        if let Ok(prompt) = std::env::var("XCORD_AI_PROMPT") {
            if !prompt.trim().is_empty() {
                app.ai_open = true;
                app.pending_focus = Some(PendingFocus::AiInput);
                let _ = app.ai.send(&prompt);
            }
        }
        app
    }

    fn make_input(
        theme: &Theme,
        placeholder: &str,
        password: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let (fg, placeholder_color, selection, cursor) = input_colors(theme);
        let placeholder = placeholder.to_string();
        cx.new(move |cx| {
            TextInput::new(
                placeholder,
                password,
                fg,
                placeholder_color,
                selection,
                cursor,
                cx,
            )
        })
    }

    fn tr(&self, key: &str) -> String {
        self.i18n.t("app", key)
    }

    fn tr_args(&self, key: &str, args: &[(&str, String)]) -> String {
        self.i18n.t_args("app", key, args)
    }

    fn command_title(&self, command: &Command) -> String {
        self.i18n.t_or("commands", &command.id, &command.title)
    }

    fn command_category(&self, command: &Command) -> String {
        self.i18n
            .t_or("categories", &command.category, &command.category)
    }

    fn plugin_name(&self, id: &str, fallback: &str) -> String {
        self.i18n.t_or("plugin", &format!("{id}.name"), fallback)
    }

    fn plugin_description(&self, id: &str, fallback: &str) -> String {
        self.i18n
            .t_or("plugin", &format!("{id}.description"), fallback)
    }

    fn status_label(&self, label: &str) -> String {
        self.i18n.t_or("status", label, label)
    }

    fn ai_status(&self, status: &str) -> String {
        if status.is_empty() || status == "Thinking…" {
            return self.i18n.t("ai", "Thinking…");
        }
        if let Some(tool) = status
            .strip_prefix("Running ")
            .and_then(|rest| rest.strip_suffix('…'))
        {
            return self
                .i18n
                .t_args("ai", "Running {tool}…", &[("tool", tool.to_string())]);
        }
        status.to_string()
    }

    fn start_pumps(&self, cx: &mut Context<Self>) {
        // I/O jobs: drain bursts, then repaint once.
        let runtime = self.runtime.clone();
        let jobs = runtime.receiver();
        cx.spawn(async move |this, cx| loop {
            let first = match jobs.recv().await {
                Ok(job) => job,
                Err(_) => break,
            };
            runtime.execute(first);
            while let Some(job) = runtime.try_next_job() {
                runtime.execute(job);
            }
            if this
                .update(cx, |app, cx| {
                    app.sync(cx);
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
        })
        .detach();

        // Workspace notifications.
        let mut events = self.workspace.subscribe();
        cx.spawn(async move |this, cx| loop {
            match events.recv().await {
                Ok(event) => {
                    if this
                        .update(cx, |app, cx| {
                            app.on_workspace_event(event, cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    if this
                        .update(cx, |app, cx| {
                            app.sync(cx);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            }
        })
        .detach();

        // SFTP file-transfer notifications.
        let mut ftp_events = self.ftp.subscribe();
        cx.spawn(async move |this, cx| loop {
            match ftp_events.recv().await {
                Ok(event) => {
                    if this
                        .update(cx, |app, cx| app.on_ftp_event(event, cx))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    if this
                        .update(cx, |app, cx| {
                            app.refresh_ftp_snapshot(cx);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            }
        })
        .detach();

        // Rhai automation notifications and pump.
        let mut automation_events = self.automation.subscribe();
        cx.spawn(async move |this, cx| loop {
            match automation_events.recv().await {
                Ok(event) => {
                    if this
                        .update(cx, |app, cx| app.on_automation_event(event, cx))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    if this
                        .update(cx, |app, cx| {
                            app.automation_tick(cx);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            }
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            Timer::after(Duration::from_millis(80)).await;
            // A timer can fire while the entity is leased by another update.
            // Retry on the next tick instead of stopping the pump forever.
            let _ = this.update(cx, |app, cx| {
                app.automation_tick(cx);
                app.login_tick(cx);
            });
        })
        .detach();

        // Commands sent by plugins.
        let ui_rx = self.ui_rx.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(command) = ui_rx.recv().await {
                if this
                    .update(cx, |app, cx| {
                        app.handle_ui_command(command, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        self.tabs = self.workspace.tabs();
        {
            let detached = self.detached_tabs.borrow();
            self.tabs.retain(|tab| !detached.contains(&tab.id));
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for tab in &mut self.tabs {
            let count = counts.entry(tab.profile_id.clone()).or_insert(0);
            *count += 1;
            let base = if tab.profile_name.trim().is_empty() {
                tab.title.clone()
            } else {
                tab.profile_name.clone()
            };
            tab.title = if *count == 1 {
                base
            } else {
                format!("{base} ({count})")
            };
        }
        {
            let titles = self.tab_titles.borrow().clone();
            for tab in &mut self.tabs {
                if let Some(title) = titles.get(&tab.id) {
                    tab.title = title.clone();
                }
            }
            let live = self.tabs.iter().map(|tab| tab.id).collect::<HashSet<_>>();
            self.tab_titles
                .borrow_mut()
                .retain(|id, _| live.contains(id));
        }
        self.active = self
            .workspace
            .active()
            .filter(|id| self.tabs.iter().any(|tab| tab.id == *id));
        if self.active.is_none() {
            self.active = self.tabs.first().map(|tab| tab.id);
        }
        if let Some(id) = self.active {
            let (cols, rows) = self.terminal.read(cx).grid_size();
            if cols > 0 && rows > 0 {
                let current = (id, cols, rows);
                if self.last_terminal_dims.replace(Some(current)) != Some(current) {
                    let workspace = self.workspace.clone();
                    // The first window_change happens from the terminal paint.
                    // Send a second one after the drag settles so full-screen
                    // programs such as less reprocess SIGWINCH at the final size.
                    cx.spawn(async move |_, _| {
                        Timer::after(Duration::from_millis(140)).await;
                        workspace.resize(id, cols, rows);
                    })
                    .detach();
                }
            } else {
                self.last_terminal_dims.set(None);
            }
        } else {
            self.last_terminal_dims.set(None);
        }
        // Keep the copilot context pinned to the tab the UI currently shows,
        // except while a response is streaming: opening another connection
        // must not silently move an in-flight conversation.
        if !self.ai.snapshot().streaming {
            self.ai.set_context_terminal(self.active);
        }
        if self.ai_active_seen.replace(self.active) != self.active {
            if let Some(pinned) = self.ai.context_terminal() {
                if Some(pinned) != self.active {
                    self.ai.set_context_terminal(None);
                }
            }
        }
        if self
            .tab_menu
            .is_some_and(|id| !self.tabs.iter().any(|tab| tab.id == id))
        {
            self.tab_menu = None;
        }
        if self
            .tab_group_menu
            .as_ref()
            .is_some_and(|id| !self.tab_groups.borrow().iter().any(|group| &group.id == id))
        {
            self.tab_group_menu = None;
        }
        if self
            .tab_group_pending
            .is_some_and(|id| !self.tabs.iter().any(|tab| tab.id == id))
        {
            self.tab_group_pending = None;
        }
        if self
            .base64_target
            .is_some_and(|id| !self.tabs.iter().any(|tab| tab.id == id))
        {
            self.base64_target = None;
            self.base64_capturing = false;
            self.base64_last_output = None;
            self.base64_started = None;
            self.base64_prompt = None;
        }
        {
            let live = self.tabs.iter().map(|tab| tab.id).collect::<HashSet<_>>();
            self.tab_group_of
                .borrow_mut()
                .retain(|id, _| live.contains(id));
        }
        self.theme = self.themes.active();
        if self.terminal_active != self.active {
            let active = self.active;
            self.terminal
                .update(cx, |view, cx| view.set_active(active, cx));
            self.terminal_active = active;
        }
    }

    fn parse_login_script(script: &str) -> Vec<LoginStep> {
        fn unquote(text: &str) -> String {
            let text = text.trim();
            if text.len() >= 2 {
                let first = text.as_bytes()[0] as char;
                let last = text.as_bytes()[text.len() - 1] as char;
                if first == last && (first == '"' || first == '\'') {
                    return text[1..text.len() - 1].to_string();
                }
            }
            text.to_string()
        }

        let mut steps = Vec::new();
        for raw in script.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("sendline ") {
                steps.push(LoginStep::Send(unquote(rest)));
                continue;
            }
            if let Some(rest) = line.strip_prefix("send ") {
                steps.push(LoginStep::Send(unquote(rest)));
                continue;
            }
            if let Some(rest) = line.strip_prefix("wait ") {
                if let Ok(ms) = rest.trim().parse::<u64>() {
                    steps.push(LoginStep::Wait(ms.min(60_000)));
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("expect ") {
                let mut pattern = rest.trim();
                let mut timeout = 5_000u64;
                if let Some((head, tail)) = pattern.rsplit_once(char::is_whitespace) {
                    if let Ok(ms) = tail.parse::<u64>() {
                        if !head.trim().is_empty() {
                            pattern = head.trim();
                            timeout = ms.min(120_000);
                        }
                    }
                }
                steps.push(LoginStep::Expect(unquote(pattern), timeout));
                continue;
            }
            steps.push(LoginStep::Send(line.to_string()));
        }
        steps
    }

    fn maybe_start_login_scripts(&mut self) {
        let tabs = self.workspace.tabs();
        let mut started = self.login_started.borrow_mut();
        let mut runs = self.login_runs.borrow_mut();
        for tab in tabs {
            if tab.status != TabStatus::Connected || started.contains(&tab.id) {
                continue;
            }
            started.insert(tab.id);
            let Some(profile) = self.sessions.get(&tab.profile_id) else {
                continue;
            };
            let script = profile.login_script.trim();
            if script.is_empty() {
                continue;
            }
            let steps = Self::parse_login_script(script);
            if steps.is_empty() {
                continue;
            }
            runs.insert(
                tab.id,
                LoginRun {
                    name: profile.name,
                    steps,
                    index: 0,
                    wait_until: Some(Instant::now() + Duration::from_millis(350)),
                    expect: None,
                },
            );
        }
    }

    fn login_tick(&mut self, cx: &mut Context<Self>) {
        self.maybe_start_login_scripts();
        let now = Instant::now();
        let ids = self.login_runs.borrow().keys().copied().collect::<Vec<_>>();
        let mut writes = Vec::new();
        let mut remove = Vec::new();
        let mut finished = Vec::new();
        let mut timed_out = Vec::new();
        {
            let mut runs = self.login_runs.borrow_mut();
            for id in ids {
                let Some(run) = runs.get_mut(&id) else {
                    continue;
                };
                if let Some(until) = run.wait_until {
                    if now < until {
                        continue;
                    }
                    run.wait_until = None;
                }
                if let Some(expect) = &run.expect {
                    let Some(text) = self.workspace.terminal_text(id, 200) else {
                        remove.push(id);
                        continue;
                    };
                    if text.contains(expect.pattern.trim_end()) {
                        run.expect = None;
                    } else if now >= expect.deadline {
                        timed_out.push((run.name.clone(), expect.pattern.clone()));
                        remove.push(id);
                        continue;
                    } else {
                        continue;
                    }
                }
                let mut complete = false;
                while run.index < run.steps.len() {
                    match &run.steps[run.index] {
                        LoginStep::Send(text) => {
                            let mut bytes = text.as_bytes().to_vec();
                            bytes.push(b'\r');
                            writes.push((id, bytes));
                            run.index += 1;
                        }
                        LoginStep::Wait(ms) => {
                            run.index += 1;
                            run.wait_until = Some(now + Duration::from_millis(*ms));
                            break;
                        }
                        LoginStep::Expect(pattern, timeout) => {
                            run.index += 1;
                            run.expect = Some(LoginExpect {
                                pattern: pattern.clone(),
                                deadline: now + Duration::from_millis(*timeout),
                            });
                            break;
                        }
                    }
                }
                if run.index >= run.steps.len() && run.expect.is_none() {
                    complete = true;
                }
                if complete {
                    finished.push(run.name.clone());
                    remove.push(id);
                }
            }
        }
        for id in remove {
            self.login_runs.borrow_mut().remove(&id);
        }
        for (id, bytes) in writes {
            self.workspace.write(id, &bytes);
        }
        let changed = !finished.is_empty() || !timed_out.is_empty();
        for name in finished {
            self.set_notice(
                NoticeLevel::Success,
                self.tr_args("Login script finished for {name}.", &[("name", name)]),
            );
        }
        for (name, pattern) in timed_out {
            let _ = name;
            self.set_notice(
                NoticeLevel::Warning,
                self.tr_args(
                    "Login script timed out waiting for {pattern}.",
                    &[("pattern", pattern)],
                ),
            );
        }
        if changed {
            cx.notify();
        }
    }

    fn on_workspace_event(&mut self, event: WorkspaceEvent, cx: &mut Context<Self>) {
        self.sync(cx);
        if let Some(id) = self.ai.context_terminal() {
            if !self.tabs.iter().any(|tab| tab.id == id) {
                self.ai.set_context_terminal(None);
            }
        }
        if let Some(tab) = self
            .active
            .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
        {
            if tab.status.is_connected() {
                self.clear_connecting_notice();
            }
        }
        match event {
            WorkspaceEvent::Notice { level, message } => {
                self.set_notice(level, message);
            }
            WorkspaceEvent::Dirty(id) => {
                let automation_terminal = self.automation_run.as_ref().map(|run| run.terminal);
                if automation_terminal == Some(id) {
                    if let Some(text) = self.workspace.history_text(id) {
                        self.automation.update_terminal(id, text);
                    }
                }
                if self.base64_target == Some(id) && self.base64_capturing {
                    self.base64_last_output = Some(Instant::now());
                    // The shell prompt is the authoritative completion signal.
                    // Avoid spawning a timer per output event: a 300 MB
                    // transfer generates thousands of timers and can stall
                    // the UI. One watchdog below handles the idle fallback.
                    self.finish_base64_on_prompt(id, cx);
                }
                if self.active == Some(id) {
                    self.terminal.update(cx, |_, cx| cx.notify());
                }
            }
            WorkspaceEvent::CommandSubmitted(id) => {
                self.on_base64_command_submitted(id, cx);
                cx.notify();
            }
            WorkspaceEvent::CommandResolved(id) => {
                let profile = self
                    .workspace
                    .tabs()
                    .into_iter()
                    .find(|tab| tab.id == id)
                    .map(|tab| {
                        let name = if tab.profile_name.trim().is_empty() {
                            tab.title.clone()
                        } else {
                            tab.profile_name.clone()
                        };
                        (tab.profile_id.clone(), name)
                    })
                    .unwrap_or_default();
                for command in self.workspace.take_submitted_commands(id) {
                    self.command_history
                        .record(&command, &profile.0, &profile.1);
                }
                cx.notify();
            }
            WorkspaceEvent::FileSaved { path, .. } => {
                if self.settings.download_ask {
                    self.prompt_move_saved_file(PathBuf::from(path), cx);
                } else if self.settings.download_reveal {
                    reveal_in_file_manager(&path);
                }
            }
            WorkspaceEvent::StatusChanged(id) | WorkspaceEvent::Bell(id) => {
                if self.active == Some(id) {
                    self.terminal.update(cx, |_, cx| cx.notify());
                }
            }
            WorkspaceEvent::TestFinished(result) => {
                if self.test_id == Some(result.id) {
                    self.test_pending = false;
                    self.test_result = Some(result);
                }
            }
            WorkspaceEvent::ZmodemUploadRequested { terminal } => {
                self.pick_zmodem_uploads(terminal, cx);
            }
            WorkspaceEvent::TabsChanged
            | WorkspaceEvent::ActiveChanged(_)
            | WorkspaceEvent::Closed(_) => {}
        }
        cx.notify();
    }

    fn handle_ui_command(&mut self, command: UiCommand, cx: &mut Context<Self>) {
        match command {
            UiCommand::NewSession => self.open_session_dialog(None, cx),
            UiCommand::EditSession(id) => self.open_session_dialog(Some(id), cx),
            UiCommand::OpenPalette => self.open_palette(cx),
            UiCommand::ShowPlugins => {
                self.plugins_panel = true;
                self.refresh_plugins();
            }
            UiCommand::ShowSettings => self.open_settings(cx),
            UiCommand::FocusCompose => {
                self.settings.compose_bar = true;
                self.pending_focus = Some(PendingFocus::Compose);
            }
            UiCommand::Notify { level, message } => self.set_notice(level, message),
            UiCommand::CloseActiveTab => {
                if let Some(id) = self.active {
                    self.workspace.close(id);
                    self.sync(cx);
                }
            }
            UiCommand::ReconnectActive => {
                if let Some(id) = self.active {
                    if let Err(error) = self.workspace.reconnect(id) {
                        self.set_notice(NoticeLevel::Error, error);
                    }
                    self.sync(cx);
                }
            }
            UiCommand::SelectNextTab => {
                self.workspace.select_next();
                self.sync(cx);
            }
            UiCommand::SelectPrevTab => {
                self.workspace.select_previous();
                self.sync(cx);
            }
            UiCommand::CopySelection | UiCommand::Paste => {}
            UiCommand::ToggleAi => {
                self.ai_open = !self.ai_open;
                if self.ai_open {
                    self.ai_follow.set(true);
                    self.ai_jump_target.set(None);
                    self.ai_scroll.scroll_to_bottom();
                    self.pending_focus = Some(PendingFocus::AiInput);
                }
            }
            UiCommand::OpenAiSettings => self.open_ai_config(cx),
            UiCommand::ToggleFtp => self.toggle_ftp(cx),
            UiCommand::ToggleAutomation => self.toggle_automation(cx),
            UiCommand::ToggleCommandHistory => {
                self.history_open = !self.history_open;
                cx.notify();
            }
        }
        cx.notify();
    }

    fn set_notice(&mut self, level: NoticeLevel, message: impl Into<String>) {
        self.notice = Some(NoticeState {
            level,
            message: message.into(),
            at: Instant::now(),
            connecting: false,
        });
    }

    fn set_connecting_notice(&mut self, message: impl Into<String>) {
        self.notice = Some(NoticeState {
            level: NoticeLevel::Info,
            message: message.into(),
            at: Instant::now(),
            connecting: true,
        });
        self.clear_connecting_notice();
    }

    /// Drop the transient "connecting" notice once the active tab is connected.
    /// The check is semantic, so localized messages clear too.
    fn clear_connecting_notice(&mut self) {
        let connected = self
            .active
            .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
            .map(|tab| tab.status.is_connected())
            .unwrap_or(false);
        if connected && self.notice.as_ref().is_some_and(|notice| notice.connecting) {
            self.notice = None;
        }
    }

    fn close_tab_ids(&mut self, ids: Vec<TerminalId>, cx: &mut Context<Self>) {
        for id in ids {
            self.workspace.close(id);
            self.tab_group_of.borrow_mut().remove(&id);
        }
        self.tab_drag_hover.replace(None);
        self.tab_menu = None;
        self.sync(cx);
        cx.notify();
    }

    fn close_tab_group(&mut self, group: &str, cx: &mut Context<Self>) {
        let ids = {
            let assignments = self.tab_group_of.borrow();
            self.tabs
                .iter()
                .filter(|tab| assignments.get(&tab.id).is_some_and(|id| id == group))
                .map(|tab| tab.id)
                .collect::<Vec<_>>()
        };
        self.close_tab_ids(ids, cx);
        self.tab_groups
            .borrow_mut()
            .retain(|state| state.id != group);
        self.collapsed_tab_groups.borrow_mut().remove(group);
        self.tab_group_menu = None;
        self.sync(cx);
        cx.notify();
    }

    fn close_tab_side(&mut self, right: bool, cx: &mut Context<Self>) {
        let Some(id) = self.tab_menu else {
            return;
        };
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let ids = if right {
            self.tabs[index + 1..]
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>()
        } else {
            self.tabs[..index]
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>()
        };
        self.close_tab_ids(ids, cx);
    }

    fn close_all_tabs(&mut self, cx: &mut Context<Self>) {
        let ids = self.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>();
        self.close_tab_ids(ids, cx);
    }

    fn open_tab_group_dialog_for_tab(&mut self, tab_id: TerminalId, cx: &mut Context<Self>) {
        self.tab_menu = None;
        self.open_tab_group_dialog(cx);
        self.tab_group_pending = Some(tab_id);
    }

    fn open_tab_group_dialog(&mut self, cx: &mut Context<Self>) {
        self.tab_group_pending = None;
        let theme = self.theme.clone();
        let name = Self::make_input(
            &theme,
            "分组名称（可用 Parent/Child 创建子分组）",
            false,
            cx,
        );
        self.tab_group_form = Some(TabGroupForm { name, error: None });
        self.pending_focus = Some(PendingFocus::TabGroupName);
        cx.notify();
    }

    fn save_tab_group(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.tab_group_form.as_ref() else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            let error = self.tr("Group name cannot be empty.");
            if let Some(form) = &mut self.tab_group_form {
                form.error = Some(error);
            }
            cx.notify();
            return;
        }
        if self
            .tab_groups
            .borrow()
            .iter()
            .any(|group| group.name == name)
        {
            let error = self.tr("A group with that name already exists.");
            if let Some(form) = &mut self.tab_group_form {
                form.error = Some(error);
            }
            cx.notify();
            return;
        }
        let index = self.next_tab_group.get();
        self.next_tab_group.set(index + 1);
        let group_id = format!("tab-group-{index}");
        self.tab_groups.borrow_mut().push(TabGroupState {
            id: group_id.clone(),
            name: name.clone(),
        });
        if let Some(tab_id) = self.tab_group_pending.take() {
            self.tab_group_of
                .borrow_mut()
                .insert(tab_id, group_id.clone());
            self.collapsed_tab_groups.borrow_mut().remove(&group_id);
        }
        self.tab_group_form = None;
        self.set_notice(
            NoticeLevel::Info,
            self.tr_args("Tab group created: {name}", &[("name", name)]),
        );
        cx.notify();
    }

    fn render_tab_group_dialog(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(form) = self.tab_group_form.as_ref() else {
            return div();
        };
        div()
            .w(px(360.))
            .p_4()
            .rounded_lg()
            .flex()
            .flex_col()
            .gap_3()
            .bg(rgbc(theme.panel))
            .border_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.foreground))
                    .child(self.tr("New tab group")),
            )
            .child(
                div()
                    .h(px(34.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" {
                            this.save_tab_group(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(form.name.clone()),
            )
            .when_some(form.error.clone(), |panel, error| {
                panel.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgbc(theme.danger))
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(secondary_button(self.tr("Cancel"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.tab_group_form = None;
                            this.tab_group_pending = None;
                            cx.notify();
                        }),
                    ))
                    .child(primary_button(self.tr("Create"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.save_tab_group(cx)),
                    )),
            )
    }

    fn assign_tab_to_group(
        &mut self,
        tab_id: TerminalId,
        group: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match group {
            Some(group) => {
                if !self
                    .tab_groups
                    .borrow()
                    .iter()
                    .any(|state| state.id == group)
                {
                    return;
                }
                self.tab_group_of.borrow_mut().insert(tab_id, group.clone());
                self.collapsed_tab_groups.borrow_mut().remove(&group);
                let last = {
                    let assigned = self.tab_group_of.borrow();
                    self.tabs
                        .iter()
                        .rev()
                        .find(|entry| entry.id != tab_id && assigned.get(&entry.id) == Some(&group))
                        .map(|entry| entry.id)
                };
                if let Some(last) = last {
                    self.workspace.move_tab(tab_id, last, true);
                }
            }
            None => {
                self.tab_group_of.borrow_mut().remove(&tab_id);
            }
        }
        self.sync(cx);
        cx.notify();
    }

    fn toggle_tab_group(&mut self, group: &str, cx: &mut Context<Self>) {
        {
            let mut collapsed = self.collapsed_tab_groups.borrow_mut();
            if !collapsed.remove(group) {
                collapsed.insert(group.to_string());
            }
        }
        cx.notify();
    }

    fn toggle_ftp(&mut self, cx: &mut Context<Self>) {
        if self.ftp_open {
            self.ftp_open = false;
            self.ftp_snapshot = None;
            cx.notify();
            return;
        }
        let Some(profile_id) = self
            .active
            .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
            .map(|tab| tab.profile_id.clone())
        else {
            self.set_notice(
                NoticeLevel::Warning,
                self.tr("Open a terminal session before using file transfer."),
            );
            return;
        };
        self.ftp_profile = Some(profile_id.clone());
        match self.ftp.connect(&profile_id) {
            Ok(()) => {
                self.ftp_open = true;
                self.ftp_snapshot = self.ftp.snapshot(&profile_id);
                self.refresh_ftp_snapshot(cx);
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error),
        }
        cx.notify();
    }

    fn on_ftp_event(&mut self, event: FtpEvent, cx: &mut Context<Self>) {
        match event {
            FtpEvent::Changed { profile_id } => {
                if self.ftp_open
                    && (profile_id == "*"
                        || self.ftp_profile.as_deref() == Some(profile_id.as_str()))
                {
                    self.refresh_ftp_snapshot(cx);
                }
            }
            FtpEvent::Downloaded { profile_id, paths } => {
                if self.settings.download_reveal {
                    if let Some(path) = paths.first() {
                        reveal_in_file_manager(path);
                    }
                }
                if self.ftp_open
                    && (profile_id == "*"
                        || self.ftp_profile.as_deref() == Some(profile_id.as_str()))
                {
                    self.refresh_ftp_snapshot(cx);
                }
            }
            FtpEvent::Notice { level, message } => self.set_notice(level, message),
        }
        cx.notify();
    }

    fn refresh_ftp_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some(profile_id) = self.ftp_profile.clone() else {
            return;
        };
        let Some(snapshot) = self.ftp.snapshot(&profile_id) else {
            return;
        };
        self.ftp_snapshot = Some(snapshot.clone());
        self.ftp_remote_input.update(cx, |input, cx| {
            input.set_value(snapshot.remote_path.clone(), cx)
        });
        self.ftp_local_input.update(cx, |input, cx| {
            input.set_value(snapshot.local_path.clone(), cx)
        });
        let remote_paths = snapshot
            .remote_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<HashSet<_>>();
        let local_paths = snapshot
            .local_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<HashSet<_>>();
        self.ftp_remote_selected
            .retain(|selected| remote_paths.contains(selected.as_str()));
        self.ftp_local_selected
            .retain(|selected| local_paths.contains(selected.as_str()));
    }

    fn open_session_dialog_in_group(&mut self, group: &str, cx: &mut Context<Self>) {
        self.open_session_dialog(None, cx);
        if let Some(form) = &self.session_form {
            form.group
                .update(cx, |input, cx| input.set_value(group.to_string(), cx));
        }
        cx.notify();
    }

    fn open_group_dialog_with_parent(&mut self, parent: &str, cx: &mut Context<Self>) {
        self.open_group_dialog(cx);
        let name = format!("{parent}/");
        if let Some(form) = &self.group_form {
            form.name.update(cx, |input, cx| input.set_value(name, cx));
        }
        cx.notify();
    }

    fn open_group_dialog(&mut self, cx: &mut Context<Self>) {
        let theme = self.theme.clone();
        let name = Self::make_input(&theme, &self.tr("Group name"), false, cx);
        self.group_form = Some(GroupForm {
            name,
            editing: None,
            error: None,
        });
        self.pending_focus = Some(PendingFocus::GroupName);
        self.session_menu = None;
        self.group_menu = None;
        cx.notify();
    }

    fn open_rename_group_dialog(&mut self, group: &str, cx: &mut Context<Self>) {
        let theme = self.theme.clone();
        let name = Self::make_input(&theme, &self.tr("Group name"), false, cx);
        name.update(cx, |input, cx| input.set_value(group.to_string(), cx));
        self.group_form = Some(GroupForm {
            name,
            editing: Some(group.to_string()),
            error: None,
        });
        self.pending_focus = Some(PendingFocus::GroupName);
        self.session_menu = None;
        self.group_menu = None;
        cx.notify();
    }

    fn save_group(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.group_form.as_ref() else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_string();
        let editing = form.editing.clone();
        if name.is_empty() {
            let error = self.tr("Group name cannot be empty.");
            if let Some(form) = &mut self.group_form {
                form.error = Some(error);
            }
            cx.notify();
            return;
        }
        if let Some(old) = editing.clone() {
            if let Err(error) = self.sessions.rename_group(&old, &name) {
                if let Some(form) = &mut self.group_form {
                    form.error = Some(error);
                }
                cx.notify();
                return;
            }
            {
                let mut collapsed = self.collapsed_groups.borrow_mut();
                if collapsed.remove(&old) {
                    collapsed.insert(name.clone());
                }
            }
            self.group_form = None;
            self.sync(cx);
            self.set_notice(
                NoticeLevel::Info,
                self.tr_args("Group renamed to {name}", &[("name", name)]),
            );
            cx.notify();
            return;
        }
        if let Err(error) = self.sessions.create_group(&name) {
            if let Some(form) = &mut self.group_form {
                form.error = Some(error);
            }
            cx.notify();
            return;
        }
        self.group_form = None;
        self.sync(cx);
        self.set_notice(
            NoticeLevel::Info,
            self.tr_args("Group created: {name}", &[("name", name)]),
        );
        cx.notify();
    }

    fn open_tab_rename_dialog(&mut self, tab_id: TerminalId, cx: &mut Context<Self>) {
        let title = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.title.clone())
            .unwrap_or_default();
        if title.is_empty() {
            return;
        }
        let theme = self.theme.clone();
        let name = Self::make_input(&theme, &title, false, cx);
        name.update(cx, |input, cx| input.set_value(title, cx));
        self.tab_rename = Some(TabRenameForm {
            tab_id,
            name,
            error: None,
        });
        self.pending_focus = Some(PendingFocus::TabRename);
        self.tab_menu = None;
        cx.notify();
    }

    fn save_tab_rename(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.tab_rename.as_ref() else {
            return;
        };
        let value = form.name.read(cx).value().trim().to_string();
        if value.is_empty() {
            let error = self.tr("Tab name cannot be empty.");
            if let Some(form) = &mut self.tab_rename {
                form.error = Some(error);
            }
            cx.notify();
            return;
        }
        let tab_id = form.tab_id;
        self.tab_titles.borrow_mut().insert(tab_id, value);
        self.tab_rename = None;
        self.sync(cx);
        cx.notify();
    }

    fn render_tab_rename_dialog(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(form) = self.tab_rename.as_ref() else {
            return div();
        };
        div()
            .w(px(360.))
            .p_4()
            .rounded_lg()
            .flex()
            .flex_col()
            .gap_3()
            .bg(rgbc(theme.panel))
            .border_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.foreground))
                    .child(self.tr("Rename tab")),
            )
            .child(
                div()
                    .h(px(34.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" {
                            this.save_tab_rename(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(form.name.clone()),
            )
            .when_some(form.error.clone(), |panel, error| {
                panel.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgbc(theme.danger))
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(secondary_button(self.tr("Cancel"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.tab_rename = None;
                            cx.notify();
                        }),
                    ))
                    .child(primary_button(self.tr("Save"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.save_tab_rename(cx)),
                    )),
            )
    }

    fn render_group_dialog(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(form) = self.group_form.as_ref() else {
            return div();
        };
        div()
            .w(px(360.))
            .p_4()
            .rounded_lg()
            .flex()
            .flex_col()
            .gap_3()
            .bg(rgbc(theme.panel))
            .border_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.foreground))
                    .child(self.tr(if form.editing.is_some() {
                        "Rename group"
                    } else {
                        "New group"
                    })),
            )
            .child(
                div()
                    .h(px(34.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" {
                            this.save_group(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(form.name.clone()),
            )
            .when_some(form.error.clone(), |panel, error| {
                panel.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgbc(theme.danger))
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(secondary_button(self.tr("Cancel"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.group_form = None;
                            cx.notify();
                        }),
                    ))
                    .child(
                        primary_button(
                            self.tr(if form.editing.is_some() {
                                "Save"
                            } else {
                                "Create"
                            }),
                            theme,
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.save_group(cx)),
                        ),
                    ),
            )
    }

    fn open_session_dialog(&mut self, profile_id: Option<String>, cx: &mut Context<Self>) {
        self.session_menu = None;
        let existing = profile_id.as_ref().and_then(|id| self.sessions.get(id));
        let is_new = existing.is_none();
        let profile = existing.clone().unwrap_or_else(|| SessionProfile::new(""));
        let theme = self.theme.clone();
        let name = Self::make_input(&theme, &self.tr("Production web"), false, cx);
        let host = Self::make_input(&theme, "example.com", false, cx);
        let port = Self::make_input(&theme, "22", false, cx);
        let user = Self::make_input(&theme, "root", false, cx);
        let secret = Self::make_input(
            &theme,
            &self.tr("Leave blank to use the keychain"),
            true,
            cx,
        );
        let key_path = Self::make_input(&theme, "~/.ssh/id_ed25519", false, cx);
        let group = Self::make_input(&theme, "Sessions", false, cx);
        let login_script = cx.new(|cx| {
            ScriptEditor::new(
                rgbc(theme.foreground).into(),
                rgbc(theme.muted).into(),
                rgbc(theme.accent).into(),
                rgbc(theme.danger).into(),
                cx,
            )
        });
        login_script.update(cx, |editor, cx| {
            editor.set_value(profile.login_script.clone(), cx)
        });

        name.update(cx, |input, cx| input.set_value(profile.name.clone(), cx));
        let group_value = if is_new {
            self.tr("Sessions")
        } else {
            profile.group.clone()
        };
        group.update(cx, |input, cx| input.set_value(group_value, cx));
        host.update(cx, |input, cx| input.set_value(profile.host.clone(), cx));
        port.update(cx, |input, cx| {
            input.set_value(profile.port.to_string(), cx)
        });
        user.update(cx, |input, cx| input.set_value(profile.user.clone(), cx));

        let (auth, save_secret, key) = match &profile.auth {
            AuthKind::Password { save, .. } => (AuthMode::Password, *save, String::new()),
            AuthKind::PublicKey {
                path,
                save_passphrase,
                ..
            } => (AuthMode::PublicKey, *save_passphrase, path.clone()),
            AuthKind::Agent | AuthKind::None => (AuthMode::Password, false, String::new()),
        };
        key_path.update(cx, |input, cx| input.set_value(key, cx));

        self.session_form = Some(SessionForm {
            editing: profile_id,
            name,
            group,
            host,
            port,
            user,
            secret,
            key_path,
            login_script,
            auth,
            save_secret,
            logging: profile.logging,
            error: None,
        });
        self.test_id = None;
        self.test_result = None;
        self.test_pending = false;
        self.pending_focus = Some(PendingFocus::DialogName);
        cx.notify();
    }

    fn close_session_dialog(&mut self, cx: &mut Context<Self>) {
        self.session_form = None;
        self.test_id = None;
        self.test_result = None;
        self.test_pending = false;
        self.pending_focus = Some(PendingFocus::Terminal);
        cx.notify();
    }

    fn pick_zmodem_uploads(&mut self, terminal: TerminalId, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(self.tr("Select files to send with rz").into()),
        });
        cx.spawn(async move |this, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => paths,
                _ => {
                    let _ = this.update(cx, |this, cx| {
                        this.workspace.zmodem_cancel(terminal);
                        cx.notify();
                    });
                    return;
                }
            };
            let paths = paths
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            let _ = this.update(cx, |this, cx| {
                match this.workspace.zmodem_upload(terminal, paths) {
                    Ok(()) => {
                        let message = this.tr("Sending files to remote rz…");
                        this.set_notice(NoticeLevel::Info, message);
                    }
                    Err(error) => this.set_notice(NoticeLevel::Error, error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_private_key(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select a private key".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path = path.to_string_lossy().into_owned();
            let _ = this.update(cx, |this, cx| {
                if let Some(form) = &this.session_form {
                    form.key_path
                        .update(cx, |input, cx| input.set_value(path, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn focus_session_next(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.session_form.as_ref() else {
            return;
        };
        let mut handles = vec![
            form.name.read(cx).focus_handle_only(),
            form.group.read(cx).focus_handle_only(),
            form.host.read(cx).focus_handle_only(),
            form.port.read(cx).focus_handle_only(),
            form.user.read(cx).focus_handle_only(),
        ];
        if form.auth == AuthMode::Password {
            handles.push(form.secret.read(cx).focus_handle_only());
        } else {
            handles.push(form.key_path.read(cx).focus_handle_only());
        }
        handles.push(form.login_script.read(cx).focus_handle(cx));
        let current = handles.iter().position(|handle| handle.is_focused(window));
        let next = match (current, reverse) {
            (Some(index), false) => (index + 1) % handles.len(),
            (Some(index), true) => (index + handles.len() - 1) % handles.len(),
            (None, false) => 0,
            (None, true) => handles.len() - 1,
        };
        window.focus(&handles[next]);
        cx.notify();
    }

    fn submit_session(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.session_form.as_ref() else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_string();
        let host = form.host.read(cx).value().trim().to_string();
        let port_text = form.port.read(cx).value().trim().to_string();
        let user = form.user.read(cx).value().trim().to_string();
        let secret = form.secret.read(cx).value().to_string();
        let key_path = form.key_path.read(cx).value().trim().to_string();
        let login_script = form.login_script.read(cx).value().to_string();
        let auth = form.auth;
        let save_secret = form.save_secret;
        let logging = form.logging;
        let group = form.group.read(cx).value().trim().to_string();
        let editing = form.editing.clone();

        if host.is_empty() {
            let message = self.tr("Host is required.");
            if let Some(form) = &mut self.session_form {
                form.error = Some(message);
            }
            return;
        }
        let port = match port_text.parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                let message = self.tr("Port must be a number between 1 and 65535.");
                if let Some(form) = &mut self.session_form {
                    form.error = Some(message);
                }
                return;
            }
        };
        if auth == AuthMode::PublicKey && key_path.is_empty() {
            let message = self.tr("Choose a private key file.");
            if let Some(form) = &mut self.session_form {
                form.error = Some(message);
            }
            return;
        }

        let existing = editing.as_ref().and_then(|id| self.sessions.get(id));
        let mut profile = existing.clone().unwrap_or_else(|| SessionProfile::new(""));
        profile.name = if name.is_empty() { host.clone() } else { name };
        profile.host = host;
        profile.port = port;
        profile.user = user;
        profile.group = if group.is_empty() {
            "Sessions".into()
        } else {
            group
        };
        profile.logging = logging;
        profile.login_script = login_script;
        profile.auth = match auth {
            AuthMode::Password => AuthKind::Password {
                save: save_secret,
                secret_id: existing.as_ref().and_then(|profile| match &profile.auth {
                    AuthKind::Password { secret_id, .. } => secret_id.clone(),
                    _ => None,
                }),
            },
            AuthMode::PublicKey => AuthKind::PublicKey {
                path: key_path,
                save_passphrase: save_secret,
                secret_id: existing.as_ref().and_then(|profile| match &profile.auth {
                    AuthKind::PublicKey { secret_id, .. } => secret_id.clone(),
                    _ => None,
                }),
            },
        };

        if let Err(error) = self.sessions.save(profile.clone()) {
            if let Some(form) = &mut self.session_form {
                form.error = Some(error);
            }
            return;
        }

        if save_secret && !secret.is_empty() {
            let result = match auth {
                AuthMode::Password => self.sessions.store_password(&profile, &secret),
                AuthMode::PublicKey => self.sessions.store_passphrase(&profile, &secret),
            };
            if let Err(error) = result {
                self.set_notice(
                    NoticeLevel::Warning,
                    self.tr_args("Secret was not saved: {error}", &[("error", error)]),
                );
            }
        }

        let credential = if !secret.is_empty() {
            Some(secret)
        } else {
            match auth {
                AuthMode::Password => self.sessions.password(&profile),
                AuthMode::PublicKey => self.sessions.passphrase(&profile),
            }
        };
        if auth == AuthMode::Password && credential.is_none() {
            let message = self.tr("This session needs a password.");
            if let Some(form) = &mut self.session_form {
                form.error = Some(message);
            }
            return;
        }

        match self.workspace.open(OpenRequest {
            profile: profile.clone(),
            credential,
            cols: 80,
            rows: 24,
        }) {
            Ok(id) => {
                self.session_form = None;
                self.pending_focus = Some(PendingFocus::Terminal);
                self.sync(cx);
                self.set_connecting_notice(self.tr_args(
                    "Connecting to {endpoint}…",
                    &[("endpoint", profile.endpoint())],
                ));
                let _ = id;
            }
            Err(error) => {
                if let Some(form) = &mut self.session_form {
                    form.error = Some(error.clone());
                }
                self.set_notice(NoticeLevel::Error, error);
            }
        }
        cx.notify();
    }

    fn session_test_request(&self, cx: &Context<Self>) -> std::result::Result<OpenRequest, String> {
        let Some(form) = self.session_form.as_ref() else {
            return Err("No session form is open.".into());
        };
        let name = form.name.read(cx).value().trim().to_string();
        let host = form.host.read(cx).value().trim().to_string();
        let port_text = form.port.read(cx).value().trim().to_string();
        let user = form.user.read(cx).value().trim().to_string();
        let secret = form.secret.read(cx).value().to_string();
        let key_path = form.key_path.read(cx).value().trim().to_string();
        let auth = form.auth;
        let save_secret = form.save_secret;
        let logging = form.logging;
        let group = form.group.read(cx).value().trim().to_string();
        let editing = form.editing.clone();

        if host.is_empty() {
            return Err("Host is required.".into());
        }
        let port = port_text
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or_else(|| "Port must be a number between 1 and 65535.".to_string())?;
        if auth == AuthMode::PublicKey && key_path.is_empty() {
            return Err("Choose a private key file.".into());
        }

        let existing = editing.as_ref().and_then(|id| self.sessions.get(id));
        let mut profile = existing
            .clone()
            .unwrap_or_else(|| SessionProfile::new(if name.is_empty() { &host } else { &name }));
        profile.name = if name.is_empty() { host.clone() } else { name };
        profile.host = host;
        profile.port = port;
        profile.user = user;
        profile.group = if group.is_empty() {
            "Sessions".into()
        } else {
            group
        };
        profile.logging = logging;
        profile.auth = match auth {
            AuthMode::Password => AuthKind::Password {
                save: save_secret,
                secret_id: existing
                    .as_ref()
                    .and_then(|profile| match &profile.auth {
                        AuthKind::Password { secret_id, .. } => secret_id.clone(),
                        _ => None,
                    })
                    .or_else(|| Some(format!("session:{}:password", profile.id))),
            },
            AuthMode::PublicKey => AuthKind::PublicKey {
                path: key_path,
                save_passphrase: save_secret,
                secret_id: existing.as_ref().and_then(|profile| match &profile.auth {
                    AuthKind::PublicKey { secret_id, .. } => secret_id.clone(),
                    _ => None,
                }),
            },
        };
        let credential = if secret.is_empty() {
            match auth {
                AuthMode::Password => self.sessions.password(&profile),
                AuthMode::PublicKey => self.sessions.passphrase(&profile),
            }
        } else {
            Some(secret)
        };
        if auth == AuthMode::Password && credential.is_none() {
            return Err("Enter a password to test this session.".into());
        }
        Ok(OpenRequest {
            profile,
            credential,
            cols: 80,
            rows: 24,
        })
    }

    fn test_session(&mut self, cx: &mut Context<Self>) {
        if self.test_pending {
            return;
        }
        let request = match self.session_test_request(cx) {
            Ok(request) => request,
            Err(error) => {
                let message = self.tr(&error);
                if let Some(form) = &mut self.session_form {
                    form.error = Some(message);
                }
                cx.notify();
                return;
            }
        };
        match self.workspace.test_connection(request) {
            Ok(id) => {
                self.test_id = Some(id);
                self.test_result = None;
                self.test_pending = true;
                if let Some(form) = &mut self.session_form {
                    form.error = None;
                }
            }
            Err(error) => {
                let message = self.tr(&error);
                if let Some(form) = &mut self.session_form {
                    form.error = Some(message);
                }
            }
        }
        cx.notify();
    }

    fn connect_profile(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        force_new: bool,
    ) {
        self.session_menu = None;
        if !force_new {
            if let Some(tab) = self.tabs.iter().find(|tab| tab.profile_id == profile_id) {
                self.workspace.select(tab.id);
                self.pending_focus = Some(PendingFocus::Terminal);
                self.sync(cx);
                cx.notify();
                return;
            }
        }
        let Some(profile) = self.sessions.get(&profile_id) else {
            self.set_notice(NoticeLevel::Error, self.tr("Session no longer exists."));
            return;
        };
        let credential = match &profile.auth {
            AuthKind::Password { .. } => self.sessions.password(&profile),
            AuthKind::PublicKey { .. } => self.sessions.passphrase(&profile),
            _ => None,
        };
        if matches!(profile.auth, AuthKind::Password { .. }) && credential.is_none() {
            self.open_session_dialog(Some(profile_id), cx);
            let message = self.tr("Enter the password for this session.");
            if let Some(form) = &mut self.session_form {
                form.error = Some(message);
            }
            self.pending_focus = Some(PendingFocus::DialogSecret);
            cx.notify();
            return;
        }
        let opened_id = profile_id.clone();
        match self.workspace.open(OpenRequest {
            profile,
            credential,
            cols: 80,
            rows: 24,
        }) {
            Ok(_) => {
                self.last_session_open
                    .replace(Some((opened_id, Instant::now())));
                self.pending_focus = Some(PendingFocus::Terminal);
                self.sync(cx);
                self.set_connecting_notice(self.tr("Connecting…"));
            }
            Err(error) => {
                self.set_notice(NoticeLevel::Error, error);
            }
        }
        let _ = window;
        cx.notify();
    }

    fn filtered_sessions(&self, cx: &Context<Self>) -> Vec<SessionProfile> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let mut sessions = self.sessions.list();
        if !query.is_empty() {
            sessions.retain(|profile| {
                profile.name.to_lowercase().contains(&query)
                    || profile.host.to_lowercase().contains(&query)
                    || profile.user.to_lowercase().contains(&query)
                    || profile
                        .tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&query))
            });
        }
        sessions
    }

    fn connect_first_filtered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(profile) = self.filtered_sessions(cx).first() {
            let id = profile.id.clone();
            self.connect_profile(id, window, cx, false);
        }
    }

    fn send_compose(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active else {
            return;
        };
        let text = self.compose.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.workspace.write(id, text.as_bytes());
        self.workspace.write(id, b"\r");
        self.compose.update(cx, |input, cx| input.clear(cx));
        self.pending_focus = Some(PendingFocus::Compose);
        cx.notify();
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        let theme_id = if self.settings.theme.is_empty() {
            self.themes.active_id().to_string()
        } else {
            self.settings.theme.clone()
        };
        let download_dir = Self::make_input(&self.theme, &self.tr("Downloads folder"), false, cx);
        download_dir.update(cx, |input, cx| {
            input.set_value(self.settings.download_dir.clone(), cx)
        });
        let log_retention_input = Self::make_input(&self.theme, "3", false, cx);
        log_retention_input.update(cx, |input, cx| {
            input.set_value(self.settings.log_retention_days.max(1).to_string(), cx)
        });
        let command_history_limit_input = Self::make_input(&self.theme, "200", false, cx);
        command_history_limit_input.update(cx, |input, cx| {
            input.set_value(self.settings.command_history_limit.max(1).to_string(), cx)
        });
        self.settings_form = Some(SettingsForm {
            theme_id,
            language: self.settings.language.clone(),
            font_size: self.settings.font_size,
            scrollback: self.settings.scrollback,
            copy_on_select: self.settings.copy_on_select,
            compose_bar: self.settings.compose_bar,
            logging: self.settings.logging,
            log_retention_days: self.settings.log_retention_days.max(1),
            command_history_limit: self.settings.command_history_limit.max(1),
            log_retention_input,
            command_history_limit_input,
            highlight: self.settings.highlight,
            strict_host_keys: self.settings.host_key_policy == HostKeyPolicy::Strict,
            download_dir,
            download_ask: self.settings.download_ask,
            download_reveal: self.settings.download_reveal,
            error: None,
        });
        cx.notify();
    }

    fn pick_settings_download_dir(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(self.tr("Choose download folder").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                if let Some(form) = &mut app.settings_form {
                    form.download_dir.update(cx, |input, cx| {
                        input.set_value(path.to_string_lossy().into_owned(), cx)
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_theme(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.settings_form {
            form.theme_id = id.clone();
        }
        if !self.themes.set_active(&id) {
            if let Some(form) = &mut self.settings_form {
                form.error = Some(format!("Unknown theme `{id}`."));
            }
            return;
        }
        let mut settings = self.settings.clone();
        settings.theme = id;
        if let Err(error) = self.sessions.save_settings(settings.clone()) {
            if let Some(form) = &mut self.settings_form {
                form.error = Some(error);
            }
            cx.notify();
            return;
        }
        self.settings = settings.clone();
        self.theme = self.themes.active();
        self.terminal
            .update(cx, |view, cx| view.set_settings(settings, cx));
        if let Some(form) = &mut self.settings_form {
            form.error = None;
        }
        cx.notify();
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.settings_form.as_ref() else {
            return;
        };
        let mut settings = self.settings.clone();
        settings.theme = form.theme_id.clone();
        settings.language = form.language.clone();
        settings.font_size = form.font_size.clamp(9.0, 28.0);
        settings.scrollback = form.scrollback.clamp(500, 200_000);
        settings.copy_on_select = form.copy_on_select;
        settings.compose_bar = form.compose_bar;
        settings.logging = form.logging;
        settings.log_retention_days = form
            .log_retention_input
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(form.log_retention_days)
            .clamp(1, 365);
        settings.command_history_limit = form
            .command_history_limit_input
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or(form.command_history_limit)
            .clamp(1, 100_000);
        settings.highlight = form.highlight;
        settings.download_dir = form.download_dir.read(cx).value().trim().to_string();
        settings.download_ask = form.download_ask;
        settings.download_reveal = form.download_reveal;
        settings.host_key_policy = if form.strict_host_keys {
            HostKeyPolicy::Strict
        } else {
            HostKeyPolicy::AcceptNew
        };
        if let Err(error) = self.sessions.save_settings(settings.clone()) {
            if let Some(form) = &mut self.settings_form {
                form.error = Some(error);
            }
            return;
        }
        self.settings = settings.clone();
        self.themes.set_active(&settings.theme);
        self.theme = self.themes.active();
        if let Err(error) = self.i18n.set_locale(&settings.language) {
            if let Some(form) = &mut self.settings_form {
                form.error = Some(error);
            }
        }
        let window_title = self.tr("Xcord — plugin-first SSH");
        window.set_window_title(&window_title);
        let search_placeholder = self.tr("Search sessions");
        self.search.update(cx, |input, cx| {
            input.set_placeholder(search_placeholder, cx)
        });
        let compose_placeholder = self.tr("Send a command to the active session…");
        self.compose.update(cx, |input, cx| {
            input.set_placeholder(compose_placeholder, cx)
        });
        let ai_placeholder = self.tr("Ask about this session…");
        self.ai_input
            .update(cx, |input, cx| input.set_placeholder(ai_placeholder, cx));
        self.terminal
            .update(cx, |view, cx| view.set_settings(settings, cx));
        self.settings_form = None;
        self.set_notice(
            NoticeLevel::Success,
            self.tr("Settings saved. Reload plugins to apply logging/highlighter changes."),
        );
        cx.notify();
    }

    fn open_ai_config(&mut self, cx: &mut Context<Self>) {
        let settings = self.sessions.settings();
        let theme = self.theme.clone();
        let base_url = Self::make_input(&theme, "https://api.deepseek.com/v1", false, cx);
        let model = Self::make_input(&theme, "deepseek-chat", false, cx);
        let api_key = Self::make_input(
            &theme,
            &self.tr("Leave blank to keep the stored key"),
            true,
            cx,
        );
        base_url.update(cx, |input, cx| {
            input.set_value(settings.ai_base_url.clone(), cx)
        });
        model.update(cx, |input, cx| {
            input.set_value(settings.ai_model.clone(), cx)
        });
        self.ai_config = Some(AiConfigForm {
            base_url,
            model,
            api_key,
            allow_writes: settings.ai_allow_writes,
            include_terminal: settings.ai_include_terminal,
            error: None,
        });
        self.pending_focus = Some(PendingFocus::AiBase);
        cx.notify();
    }

    fn save_ai_config(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.ai_config.as_ref() else {
            return;
        };
        let base_url = form.base_url.read(cx).value().trim().to_string();
        let model = form.model.read(cx).value().trim().to_string();
        let api_key = form.api_key.read(cx).value().to_string();
        let allow_writes = form.allow_writes;
        let include_terminal = form.include_terminal;
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            let message = self.tr("Base URL must start with http:// or https://");
            if let Some(form) = &mut self.ai_config {
                form.error = Some(message);
            }
            return;
        }
        if model.is_empty() {
            let message = self.tr("Model is required.");
            if let Some(form) = &mut self.ai_config {
                form.error = Some(message);
            }
            return;
        }
        let mut settings = self.sessions.settings();
        settings.ai_base_url = base_url;
        settings.ai_model = model;
        settings.ai_allow_writes = allow_writes;
        settings.ai_include_terminal = include_terminal;
        if let Err(error) = self.sessions.save_settings(settings.clone()) {
            if let Some(form) = &mut self.ai_config {
                form.error = Some(error);
            }
            return;
        }
        self.settings = settings;
        if !api_key.trim().is_empty() {
            if let Err(error) = self.sessions.store_ai_api_key(api_key.trim()) {
                if let Some(form) = &mut self.ai_config {
                    form.error = Some(error);
                }
                return;
            }
        }
        self.ai.refresh_key();
        self.ai_config = None;
        self.pending_focus = Some(PendingFocus::AiInput);
        self.set_notice(NoticeLevel::Success, self.tr("AI settings saved."));
        cx.notify();
    }

    fn clear_ai_key(&mut self, cx: &mut Context<Self>) {
        match self.sessions.clear_ai_api_key() {
            Ok(()) => {
                self.ai.refresh_key();
                self.set_notice(NoticeLevel::Success, self.tr("Stored AI API key removed."));
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error),
        }
        cx.notify();
    }

    fn seed_ai_input_history(&mut self, cx: &mut Context<Self>) {
        let prompts = self
            .ai
            .snapshot()
            .messages
            .into_iter()
            .filter(|message| message.role == "You")
            .map(|message| message.text.trim().to_string())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>();
        let mut history = self.ai_input_history.borrow_mut();
        for prompt in prompts {
            if history.last().map(String::as_str) != Some(prompt.as_str()) {
                history.push(prompt);
            }
        }
        history.truncate(200);
        self.ai_input_history_index.set(None);
        self.ai_input_draft.borrow_mut().clear();
        cx.notify();
    }

    fn remember_ai_input(&self, prompt: &str) {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return;
        }
        let mut history = self.ai_input_history.borrow_mut();
        if history.last().map(String::as_str) != Some(prompt) {
            history.push(prompt.to_string());
            if history.len() > 200 {
                history.remove(0);
            }
        }
        self.ai_input_history_index.set(None);
        self.ai_input_draft.borrow_mut().clear();
    }

    fn browse_ai_history(&mut self, direction: i32, cx: &mut Context<Self>) {
        let history = self.ai_input_history.borrow();
        if history.is_empty() {
            return;
        }
        let current = self.ai_input_history_index.get();
        let next = if direction < 0 {
            match current {
                Some(index) => Some(index.saturating_sub(1)),
                None => {
                    let draft = self.ai_input.read(cx).value().to_string();
                    self.ai_input_draft.replace(draft);
                    Some(history.len() - 1)
                }
            }
        } else {
            current.and_then(|index| (index + 1 < history.len()).then_some(index + 1))
        };
        let value = match next {
            Some(index) => history[index].clone(),
            None => {
                let draft = self.ai_input_draft.borrow().clone();
                draft
            }
        };
        drop(history);
        self.ai_input_history_index.set(next);
        self.ai_input
            .update(cx, |input, cx| input.set_value(value, cx));
        self.pending_focus = Some(PendingFocus::AiInput);
        cx.notify();
    }

    fn send_ai(&mut self, cx: &mut Context<Self>) {
        let prompt = self.ai_input.read(cx).value().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        self.ai_follow.set(true);
        self.ai_jump_target.set(None);
        self.ai_scroll.scroll_to_bottom();
        match self.ai.send(&prompt) {
            Ok(()) => {
                self.remember_ai_input(&prompt);
                self.ai_input
                    .update(cx, |input, cx| input.set_value("", cx));
                self.pending_focus = Some(PendingFocus::AiInput);
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error),
        }
        cx.notify();
    }

    fn send_ai_prompt(&mut self, prompt: &str, cx: &mut Context<Self>) {
        self.ai_follow.set(true);
        self.ai_jump_target.set(None);
        self.ai_scroll.scroll_to_bottom();
        if let Err(error) = self.ai.send(prompt) {
            self.set_notice(NoticeLevel::Error, error);
        }
        self.pending_focus = Some(PendingFocus::AiInput);
        cx.notify();
    }

    fn toggle_ai_include_terminal(&mut self, cx: &mut Context<Self>) {
        let mut settings = self.sessions.settings();
        settings.ai_include_terminal = !settings.ai_include_terminal;
        if let Err(error) = self.sessions.save_settings(settings.clone()) {
            self.set_notice(NoticeLevel::Error, error);
        } else {
            self.settings = settings;
        }
        cx.notify();
    }

    fn toggle_ai_allow_writes(&mut self, cx: &mut Context<Self>) {
        let mut settings = self.sessions.settings();
        settings.ai_allow_writes = !settings.ai_allow_writes;
        if let Err(error) = self.sessions.save_settings(settings.clone()) {
            self.set_notice(NoticeLevel::Error, error);
        } else {
            self.settings = settings;
        }
        cx.notify();
    }

    fn render_ai_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let snapshot: AiSnapshot = self.ai.snapshot();
        let ai_input_lines = self.ai_input.read(cx).value().lines().count().max(10);
        let ai_input_height = (ai_input_lines as f32 * 22.0 + 12.0).clamp(232.0, 360.0);
        let message_count = snapshot.messages.len();
        let char_count = snapshot
            .messages
            .iter()
            .map(|message| message.text.len())
            .sum::<usize>();
        if message_count == 0 {
            self.ai_follow.set(true);
            self.ai_jump_target.set(None);
        }
        let changed =
            message_count != self.ai_last_messages.get() || char_count != self.ai_last_chars.get();
        self.ai_last_messages.set(message_count);
        self.ai_last_chars.set(char_count);
        if changed && self.ai_follow.get() {
            self.ai_jump_target.set(None);
            self.ai_scroll.scroll_to_bottom();
        }
        let transcript = snapshot
            .messages
            .iter()
            .map(|message| format!("{}:\n{}\n", message.role, message.text))
            .collect::<Vec<_>>()
            .join("\n");
        let mut entities = self.ai_text_entities.borrow_mut();
        while entities.len() < snapshot.messages.len() {
            let index = entities.len();
            let message = &snapshot.messages[index];
            let (color, size) = if message.role.starts_with("Tool") {
                (rgbc(theme.muted), 10.0)
            } else {
                (rgbc(theme.foreground), 12.0)
            };
            let entity = cx.new(|cx| {
                SelectableText::new(
                    index,
                    self.ai_selection_owner.clone(),
                    message.text.clone(),
                    color,
                    size,
                    rgba(theme.accent, 0.28),
                    cx,
                )
            });
            entities.push(entity);
        }
        if entities.len() > snapshot.messages.len() {
            entities.truncate(snapshot.messages.len());
            self.ai_selection_owner.set(None);
        }
        for (index, message) in snapshot.messages.iter().enumerate() {
            let (color, size) = if message.role.starts_with("Tool") {
                (rgbc(theme.muted), 10.0)
            } else {
                (rgbc(theme.foreground), 12.0)
            };
            entities[index].update(cx, |text, cx| {
                text.set_style(color, size, cx);
                text.set_text(message.text.clone(), cx);
            });
        }
        let text_entities = entities.clone();
        drop(entities);

        let mut markdown_views_ref_guard = self.ai_markdown_views.borrow_mut();
        let markdown_views = &mut *markdown_views_ref_guard;
        while markdown_views.len() < snapshot.messages.len() {
            let index = markdown_views.len();
            markdown_views.push(crate::markdown::MarkdownView::new(
                100_000 + index * 10_000,
                self.ai_selection_owner.clone(),
                theme.clone(),
            ));
        }
        if markdown_views.len() > snapshot.messages.len() {
            markdown_views.truncate(snapshot.messages.len());
        }
        for (index, message) in snapshot.messages.iter().enumerate() {
            if message.role != "AI" || message.role.starts_with("Tool") {
                continue;
            }
            markdown_views[index].set_content(
                message.text.clone(),
                theme.clone(),
                11.5,
                snapshot.streaming,
                cx,
            );
        }
        drop(markdown_views_ref_guard);
        let markdown_views = self.ai_markdown_views.borrow();

        let mut messages = div()
            .id("ai-messages")
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .track_scroll(&self.ai_scroll)
            .on_scroll_wheel(cx.listener(|this, _event, _, cx| {
                this.ai_follow.set(false);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let mut changed = this.ai_selected_message.take().is_some();
                    changed |= this.ai_selection_owner.replace(None).is_some();
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.ai_selected_message.set(None);
                    this.ai_menu_open.set(true);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .overflow_y_scroll()
            .px_3()
            .py_3();

        if snapshot.messages.is_empty() {
            messages = messages
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgbc(theme.muted))
                        .child(self.tr("Ask the copilot to inspect a session, explain output, or run a fix with tools.")),
                )
                .child(
                    secondary_button(self.tr("Explain this terminal"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.send_ai_prompt(
                                "Explain what the active terminal is showing and what I should do next.",
                                cx,
                            )
                        }),
                    ),
                )
                .child(
                    secondary_button(self.tr("Why did the last command fail?"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.send_ai_prompt(
                                "Look at the recent terminal output and explain why the last command failed.",
                                cx,
                            )
                        }),
                    ),
                )
                .child(
                    secondary_button(self.tr("Summarize open tabs"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.send_ai_prompt(
                                "Summarize the open tabs and their connection status.",
                                cx,
                            )
                        }),
                    ),
                );
        } else {
            let copy_label = self.tr("Copy");
            for (index, message) in snapshot.messages.iter().enumerate() {
                messages = messages.child(render_ai_message(
                    index,
                    message,
                    theme,
                    &copy_label,
                    self.ai_selected_message.get() == Some(index),
                    text_entities[index].clone(),
                    (message.role == "AI" && !message.role.starts_with("Tool"))
                        .then(|| &markdown_views[index]),
                    cx,
                ));
            }
        }

        let stopping_label = self.tr("Stopping AI…");
        if snapshot.streaming {
            messages = messages.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .py_1()
                    .rounded_md()
                    .bg(rgba(theme.accent, 0.10))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(10.5))
                            .text_color(rgbc(theme.accent))
                            .child(if snapshot.status.is_empty() {
                                self.tr("Thinking…")
                            } else {
                                self.ai_status(&snapshot.status)
                            }),
                    )
                    .child(small_button(self.tr("Stop"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.ai.cancel();
                            this.set_notice(NoticeLevel::Info, stopping_label.clone());
                            cx.notify();
                        }),
                    )),
            );
        }
        if let Some(error) = &snapshot.error {
            messages = messages.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgba(theme.danger, 0.12))
                    .border_1()
                    .border_color(rgba(theme.danger, 0.4))
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.danger))
                    .child(error.clone()),
            );
        }

        let mut footer = div()
            .border_t_1()
            .border_color(rgbc(theme.border))
            .p_2()
            .flex()
            .flex_col()
            .gap_2();
        footer = footer
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        checkbox(
                            self.tr("Terminal context"),
                            snapshot.include_terminal,
                            theme,
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.toggle_ai_include_terminal(cx)),
                        ),
                    )
                    .child(
                        checkbox(
                            self.tr(if snapshot.allow_writes {
                                "Writes allowed"
                            } else {
                                "Writes blocked"
                            }),
                            snapshot.allow_writes,
                            theme,
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.toggle_ai_allow_writes(cx)),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .max_w(px(110.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(rgbc(theme.muted))
                            .child(snapshot.model.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let control =
                            event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                        let alt = event.keystroke.modifiers.alt;
                        let shift = event.keystroke.modifiers.shift;
                        if control && event.keystroke.key == "enter" && !crate::ime::is_composing()
                        {
                            this.send_ai(cx);
                            cx.stop_propagation();
                            return;
                        }
                        if !control && !alt && !shift && !crate::ime::is_composing() {
                            let focused =
                                this.ai_input.read(cx).focus_handle(cx).is_focused(window);
                            let has_history = !this.ai_input_history.borrow().is_empty();
                            let (at_top, at_bottom) = {
                                let input = this.ai_input.read(cx);
                                (
                                    input.cursor_line() == 0,
                                    input.cursor_line() + 1 >= input.line_count(),
                                )
                            };
                            if focused && event.keystroke.key == "up" && has_history && at_top {
                                this.browse_ai_history(-1, cx);
                                cx.stop_propagation();
                            } else if focused
                                && event.keystroke.key == "down"
                                && this.ai_input_history_index.get().is_some()
                                && at_bottom
                            {
                                this.browse_ai_history(1, cx);
                                cx.stop_propagation();
                            }
                        }
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .h(px(ai_input_height))
                            .bg(rgbc(theme.background))
                            .border_1()
                            .border_color(rgbc(theme.border))
                            .rounded_md()
                            .child(self.ai_input.clone()),
                    )
                    .child(
                        primary_button(self.tr("Send"), theme)
                            .flex_shrink_0()
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.send_ai(cx)),
                            ),
                    ),
            );

        div()
            .w(px(self.settings.ai_width.clamp(300.0, 760.0)))
            .min_w(px(0.))
            .h_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgbc(theme.panel))
            .border_l_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .h(px(46.))
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(rgbc(theme.border))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgbc(theme.foreground))
                                    .child(self.tr("AI Copilot")),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(if snapshot.has_key {
                                        rgbc(theme.muted)
                                    } else {
                                        rgbc(theme.danger)
                                    })
                                    .child(if snapshot.has_key {
                                        self.tr_args(
                                            "{model} · MCP tools",
                                            &[("model", snapshot.model.clone())],
                                        )
                                    } else {
                                        self.tr("No API key — open settings")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(small_button(self.tr("Copy chat"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener({
                                    let transcript = transcript.clone();
                                    move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            transcript.clone(),
                                        ));
                                    }
                                }),
                            ))
                            .child(small_button(self.tr("New chat"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.new_ai_conversation(cx)),
                            ))
                            .child(small_button(self.tr("History"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.ai_history_open = !this.ai_history_open;
                                    cx.notify();
                                }),
                            ))
                            .child(small_button(self.tr("Settings"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.open_ai_config(cx)),
                            ))
                            .child(
                                div()
                                    .id("ai-close")
                                    .px_2()
                                    .rounded_sm()
                                    .text_size(px(16.))
                                    .text_color(rgbc(theme.muted))
                                    .cursor_pointer()
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.ai_open = false;
                                            cx.notify();
                                        }),
                                    )
                                    .child("×"),
                            ),
                    ),
            )
            .child(self.render_ai_context_bar(&snapshot, cx))
            .child(self.render_ai_context_menu(cx))
            .child(self.render_ai_history(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .child(messages)
                    .child(self.render_ai_rail(&snapshot, cx)),
            )
            .child(footer)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let control =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                if control && event.keystroke.key == "c" {
                    this.copy_ai_selected(cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn copy_ai_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.ai_selected_message.get() {
            let selected_text = self
                .ai_text_entities
                .borrow()
                .get(index)
                .and_then(|entity| entity.read(cx).selected_text());
            if let Some(text) = selected_text {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.ai_menu_open.set(false);
                    cx.notify();
                    return;
                }
            }
        }
        let snapshot = self.ai.snapshot();
        let text = match self.ai_selected_message.get() {
            Some(index) => snapshot
                .messages
                .get(index)
                .map(|message| message.text.clone()),
            None => None,
        }
        .unwrap_or_else(|| {
            snapshot
                .messages
                .iter()
                .map(|message| format!("{}:\n{}\n", message.role, message.text))
                .collect::<Vec<_>>()
                .join("\n")
        });
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.ai_menu_open.set(false);
        cx.notify();
    }

    fn copy_ai_transcript(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.ai.snapshot();
        let text = snapshot
            .messages
            .iter()
            .map(|message| format!("{}:\n{}\n", message.role, message.text))
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.ai_menu_open.set(false);
        cx.notify();
    }

    fn new_ai_conversation(&mut self, cx: &mut Context<Self>) {
        match self.ai.new_conversation() {
            Ok(()) => {
                self.ai_history_open = false;
                self.ai_jump_target.set(None);
                self.pending_focus = Some(PendingFocus::AiInput);
                self.set_notice(NoticeLevel::Info, self.tr("Started a new AI conversation."));
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error),
        }
        cx.notify();
    }

    fn open_ai_conversation(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.ai.open_conversation(id) {
            Ok(()) => {
                self.ai_history_open = false;
                self.ai_jump_target.set(None);
                self.ai_scroll.scroll_to_bottom();
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error),
        }
        cx.notify();
    }

    fn render_ai_history(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if !self.ai_history_open {
            return div().into_any_element();
        }
        let theme = self.theme();
        let snapshot = self.ai.snapshot();
        let mut panel = div()
            .id("ai-history-list")
            .mx_2()
            .mb_1()
            .p_1()
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(220.))
            .overflow_y_scroll()
            .rounded_md()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel_alt));
        if snapshot.conversations.is_empty() {
            panel = panel.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(10.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("No saved conversations yet.")),
            );
        }
        for conversation in snapshot.conversations.iter().take(30) {
            let id = conversation.id.clone();
            panel = panel.child(
                div()
                    .id(SharedString::from(format!(
                        "ai-history-{}",
                        conversation.id
                    )))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgbc(theme.panel)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.open_ai_conversation(&id, cx)),
                    )
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(10.5))
                            .text_color(rgbc(theme.foreground))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(conversation.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(9.))
                            .text_color(rgbc(theme.muted))
                            .child(format!("{}", conversation.message_count)),
                    ),
            );
        }
        panel.into_any_element()
    }

    fn render_ai_context_menu(&self, cx: &mut Context<Self>) -> Div {
        if !self.ai_menu_open.get() {
            return div();
        }
        let theme = self.theme();
        let selected = self.ai_selected_message.get();
        let label = if selected.is_some() {
            self.tr("Selected message")
        } else {
            self.tr("Whole conversation")
        };
        let button = |id: &'static str, label: String, theme: &Theme| {
            div()
                .id(id)
                .h(px(26.))
                .px_2()
                .flex()
                .items_center()
                .rounded_md()
                .border_1()
                .border_color(rgbc(theme.border))
                .bg(rgbc(theme.background))
                .text_size(px(10.))
                .text_color(rgbc(theme.foreground))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel)))
                .child(label)
        };
        div()
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgba(theme.accent, 0.08))
            .border_b_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(rgbc(theme.muted))
                    .child(label),
            )
            .child(button("ai-menu-copy", self.tr("Copy"), theme).on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.copy_ai_selected(cx)),
            ))
            .child(
                button("ai-menu-copy-all", self.tr("Copy chat"), theme).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.copy_ai_transcript(cx)),
                ),
            )
    }

    fn render_ai_rail(&self, snapshot: &AiSnapshot, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let user_indices = snapshot
            .messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.role == "You")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let last_sent = user_indices.last().copied();
        let selected = self.ai_jump_target.get();
        let mut rail = div()
            .w(px(26.))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .py_2()
            .border_l_1()
            .border_color(rgbc(theme.border));

        if let Some(last) = last_sent {
            let users = user_indices.clone();
            rail = rail.child(
                div()
                    .id("ai-jump-previous")
                    .w(px(18.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.accent))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme.accent, 0.18)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let current = this.ai_jump_target.get();
                            let target = match current {
                                None => Some(last),
                                Some(index) => users
                                    .iter()
                                    .position(|candidate| *candidate == index)
                                    .and_then(|position| position.checked_sub(1))
                                    .map(|position| users[position])
                                    .or(Some(index)),
                            };
                            if let Some(target) = target {
                                this.ai_follow.set(false);
                                this.ai_jump_target.set(Some(target));
                                this.ai_scroll.scroll_to_top_of_item(target);
                            }
                            cx.notify();
                        }),
                    )
                    .child("↑"),
            );
        }

        for &index in &user_indices {
            let is_selected = selected == Some(index);
            let is_last = Some(index) == last_sent;
            let size = if is_last { 9.0 } else { 7.0 };
            rail = rail.child(
                div()
                    .id(SharedString::from(format!("ai-jump-{index}")))
                    .w(px(size))
                    .h(px(size))
                    .rounded_full()
                    .bg(if is_selected || (selected.is_none() && is_last) {
                        rgbc(theme.accent)
                    } else {
                        rgbc(theme.border)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme.accent, 0.8)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.ai_follow.set(false);
                            this.ai_jump_target.set(Some(index));
                            this.ai_scroll.scroll_to_top_of_item(index);
                            cx.notify();
                        }),
                    ),
            );
        }

        let users = user_indices.clone();
        rail.child(
            div()
                .id("ai-jump-next")
                .mt_auto()
                .w(px(18.))
                .h(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .text_size(px(12.))
                .text_color(if self.ai_follow.get() {
                    rgbc(theme.accent)
                } else {
                    rgbc(theme.muted)
                })
                .cursor_pointer()
                .hover(|style| style.bg(rgba(theme.accent, 0.18)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        let current = this.ai_jump_target.get();
                        let next = current.and_then(|index| {
                            users
                                .iter()
                                .position(|candidate| *candidate == index)
                                .and_then(|position| users.get(position + 1).copied())
                        });
                        match next {
                            Some(target) => {
                                this.ai_follow.set(false);
                                this.ai_jump_target.set(Some(target));
                                this.ai_scroll.scroll_to_top_of_item(target);
                            }
                            None => {
                                this.ai_follow.set(true);
                                this.ai_jump_target.set(None);
                                this.ai_scroll.scroll_to_bottom();
                            }
                        }
                        cx.notify();
                    }),
                )
                .child("↓"),
        )
    }

    fn render_ai_context_bar(&self, snapshot: &AiSnapshot, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let title = match &snapshot.context_title {
            Some(title) => self.tr_args(
                "Conversation terminal · {title}",
                &[("title", title.clone())],
            ),
            None => self.tr("Conversation terminal"),
        };
        let mut tabs = div()
            .id("ai-context-tabs")
            .flex()
            .gap_1()
            .overflow_x_scroll()
            .pb_1();
        tabs = tabs.child(
            div()
                .id("ai-context-follow")
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(if snapshot.context_follows_active {
                    rgbc(theme.accent)
                } else {
                    rgbc(theme.border)
                })
                .bg(if snapshot.context_follows_active {
                    rgba(theme.accent, 0.18)
                } else {
                    rgba(theme.panel_alt, 0.0)
                })
                .text_size(px(10.))
                .text_color(if snapshot.context_follows_active {
                    rgbc(theme.accent)
                } else {
                    rgbc(theme.muted)
                })
                .cursor_pointer()
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.ai.set_context_terminal(None);
                        cx.notify();
                    }),
                )
                .child(self.tr("Follow active tab")),
        );
        for tab in &self.tabs {
            let id = tab.id;
            let selected = snapshot.context_terminal == Some(id);
            let label = if tab.title.is_empty() {
                format!("#{}", id.raw())
            } else {
                tab.title.clone()
            };
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("ai-context-{}", id.raw())))
                    .px_2()
                    .py_1()
                    .max_w(px(150.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .rounded_md()
                    .border_1()
                    .border_color(if selected {
                        rgbc(theme.accent)
                    } else {
                        rgbc(theme.border)
                    })
                    .bg(if selected {
                        rgba(theme.accent, 0.18)
                    } else {
                        rgba(theme.panel_alt, 0.0)
                    })
                    .text_size(px(10.))
                    .text_color(if selected {
                        rgbc(theme.accent)
                    } else {
                        rgbc(theme.muted)
                    })
                    .cursor_pointer()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            // Manual selection switches the conversation; while
                            // streaming the service cancels first and applies the
                            // switch once the response is stopped.
                            this.ai.set_context_terminal(Some(id));
                            this.workspace.select(id);
                            this.sync(cx);
                            this.pending_focus = Some(PendingFocus::AiInput);
                            cx.notify();
                        }),
                    )
                    .child(label),
            );
        }
        if self.tabs.is_empty() {
            tabs = tabs.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(10.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("No open terminals")),
            );
        }
        div()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgbc(theme.border))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(9.5))
                    .max_w_full()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(rgbc(theme.muted))
                    .child(title),
            )
            .child(tabs)
    }

    fn render_ai_config(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(form) = self.ai_config.as_ref() else {
            return div();
        };
        let has_key = self.ai.snapshot().has_key;
        let mcp = self.mcp.snapshot();
        let bridge = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|dir| dir.to_path_buf()))
            .map(|dir| {
                dir.join(if cfg!(windows) {
                    "xcord-mcp.exe"
                } else {
                    "xcord-mcp"
                })
            })
            .unwrap_or_else(|| "xcord-mcp".into());
        let mcp_config =
            serde_json::to_string_pretty(&serde_json::json!({            "mcpServers": {
                    "xcord": {
                        "command": bridge.to_string_lossy()
                    }
                }
            }))
            .unwrap_or_default();
        let error = form.error.clone();
        let mcp_hint =
            self.tr("MCP speaks JSON-RPC on 127.0.0.1; the bridge reads mcp-token from the config directory.");
        let endpoint = if mcp.running {
            self.tr_args(
                "Endpoint: {url} · token {token}",
                &[("url", mcp.url.clone()), ("token", mask_token(&mcp.token))],
            )
        } else {
            self.tr_args("Endpoint: {url}", &[("url", mcp.url.clone())])
        };

        div()
            .w(px(680.))
            .max_h(px(720.))
            .bg(rgbc(theme.panel_alt))
            .border_1()
            .border_color(rgbc(theme.border))
            .rounded_lg()
            .shadow_lg()
            .p(px(22.))
            .flex()
            .flex_col()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.ai_config = None;
                    cx.notify();
                } else if event.keystroke.key == "enter" {
                    this.save_ai_config(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("AI & MCP")),
                    )
                    .child(
                        div()
                            .id("ai-config-close")
                            .text_size(px(18.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                this.ai_config = None;
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Any OpenAI-compatible endpoint works. The key is stored in Windows Credential Manager.")),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        secondary_button("DeepSeek", theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &this.ai_config {
                                    form.base_url.update(cx, |input, cx| {
                                        input.set_value("https://api.deepseek.com/v1", cx)
                                    });
                                    form.model.update(cx, |input, cx| {
                                        input.set_value("deepseek-chat", cx)
                                    });
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        secondary_button("OpenAI", theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &this.ai_config {
                                    form.base_url.update(cx, |input, cx| {
                                        input.set_value("https://api.openai.com/v1", cx)
                                    });
                                    form.model.update(cx, |input, cx| {
                                        input.set_value("gpt-4o-mini", cx)
                                    });
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        secondary_button("Ollama", theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &this.ai_config {
                                    form.base_url.update(cx, |input, cx| {
                                        input.set_value("http://127.0.0.1:11434/v1", cx)
                                    });
                                    form.model.update(cx, |input, cx| {
                                        input.set_value("qwen2.5-coder:7b", cx)
                                    });
                                }
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(field(self.tr("Base URL"), form.base_url.clone(), theme))
            .child(field(self.tr("Model"), form.model.clone(), theme))
            .child(field(
                self.tr(if has_key {
                    "API key (a key is already stored)"
                } else {
                    "API key"
                }),
                form.api_key.clone(),
                theme,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        checkbox(self.tr("Send terminal context"), form.include_terminal, theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.ai_config {
                                    form.include_terminal = !form.include_terminal;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        checkbox(self.tr("Allow terminal writes"), form.allow_writes, theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.ai_config {
                                    form.allow_writes = !form.allow_writes;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        small_button(self.tr("Clear stored key"), theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.clear_ai_key(cx)),
                        ),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgbc(theme.background))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(if mcp.running {
                                        rgbc(theme.success)
                                    } else {
                                        rgbc(theme.danger)
                                    })
                                    .child(if mcp.running {
                                        self.tr_args(
                                            "MCP server running · {tools} tools",
                                            &[("tools", mcp.tools.to_string())],
                                        )
                                    } else {
                                        self.tr_args(
                                            "MCP server unavailable: {error}",
                                            &[(
                                                "error",
                                                mcp.error
                                                    .as_deref()
                                                    .unwrap_or("disabled")
                                                    .to_string(),
                                            )],
                                        )
                                    }),
                            )
                            .child(
                                small_button(self.tr("Copy Claude/Cursor config"), theme).on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener({
                                        let config = mcp_config.clone();
                                        move |_, _, _, cx| {
                                            cx.write_to_clipboard(
                                                gpui::ClipboardItem::new_string(config.clone()),
                                            );
                                        }
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .child(endpoint),
                    )
                    .child(
                        div()
                            .font(gpui::font("Consolas"))
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .child(mcp_config.replace('\n', " ")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(if error.is_some() {
                                rgbc(theme.danger)
                            } else {
                                rgbc(theme.muted)
                            })
                            .child(error.unwrap_or(mcp_hint)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(secondary_button(self.tr("Cancel"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.ai_config = None;
                                    cx.notify();
                                }),
                            ))
                            .child(primary_button(self.tr("Save"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.save_ai_config(cx)),
                            )),
                    ),
            )
    }

    fn open_palette(&mut self, cx: &mut Context<Self>) {
        let theme = self.theme.clone();
        let input = Self::make_input(&theme, &self.tr("Type a command…"), false, cx);
        self.palette = Some(PaletteState { input, selected: 0 });
        self.pending_focus = Some(PendingFocus::Palette);
        cx.notify();
    }

    fn filtered_commands(&self, cx: &Context<Self>) -> Vec<Command> {
        let Some(palette) = &self.palette else {
            return Vec::new();
        };
        let query = palette.input.read(cx).value().trim().to_lowercase();
        self.commands
            .list()
            .into_iter()
            .filter(|command| {
                query.is_empty()
                    || command.title.to_lowercase().contains(&query)
                    || self.command_title(command).to_lowercase().contains(&query)
                    || command.category.to_lowercase().contains(&query)
                    || self
                        .command_category(command)
                        .to_lowercase()
                        .contains(&query)
                    || command.id.to_lowercase().contains(&query)
            })
            .collect()
    }

    fn execute_palette(&mut self, cx: &mut Context<Self>) {
        let commands = self.filtered_commands(cx);
        let index = self
            .palette
            .as_ref()
            .map(|palette| palette.selected)
            .unwrap_or(0)
            .min(commands.len().saturating_sub(1));
        if let Some(command) = commands.get(index) {
            let id = command.id;
            self.palette = None;
            self.commands.run(id, &self.ctx);
            self.sync(cx);
        } else {
            self.palette = None;
        }
        cx.notify();
    }

    fn refresh_plugins(&mut self) {
        self.plugin_infos = self.kernel.plugins();
    }

    fn reload_highlighter(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.kernel.plugin_id_by_name("highlights") else {
            return;
        };
        match self.kernel.reload(id) {
            Ok(()) => {
                if let Ok(highlights) = self.ctx.require::<Highlights>(services::HIGHLIGHTS) {
                    let highlights = (*highlights).clone();
                    self.highlights = highlights.clone();
                    self.terminal.update(cx, |view, cx| {
                        view.set_highlights(highlights, cx);
                    });
                    self.set_notice(NoticeLevel::Success, "Highlighter hot-reloaded.");
                }
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error.to_string()),
        }
        self.refresh_plugins();
        cx.notify();
    }

    fn apply_pending_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_focus.take() else {
            return;
        };
        let handle = match pending {
            PendingFocus::Terminal => Some(self.terminal.read(cx).focus_handle()),
            PendingFocus::Compose => Some(self.compose.read(cx).focus_handle_only()),
            PendingFocus::Palette => self
                .palette
                .as_ref()
                .map(|palette| palette.input.read(cx).focus_handle_only()),
            PendingFocus::DialogName => self
                .session_form
                .as_ref()
                .map(|form| form.name.read(cx).focus_handle_only()),
            PendingFocus::DialogSecret => self
                .session_form
                .as_ref()
                .map(|form| form.secret.read(cx).focus_handle_only()),
            PendingFocus::GroupName => self
                .group_form
                .as_ref()
                .map(|form| form.name.read(cx).focus_handle_only()),
            PendingFocus::TabGroupName => self
                .tab_group_form
                .as_ref()
                .map(|form| form.name.read(cx).focus_handle_only()),
            PendingFocus::TabRename => self
                .tab_rename
                .as_ref()
                .map(|form| form.name.read(cx).focus_handle_only()),
            PendingFocus::AiInput => Some(self.ai_input.read(cx).focus_handle(cx)),
            PendingFocus::AiBase => self
                .ai_config
                .as_ref()
                .map(|form| form.base_url.read(cx).focus_handle_only()),
        };
        if let Some(handle) = handle {
            window.focus(&handle);
        }
    }

    fn dismiss_context_menus(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.session_menu.take().is_some() {
            changed = true;
        }
        if self.group_menu.take().is_some() {
            changed = true;
        }
        if self.sidebar_menu {
            self.sidebar_menu = false;
            changed = true;
        }
        if self.tab_menu.take().is_some() {
            changed = true;
        }
        if self.tab_group_menu.take().is_some() {
            changed = true;
        }
        if self.ai_menu_open.replace(false) {
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn global_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let control = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        if control && !shift && keystroke.key == "c" {
            let selected = self.automation_help.read(cx).selected_text().or_else(|| {
                self.automation_log
                    .as_ref()
                    .and_then(|log| log.read(cx).selected_text())
            });
            if let Some(text) = selected {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                cx.stop_propagation();
                return;
            }
        }
        if control && !shift && keystroke.key == "s" && self.automation_open {
            self.save_automation_source(cx);
            cx.stop_propagation();
            return;
        }
        if control && shift {
            match keystroke.key.as_str() {
                "p" => {
                    self.open_palette(cx);
                    cx.stop_propagation();
                }
                "t" => {
                    self.open_session_dialog(None, cx);
                    cx.stop_propagation();
                }
                "w" => {
                    if let Some(id) = self.active {
                        self.workspace.close(id);
                        self.sync(cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
                "e" => {
                    self.settings.compose_bar = true;
                    self.pending_focus = Some(PendingFocus::Compose);
                    cx.notify();
                    cx.stop_propagation();
                }
                "i" => {
                    self.ai_open = !self.ai_open;
                    if self.ai_open {
                        self.pending_focus = Some(PendingFocus::AiInput);
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
                _ => {}
            }
        }
        if keystroke.key == "escape" {
            if self.session_group_picker.is_some() {
                self.session_group_picker = None;
                self.session_group_ready = false;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.ai_open && self.ai.snapshot().streaming {
                self.ai.cancel();
                self.set_notice(NoticeLevel::Info, self.tr("Stopping AI…"));
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.palette.is_some() {
                self.palette = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.automation_open {
                if self.automation_fullscreen {
                    self.automation_fullscreen = false;
                } else {
                    self.automation_open = false;
                }
                cx.notify();
                cx.stop_propagation();
            } else if self.b64_upload_open {
                self.close_b64_upload(cx);
                cx.stop_propagation();
            } else if self.base64_error.is_some() {
                self.base64_error = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.tab_group_menu.is_some() {
                self.tab_group_menu = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.tab_menu.is_some() {
                self.tab_menu = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.quick_commands_open {
                self.quick_commands_open = false;
                cx.notify();
                cx.stop_propagation();
            } else if self.ftp_open {
                self.ftp_open = false;
                self.ftp_snapshot = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.tab_rename.is_some() {
                self.tab_rename = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.tab_group_form.is_some() {
                self.tab_group_form = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.group_form.is_some() {
                self.group_form = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.session_form.is_some() {
                self.close_session_dialog(cx);
                cx.stop_propagation();
            } else if self.transfer_open {
                self.transfer_open = false;
                cx.notify();
                cx.stop_propagation();
            } else if self.settings_form.is_some() {
                self.settings_form = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.session_menu.is_some() {
                self.session_menu = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.sidebar_menu {
                self.sidebar_menu = false;
                cx.notify();
                cx.stop_propagation();
            } else if self.group_menu.is_some() {
                self.group_menu = None;
                cx.notify();
                cx.stop_propagation();
            } else if self.plugins_panel {
                self.plugins_panel = false;
                cx.notify();
                cx.stop_propagation();
            }
        }
    }

    fn theme(&self) -> &Theme {
        &self.theme
    }

    fn render_header(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        div()
            .h(px(46.))
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .bg(rgbc(theme.panel))
            .border_b_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.accent))
                            .child("XCORD"),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgbc(theme.muted))
                            .child(self.tr("plugin-first SSH")),
                    ),
            )
            .child(div().flex_1())
            .child(self.header_button(self.tr("AI"), cx, |this, cx| {
                this.ai_open = !this.ai_open;
                if this.ai_open {
                    this.ai_follow.set(true);
                    this.ai_jump_target.set(None);
                    this.ai_scroll.scroll_to_bottom();
                    this.pending_focus = Some(PendingFocus::AiInput);
                }
                cx.notify();
            }))
            .child(self.header_button(self.tr("Files"), cx, |this, cx| this.toggle_ftp(cx)))
            .child(self.header_button(self.tr("Automation"), cx, |this, cx| {
                this.toggle_automation(cx)
            }))
            .child(self.header_button(self.tr("Palette"), cx, |this, cx| this.open_palette(cx)))
            .child(self.header_button(self.tr("Plugins"), cx, |this, cx| {
                this.plugins_panel = true;
                this.refresh_plugins();
                cx.notify();
            }))
            .child(
                self.header_button(self.tr("Import / Export"), cx, |this, cx| {
                    this.transfer_open = true;
                    this.transfer_status = None;
                    cx.notify();
                }),
            )
            .child(self.header_button(self.tr("Settings"), cx, |this, cx| this.open_settings(cx)))
    }

    fn header_button(
        &self,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Div {
        let label = label.into();
        let theme = self.theme();
        let hover_bg = rgbc(theme.panel_alt);
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .text_size(px(11.))
            .text_color(rgbc(theme.muted))
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    handler(this, cx);
                }),
            )
            .child(label)
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let sessions = self.filtered_sessions(cx);
        let query = self.search.read(cx).value();
        let search_active = !query.trim().is_empty();
        let mut order = self.sessions.groups();
        if !order.iter().any(|group| group == "Sessions") {
            order.push("Sessions".to_string());
        }
        for profile in &sessions {
            let group = if profile.group.trim().is_empty() {
                "Sessions".to_string()
            } else {
                profile.group.clone()
            };
            if !order.iter().any(|existing| existing == &group) {
                order.push(group);
            }
        }
        let mut groups: Vec<(String, Vec<SessionProfile>)> =
            order.into_iter().map(|group| (group, Vec::new())).collect();
        for profile in sessions {
            let group = if profile.group.trim().is_empty() {
                "Sessions".to_string()
            } else {
                profile.group.clone()
            };
            if let Some((_, profiles)) = groups.iter_mut().find(|(name, _)| name == &group) {
                profiles.push(profile);
            }
        }
        if search_active {
            groups.retain(|(_, profiles)| !profiles.is_empty());
        }

        // Groups are stored as slash-separated paths. Build a stable tree whose
        // parents always appear before their children, including ancestors that
        // have no sessions of their own.
        let mut known_groups = Vec::new();
        fn add_group_path(path: &str, out: &mut Vec<String>) {
            let parts = path.split('/').collect::<Vec<_>>();
            for index in 1..=parts.len() {
                let prefix = parts[..index].join("/");
                if !out.iter().any(|existing| existing == &prefix) {
                    out.push(prefix);
                }
            }
        }
        for (name, _) in &groups {
            add_group_path(name, &mut known_groups);
        }
        let mut profiles_by_group: HashMap<String, Vec<SessionProfile>> =
            groups.into_iter().collect();
        for name in &known_groups {
            profiles_by_group.entry(name.clone()).or_default();
        }
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for name in &known_groups {
            let parent = name
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string())
                .unwrap_or_default();
            children.entry(parent).or_default().push(name.clone());
        }
        fn walk_groups(
            parent: &str,
            depth: usize,
            children: &HashMap<String, Vec<String>>,
            out: &mut Vec<(String, usize)>,
        ) {
            let Some(items) = children.get(parent) else {
                return;
            };
            for item in items {
                out.push((item.clone(), depth));
                walk_groups(item, depth + 1, children, out);
            }
        }
        let mut ordered_groups = Vec::new();
        walk_groups("", 0, &children, &mut ordered_groups);

        let mut list = div()
            .id("session-list")
            .flex()
            .flex_col()
            .gap(px(1.))
            .flex_1()
            .overflow_y_scroll()
            .px_2()
            .pb_2();
        let scroll_target = self.pending_session_scroll.borrow().clone();
        let mut scroll_index = None;
        let mut child_index = 0usize;
        if ordered_groups.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_size(px(11.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("No sessions match. Create one to get started.")),
            );
        }
        for (group, depth) in ordered_groups {
            let profiles = profiles_by_group.remove(&group).unwrap_or_default();
            let hidden = {
                let mut prefix = String::new();
                let mut hidden = false;
                let parts = group.split('/').collect::<Vec<_>>();
                for part in parts.iter().take(parts.len().saturating_sub(1)) {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    if self.collapsed_groups.borrow().contains(&prefix) {
                        hidden = true;
                        break;
                    }
                }
                hidden
            };
            if hidden {
                continue;
            }
            let leaf = group
                .rsplit('/')
                .next()
                .unwrap_or(group.as_str())
                .to_string();
            let group_drag = group.clone();
            let group_drop = group.clone();
            let group_session_drop = group.clone();
            let group_session_hover = group.clone();
            let group_toggle = group.clone();
            let group_menu_target = group.clone();
            let collapsed = self.collapsed_groups.borrow().contains(&group);
            let header_hover = self
                .drag_hover
                .borrow()
                .as_ref()
                .is_some_and(|hover| hover.target.is_none() && hover.group == group);
            let group_hover = self
                .group_drag_hover
                .borrow()
                .as_ref()
                .is_some_and(|(target, _)| target == &group);
            let group_drag_theme = theme.clone();
            let group_scroll_index = child_index;
            let has_scroll_target = scroll_target
                .as_deref()
                .is_some_and(|target| profiles.iter().any(|profile| profile.id == target));
            list = list.child(
                div()
                    .id(SharedString::from(format!("group-{group}")))
                    .px_2()
                    .pl(px(8.0 + depth as f32 * 20.0))
                    .pt(px(6.))
                    .pb(px(0.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(9.5))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(if header_hover || group_hover {
                        rgbc(theme.accent)
                    } else {
                        rgbc(theme.muted)
                    })
                    .cursor_pointer()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.toggle_group(&group_toggle, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            this.group_menu = Some(group_menu_target.clone());
                            this.session_menu = None;
                            this.sidebar_menu = false;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_drag(
                        DraggedGroup {
                            name: group_drag.clone(),
                        },
                        move |drag, _, _, cx| {
                            let theme = group_drag_theme.clone();
                            cx.new(|_| GroupDragPreview {
                                name: drag.name.clone(),
                                theme,
                            })
                        },
                    )
                    .on_drag_move::<DraggedGroup>(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedGroup>, _, cx| {
                            let after = event.event.position.y >= event.bounds.center().y;
                            this.group_drag_hover
                                .replace(Some((group_drag.clone(), after)));
                            cx.notify();
                        },
                    ))
                    .on_drop::<DraggedGroup>(cx.listener(
                        move |this, drag: &DraggedGroup, _, cx| {
                            let after = this
                                .group_drag_hover
                                .borrow()
                                .as_ref()
                                .filter(|(target, _)| target == &group_drop)
                                .map(|(_, after)| *after)
                                .unwrap_or(true);
                            this.drop_group(drag, &group_drop, after, cx);
                        },
                    ))
                    .on_drag_move::<DraggedSession>(cx.listener(
                        move |this, _event: &DragMoveEvent<DraggedSession>, _, cx| {
                            this.drag_hover.replace(Some(DragHover {
                                group: group_session_hover.clone(),
                                target: None,
                                after: true,
                            }));
                            cx.notify();
                        },
                    ))
                    .on_drop::<DraggedSession>(cx.listener(
                        move |this, drag: &DraggedSession, _, cx| {
                            this.move_session_to_group(&drag.id, &group_session_drop, cx);
                        },
                    ))
                    .child(div().w(px(9.)).child(if collapsed { "▸" } else { "▾" }))
                    .child(div().flex_1().child(self.tr(&leaf)))
                    .child(format!("{}", profiles.len())),
            );
            child_index += 1;
            if has_scroll_target {
                scroll_index = Some(group_scroll_index);
            }
            if self.group_menu.as_deref() == Some(group.as_str()) {
                list = list.child(self.render_group_menu(&group, cx));
                child_index += 1;
            }
            if collapsed {
                continue;
            }
            for profile in profiles {
                let profile_id = profile.id.clone();
                list = list.child(
                    div()
                        .pl(px(28.0 + depth as f32 * 20.0))
                        .child(self.render_session_row(profile, cx)),
                );
                child_index += 1;
                if self.session_menu.as_deref() == Some(profile_id.as_str()) {
                    list = list.child(self.render_session_menu(&profile_id, cx));
                    child_index += 1;
                }
            }
        }

        if self.sidebar_menu {
            list = list.child(self.render_sidebar_menu(cx));
        }
        let list = list
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.sidebar_menu = true;
                    this.group_menu = None;
                    this.session_menu = None;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .track_scroll(&self.session_scroll);
        if let Some(index) = scroll_index {
            self.session_scroll.scroll_to_top_of_item(index);
        }
        if scroll_target.is_some() {
            self.pending_session_scroll.replace(None);
        }
        let _ = child_index;
        div()
            .w(px(self.settings.sidebar_width.clamp(200.0, 480.0)))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgbc(theme.panel))
            .border_r_1()
            .border_color(rgbc(theme.border))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let mut changed = this.ai_selected_message.take().is_some();
                    changed |= this.ai_selection_owner.replace(None).is_some();
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .h(px(34.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .bg(rgbc(theme.panel_alt))
                            .border_1()
                            .border_color(rgbc(theme.border))
                            .rounded_md()
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                if event.keystroke.key == "enter" {
                                    this.connect_first_filtered(window, cx);
                                    cx.stop_propagation();
                                }
                            }))
                            .child(self.search.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                primary_button(self.tr("New session"), theme)
                                    .flex_1()
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.open_session_dialog(None, cx)
                                        }),
                                    ),
                            )
                            .child(small_button(self.tr("Locate"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.locate_current_session(cx);
                                }),
                            )),
                    )
                    .child(self.render_quick_access(cx)),
            )
            .child(list)
            .child(self.render_resize_handle(ResizeKind::CommandHistory, cx))
            .child(self.render_command_history(cx))
    }

    fn render_command_history(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let mut section = div()
            .border_t_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel))
            .h(px(if self.history_open {
                self.settings.command_history_height.clamp(120.0, 520.0)
            } else {
                30.0
            }))
            .flex()
            .flex_col()
            .flex_shrink_0();
        section = section.child(
            div()
                .id("command-history-header")
                .h(px(30.))
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.history_open = !this.history_open;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(px(10.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgbc(theme.foreground))
                        .child(format!(
                            "{} {}",
                            if self.history_open { "▾" } else { "▸" },
                            self.tr("Command history")
                        )),
                )
                .child(
                    div()
                        .id("command-history-clear")
                        .px_1()
                        .text_size(px(9.5))
                        .text_color(rgbc(theme.muted))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgbc(theme.danger)))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.command_history.clear();
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .child(self.tr("Clear")),
                ),
        );
        if !self.history_open {
            return section;
        }
        let all_entries = self.command_history.snapshot();
        // The selector lists the user's actual saved session configurations,
        // not only profiles that happen to have history yet.
        let mut profiles = self
            .sessions
            .list()
            .into_iter()
            .map(|profile| {
                let name = if profile.name.trim().is_empty() {
                    profile.id.clone()
                } else {
                    profile.name.clone()
                };
                (profile.id, name)
            })
            .collect::<Vec<_>>();
        profiles.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
        let active_filter = self
            .history_filter
            .clone()
            .filter(|id| profiles.iter().any(|(profile_id, _)| profile_id == id));
        let filter_label = active_filter
            .as_ref()
            .and_then(|id| profiles.iter().find(|(profile_id, _)| profile_id == id))
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| self.tr("All terminals"));
        section = section.child(
            div()
                .id("command-history-filter")
                .mx_2()
                .mt_1()
                .h(px(24.))
                .px_2()
                .flex()
                .items_center()
                .justify_between()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.border))
                .bg(rgbc(theme.panel_alt))
                .cursor_pointer()
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.history_filter_open = !this.history_filter_open;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(rgbc(theme.muted))
                        .child(filter_label),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(rgbc(theme.muted))
                        .child(if self.history_filter_open {
                            "▴"
                        } else {
                            "▾"
                        }),
                ),
        );
        if self.history_filter_open {
            let mut options = div()
                .id("command-history-filter-options")
                .mx_2()
                .mt_1()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.border))
                .bg(rgbc(theme.panel_alt))
                .flex()
                .flex_col()
                .py_1();
            options = options.child(
                div()
                    .id("command-history-filter-all")
                    .px_2()
                    .py_1()
                    .text_size(px(9.5))
                    .when(active_filter.is_none(), |row| {
                        row.bg(rgba(theme.accent, 0.16))
                    })
                    .cursor_pointer()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.history_filter = None;
                            this.history_filter_open = false;
                            cx.notify();
                        }),
                    )
                    .child(self.tr("All terminals")),
            );
            for (profile_id, name) in &profiles {
                let selected = active_filter.as_deref() == Some(profile_id.as_str());
                let select_id = profile_id.clone();
                options = options.child(
                    div()
                        .id(SharedString::from(format!(
                            "command-history-filter-{}",
                            profile_id
                        )))
                        .px_2()
                        .py_1()
                        .text_size(px(9.5))
                        .when(selected, |row| row.bg(rgba(theme.accent, 0.16)))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(theme.accent, 0.1)))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.history_filter = Some(select_id.clone());
                                this.history_filter_open = false;
                                cx.notify();
                            }),
                        )
                        .child(name.clone()),
                );
            }
            section = section.child(options);
        }
        section = section.child(
            div()
                .mx_2()
                .mt_1()
                .h(px(24.))
                .px_2()
                .flex()
                .items_center()
                .rounded_sm()
                .bg(rgbc(theme.background))
                .border_1()
                .border_color(rgbc(theme.border))
                .child(self.history_search.clone()),
        );
        let query = self.history_search.read(cx).value().trim().to_lowercase();
        let entries = all_entries
            .into_iter()
            .filter(|entry| {
                active_filter
                    .as_ref()
                    .is_none_or(|id| id == &entry.profile_id)
                    && (query.is_empty() || entry.command.to_lowercase().contains(&query))
            })
            .collect::<Vec<_>>();
        let mut list = div()
            .id("command-history-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py_1();
        if entries.is_empty() {
            list = list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(9.5))
                    .text_color(rgbc(theme.muted))
                    .child(if query.is_empty() {
                        self.tr("Submitted commands will appear here.")
                    } else {
                        self.tr("No matching commands.")
                    }),
            );
        }
        for entry in entries {
            let command = entry.command.clone();
            let execute_command = command.clone();
            let remove_id = entry.id;
            let pin_id = entry.id;
            let pinned = entry.pinned;
            let uses = entry.uses.max(1);
            let active = self.active.is_some();
            list = list.child(
                div()
                    .id(SharedString::from(format!("command-history-{}", entry.id)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .when(pinned, |row| row.bg(rgba(theme.accent, 0.08)))
                    .when(active, |row| row.cursor_pointer())
                    .hover(|style| style.bg(rgba(theme.accent, 0.1)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.insert_history_command(command.clone(), false, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .font_family("Consolas")
                            .text_size(px(10.))
                            .text_color(rgbc(theme.foreground))
                            .child(entry.command.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("command-meta-{}", entry.id)))
                            .px_1()
                            .text_size(px(9.))
                            .text_color(rgbc(theme.muted))
                            .tooltip({
                                let text = format!(
                                    "{}: {}\n{}: {}",
                                    self.tr("Uses"),
                                    uses,
                                    self.tr("Last used"),
                                    chrono::DateTime::from_timestamp_millis(entry.last_used)
                                        .map(|time| time
                                            .with_timezone(&chrono::Local)
                                            .format("%Y-%m-%d %H:%M:%S")
                                            .to_string())
                                        .unwrap_or_else(|| "-".to_string())
                                );
                                let tooltip_theme = theme.clone();
                                move |_, cx| {
                                    cx.new(|_| HistoryTooltip {
                                        text: text.clone(),
                                        theme: tooltip_theme.clone(),
                                    })
                                    .into()
                                }
                            })
                            .child(format!("{}×", uses)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("command-pin-{}", entry.id)))
                            .px_1()
                            .text_size(px(10.))
                            .text_color(if pinned {
                                rgbc(theme.accent)
                            } else {
                                rgbc(theme.muted)
                            })
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.accent)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.command_history.toggle_pin(pin_id);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(if pinned { "★" } else { "☆" }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("command-run-{}", entry.id)))
                            .px_2()
                            .py(px(1.))
                            .rounded_sm()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.success))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme.accent, 0.18)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.insert_history_command(execute_command.clone(), true, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child("▶"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("command-remove-{}", entry.id)))
                            .px_1()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.command_history.remove(remove_id);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            );
        }
        section.child(list)
    }

    fn insert_history_command(&mut self, command: String, execute: bool, cx: &mut Context<Self>) {
        let Some(id) = self.active else {
            self.set_notice(NoticeLevel::Info, self.tr("Open a terminal first."));
            cx.notify();
            return;
        };
        if command.is_empty() {
            return;
        }
        self.workspace.write(id, command.as_bytes());
        if execute {
            self.workspace.write(id, b"\r");
        }
        self.pending_focus = Some(PendingFocus::Terminal);
        self.terminal.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    fn render_session_row(&self, profile: SessionProfile, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let located = self
            .located_session
            .borrow()
            .as_deref()
            .is_some_and(|id| id == profile.id.as_str());
        let tab = self.tabs.iter().find(|tab| tab.profile_id == profile.id);
        let active = tab.map(|tab| Some(tab.id) == self.active).unwrap_or(false);
        let status_color = tab
            .map(|tab| match &tab.status {
                TabStatus::Connected => rgbc(theme.success),
                TabStatus::Connecting => rgbc(theme.accent),
                TabStatus::Failed(_) => rgbc(theme.danger),
                TabStatus::Closed => rgbc(theme.muted),
            })
            .unwrap_or(rgba(theme.muted, 0.35));
        let drop_hover = self
            .drag_hover
            .borrow()
            .as_ref()
            .is_some_and(|hover| hover.target.as_deref() == Some(profile.id.as_str()));
        let row_bg = if located {
            rgba(theme.accent, 0.22)
        } else if drop_hover {
            rgba(theme.accent, 0.18)
        } else if active {
            rgbc(theme.panel_alt)
        } else {
            rgba(theme.panel_alt, 0.0)
        };
        let hover_bg = rgba(theme.accent, 0.1);
        let id = profile.id.clone();
        let menu_id = profile.id.clone();
        let target_id = profile.id.clone();
        let target_group = if profile.group.trim().is_empty() {
            "Sessions".to_string()
        } else {
            profile.group.clone()
        };
        let drag_id = profile.id.clone();
        let drag_name = profile.name.clone();
        let drag_theme = theme.clone();
        let hover_target = target_id.clone();
        let hover_group = target_group.clone();
        let subtitle = if profile.user.is_empty() {
            profile.host.clone()
        } else {
            format!("{}@{}", profile.user, profile.host)
        };

        div()
            .flex()
            .items_center()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(if located {
                rgbc(theme.accent)
            } else {
                rgba(theme.border, 0.0)
            })
            .bg(row_bg)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| {
                    this.session_menu = Some(menu_id.clone());
                    this.session_group_picker = None;
                    this.session_group_ready = false;
                    this.group_menu = None;
                    this.sidebar_menu = false;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("session-{}", profile.id)))
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py(px(1.))
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover_bg))
                    .on_drag(
                        DraggedSession {
                            id: drag_id,
                            name: drag_name,
                        },
                        move |drag, _, _, cx| {
                            let theme = drag_theme.clone();
                            cx.new(|_| SessionDragPreview {
                                name: drag.name.clone(),
                                theme,
                            })
                        },
                    )
                    .on_drag_move::<DraggedSession>(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedSession>, _, cx| {
                            let after = event.event.position.y >= event.bounds.center().y;
                            this.drag_hover.replace(Some(DragHover {
                                group: hover_group.clone(),
                                target: Some(hover_target.clone()),
                                after,
                            }));
                            cx.notify();
                        },
                    ))
                    .on_drop::<DraggedSession>(cx.listener(
                        move |this, drag: &DraggedSession, _, cx| {
                            let (group, after) = {
                                let hover = this.drag_hover.borrow();
                                hover
                                    .as_ref()
                                    .filter(|hover| {
                                        hover.target.as_deref() == Some(target_id.as_str())
                                    })
                                    .map(|hover| (hover.group.clone(), hover.after))
                                    .unwrap_or((target_group.clone(), true))
                            };
                            this.drop_session(drag, &group, Some(&target_id), after, cx);
                        },
                    ))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                            let recent = this.last_session_open.borrow().as_ref().is_some_and(
                                |(opened, at)| {
                                    opened == &id && at.elapsed() < Duration::from_millis(800)
                                },
                            );
                            let force_new = event.click_count >= 2 && !recent;
                            this.connect_profile(id.clone(), window, cx, force_new);
                        }),
                    )
                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(status_color))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(15.))
                                    .text_color(rgbc(theme.foreground))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(profile.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .line_height(px(12.))
                                    .text_color(rgbc(theme.muted))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(subtitle),
                            ),
                    ),
            )
    }

    fn locate_current_session(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active else {
            self.set_notice(NoticeLevel::Warning, self.tr("Open a terminal tab first."));
            cx.notify();
            return;
        };
        let Some(profile_id) = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.profile_id.clone())
        else {
            self.set_notice(NoticeLevel::Warning, self.tr("Terminal tab not found."));
            cx.notify();
            return;
        };
        let Some(profile) = self.sessions.get(&profile_id) else {
            self.set_notice(NoticeLevel::Warning, self.tr("Session not found."));
            cx.notify();
            return;
        };
        let group = if profile.group.trim().is_empty() {
            "Sessions".to_string()
        } else {
            profile.group.clone()
        };
        {
            // Expand every ancestor of the target group as well as the group
            // itself, otherwise a collapsed parent keeps the session hidden.
            let mut collapsed = self.collapsed_groups.borrow_mut();
            let mut prefix = String::new();
            for part in group.split('/').filter(|part| !part.is_empty()) {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                collapsed.remove(&prefix);
            }
            collapsed.remove(&group);
        }
        self.search.update(cx, |input, cx| input.clear(cx));
        self.session_menu = None;
        self.group_menu = None;
        self.pending_session_scroll
            .replace(Some(profile_id.clone()));
        self.located_session.replace(Some(profile_id.clone()));
        cx.notify();

        cx.spawn(async move |this, cx| {
            Timer::after(Duration::from_millis(2200)).await;
            let _ = this.update(cx, |this, cx| {
                if this.located_session.borrow().as_deref() == Some(profile_id.as_str()) {
                    this.located_session.replace(None);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_resize_handle(&self, kind: ResizeKind, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();
        let vertical = matches!(
            kind,
            ResizeKind::Sidebar | ResizeKind::Automation | ResizeKind::Ai
        );
        let id = match kind {
            ResizeKind::Sidebar => "resize-sidebar",
            ResizeKind::Automation => "resize-automation",
            ResizeKind::AutomationLog => "resize-automation-log",
            ResizeKind::QuickBar => "resize-quick-bar",
            ResizeKind::Ai => "resize-ai",
            ResizeKind::CommandHistory => "resize-command-history",
        };
        div()
            .id(id)
            .flex_shrink_0()
            .when(vertical, |handle| {
                handle
                    .w(px(8.))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .child(div().w(px(1.)).h_full().bg(rgbc(theme.border)))
            })
            .when(!vertical, |handle| {
                handle
                    .h(px(8.))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor(CursorStyle::ResizeUpDown)
                    .child(div().w_full().h(px(1.)).bg(rgbc(theme.border)))
            })
            .bg(rgba(theme.border, 0.18))
            .hover(|style| style.bg(rgba(theme.accent, 0.55)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.begin_resize(kind, event, cx);
                }),
            )
            .on_drag(ResizeDrag, move |_, _, _, cx| cx.new(|_| ResizeDragPreview))
            .on_drag_move::<ResizeDrag>(cx.listener(
                move |this, event: &DragMoveEvent<ResizeDrag>, _, cx| {
                    this.resize_drag_move(event, cx);
                },
            ))
    }

    fn begin_resize(&mut self, kind: ResizeKind, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let start_value = match kind {
            ResizeKind::Sidebar => self.settings.sidebar_width,
            ResizeKind::Automation => self.settings.automation_width,
            ResizeKind::AutomationLog => self.settings.automation_log_height,
            ResizeKind::QuickBar => self.settings.quick_bar_height,
            ResizeKind::Ai => self.settings.ai_width,
            ResizeKind::CommandHistory => self.settings.command_history_height,
        };
        self.resize = Some(ResizeState {
            kind,
            start_x: f32::from(event.position.x),
            start_y: f32::from(event.position.y),
            start_value,
        });
        cx.stop_propagation();
        cx.notify();
    }

    fn resize_drag_move(&mut self, event: &DragMoveEvent<ResizeDrag>, cx: &mut Context<Self>) {
        let Some(state) = self.resize else {
            return;
        };
        let x = f32::from(event.event.position.x);
        let y = f32::from(event.event.position.y);
        match state.kind {
            ResizeKind::Sidebar => {
                self.settings.sidebar_width =
                    (state.start_value + x - state.start_x).clamp(200.0, 480.0);
            }
            ResizeKind::Automation => {
                self.settings.automation_width =
                    (state.start_value - (x - state.start_x)).clamp(320.0, 760.0);
            }
            ResizeKind::AutomationLog => {
                self.settings.automation_log_height =
                    (state.start_value - (y - state.start_y)).clamp(70.0, 420.0);
            }
            ResizeKind::QuickBar => {
                self.settings.quick_bar_height =
                    (state.start_value - (y - state.start_y)).clamp(28.0, 180.0);
            }
            ResizeKind::Ai => {
                self.settings.ai_width =
                    (state.start_value - (x - state.start_x)).clamp(300.0, 760.0);
            }
            ResizeKind::CommandHistory => {
                self.settings.command_history_height =
                    (state.start_value - (y - state.start_y)).clamp(120.0, 520.0);
            }
        }
        cx.notify();
    }

    fn finish_resize(&mut self, cx: &mut Context<Self>) {
        if self.resize.take().is_none() {
            return;
        }
        if let Err(error) = self.sessions.save_settings(self.settings.clone()) {
            self.set_notice(NoticeLevel::Error, error);
        }
        cx.notify();
    }

    fn render_quick_access(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let pinned = self.sessions.quick_access();
        let profiles = pinned
            .iter()
            .filter_map(|id| self.sessions.get(id))
            .collect::<Vec<_>>();
        let pinned_count = profiles.len();
        let mut rows = div()
            .id("quick-access-list")
            .max_h(px(148.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1();
        if profiles.is_empty() {
            rows = rows.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(9.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Right-click a session and pin it here.")),
            );
        }
        for profile in profiles {
            let id = profile.id.clone();
            let click_id = id.clone();
            let drag_id = id.clone();
            let drag_name = profile.name.clone();
            let drop_target = id.clone();
            let hover_target = id.clone();
            let drag_theme = theme.clone();
            let status_color = self
                .tabs
                .iter()
                .find(|tab| tab.profile_id == profile.id)
                .map(|tab| match &tab.status {
                    TabStatus::Connected => rgbc(theme.success),
                    TabStatus::Connecting => rgbc(theme.accent),
                    TabStatus::Failed(_) => rgbc(theme.danger),
                    TabStatus::Closed => rgbc(theme.muted),
                })
                .unwrap_or(rgba(theme.muted, 0.35));
            let hover = self
                .quick_access_hover
                .borrow()
                .as_ref()
                .is_some_and(|(target, _)| target == &id);
            let located = self
                .located_session
                .borrow()
                .as_deref()
                .is_some_and(|located| located == profile.id.as_str());
            let subtitle = if profile.user.is_empty() {
                profile.host.clone()
            } else {
                format!("{}@{}", profile.user, profile.host)
            };
            let unpin_id = id.clone();
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("quick-access-{}", profile.id)))
                    .h(px(30.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if located {
                        rgbc(theme.accent)
                    } else {
                        rgba(theme.border, 0.0)
                    })
                    .bg(if located {
                        rgba(theme.accent, 0.22)
                    } else if hover {
                        rgba(theme.accent, 0.18)
                    } else {
                        rgba(theme.panel_alt, 0.0)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme.accent, 0.1)))
                    .on_drag(
                        DraggedQuickAccess {
                            id: drag_id,
                            name: drag_name,
                        },
                        move |drag, _, _, cx| {
                            let theme = drag_theme.clone();
                            cx.new(|_| QuickAccessDragPreview {
                                name: drag.name.clone(),
                                theme,
                            })
                        },
                    )
                    .on_drag_move::<DraggedQuickAccess>(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedQuickAccess>, _, cx| {
                            let after = event.event.position.y >= event.bounds.center().y;
                            this.quick_access_hover
                                .replace(Some((hover_target.clone(), after)));
                            cx.notify();
                        },
                    ))
                    .on_drop::<DraggedQuickAccess>(cx.listener(
                        move |this, drag: &DraggedQuickAccess, _, cx| {
                            let after = this
                                .quick_access_hover
                                .borrow()
                                .as_ref()
                                .filter(|(target, _)| target == &drop_target)
                                .map(|(_, after)| *after)
                                .unwrap_or(true);
                            this.move_quick_access(drag, &drop_target, after, cx);
                        },
                    ))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.connect_profile(click_id.clone(), window, cx, false);
                        }),
                    )
                    .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(status_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(11.))
                            .text_color(rgbc(theme.foreground))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(profile.name.clone()),
                    )
                    .child(
                        div()
                            .max_w(px(90.))
                            .text_size(px(9.))
                            .text_color(rgbc(theme.muted))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(subtitle),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "quick-access-unpin-{}",
                                profile.id
                            )))
                            .px_1()
                            .rounded_sm()
                            .text_size(px(11.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.toggle_pin_quick_access(&unpin_id, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child("×"),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(9.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.muted))
                    .child("★")
                    .child(self.tr("Quick access"))
                    .child(div().flex_1())
                    .child(format!("{pinned_count}")),
            )
            .child(rows)
    }

    fn toggle_pin_quick_access(&mut self, id: &str, cx: &mut Context<Self>) {
        let pinned = self
            .sessions
            .quick_access()
            .iter()
            .any(|pinned| pinned == id);
        let result = if pinned {
            self.sessions.unpin_quick_access(id)
        } else {
            self.sessions.pin_quick_access(id)
        };
        match result {
            Ok(()) => {
                self.session_menu = None;
                self.quick_access_hover.replace(None);
                self.set_notice(
                    NoticeLevel::Info,
                    if pinned {
                        self.tr("Removed from Quick access.")
                    } else {
                        self.tr("Pinned to Quick access.")
                    },
                );
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error),
        }
        cx.notify();
    }

    fn move_quick_access(
        &mut self,
        drag: &DraggedQuickAccess,
        target: &str,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        if drag.id == target {
            self.quick_access_hover.replace(None);
            cx.notify();
            return;
        }
        match self
            .sessions
            .move_quick_access(&drag.id, Some(target), after)
        {
            Ok(()) => {
                self.quick_access_hover.replace(None);
            }
            Err(error) => self.set_notice(NoticeLevel::Error, error),
        }
        cx.notify();
    }

    fn render_session_group_picker(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(profile_id) = self.session_group_picker.clone() else {
            return div();
        };
        let groups = self.sessions.groups();
        let current_group = self
            .sessions
            .get(&profile_id)
            .map(|profile| {
                if profile.group.trim().is_empty() {
                    "Sessions".to_string()
                } else {
                    profile.group
                }
            })
            .unwrap_or_else(|| "Sessions".to_string());
        let mut list = div()
            .id("session-group-picker-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(300.))
            .overflow_y_scroll()
            .p_1()
            .rounded_md()
            .bg(rgbc(theme.background))
            .border_1()
            .border_color(rgbc(theme.border));
        for group in groups {
            let selected = group == current_group;
            let target = group.clone();
            let session = profile_id.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!(
                        "session-group-picker-{profile_id}-{group}"
                    )))
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(if selected {
                        rgba(theme.accent, 0.16)
                    } else {
                        rgba(theme.background, 0.0)
                    })
                    .text_size(px(10.))
                    .text_color(if selected {
                        rgbc(theme.accent)
                    } else {
                        rgbc(theme.foreground)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(rgbc(theme.panel_alt)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.move_session_to_group(&session, &target, cx);
                        }),
                    )
                    .child(self.tr(&group)),
            );
        }
        list = list.child(
            div()
                .id("session-group-picker-new")
                .w_full()
                .px_2()
                .py_1()
                .rounded_sm()
                .text_size(px(10.))
                .text_color(rgbc(theme.accent))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel_alt)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.session_group_picker = None;
                        this.session_group_ready = false;
                        this.open_group_dialog(cx);
                    }),
                )
                .child(self.tr("New group")),
        );
        div()
            .w(px(420.))
            .p(px(18.))
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Move to group")),
                    )
                    .child(
                        div()
                            .id("session-group-picker-close")
                            .px_2()
                            .text_size(px(16.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.session_group_picker = None;
                                    this.session_group_ready = false;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(list)
    }

    fn render_session_menu(&self, profile_id: &str, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let edit_id = profile_id.to_string();
        let duplicate_id = profile_id.to_string();
        let connect_id = profile_id.to_string();
        let delete_id = profile_id.to_string();
        let button = |suffix: &str, label: String, theme: &Theme| {
            div()
                .id(SharedString::from(format!(
                    "session-menu-{suffix}-{profile_id}"
                )))
                .flex_1()
                .min_w(px(0.))
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .bg(rgbc(theme.background))
                .text_size(px(10.5))
                .text_color(rgbc(theme.foreground))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel)))
                .child(label)
        };
        let pin_id = profile_id.to_string();
        let pinned = self
            .sessions
            .quick_access()
            .iter()
            .any(|pinned| pinned == profile_id);
        let pin_label = if pinned {
            self.tr("Unpin from Quick access")
        } else {
            self.tr("Pin to Quick access")
        };
        let current_group = self
            .sessions
            .get(profile_id)
            .map(|profile| {
                if profile.group.trim().is_empty() {
                    "Sessions".to_string()
                } else {
                    profile.group
                }
            })
            .unwrap_or_else(|| "Sessions".to_string());
        let picker_open =
            self.session_group_ready && self.session_group_picker.as_deref() == Some(profile_id);
        let picker_id = profile_id.to_string();
        let group_section = div().flex().flex_col().gap_1().px_1().child(
            div()
                .id(SharedString::from(format!(
                    "session-group-toggle-{profile_id}"
                )))
                .h(px(28.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.border))
                .bg(rgbc(theme.background))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if this.session_group_picker.as_deref() == Some(&picker_id) {
                            this.session_group_picker = None;
                            this.session_group_ready = false;
                        } else {
                            this.session_group_picker = Some(picker_id.clone());
                            this.session_group_ready = false;
                            // Render the list on the next frame so the click
                            // that opens it cannot also hit a group row.
                            let picker = picker_id.clone();
                            cx.spawn(async move |this, cx| {
                                Timer::after(Duration::from_millis(80)).await;
                                let _ = this.update(cx, |this, cx| {
                                    if this.session_group_picker.as_deref() == Some(&picker) {
                                        this.session_group_ready = true;
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(9.5))
                        .text_color(rgbc(theme.foreground))
                        .child(format!(
                            "{}: {}",
                            self.tr("Move to group"),
                            self.tr(&current_group)
                        )),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .text_color(rgbc(theme.muted))
                        .child(if picker_open { "▴" } else { "▾" }),
                ),
        );
        div()
            .mx_2()
            .mb_1()
            .p_1()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel_alt))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(button("edit", self.tr("edit"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.open_session_dialog(Some(edit_id.clone()), cx);
                        }),
                    ))
                    .child(
                        button("duplicate", self.tr("Duplicate"), theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.duplicate_session(&duplicate_id, cx);
                            }),
                        ),
                    )
                    .child(button("connect", self.tr("connect"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.connect_profile(connect_id.clone(), window, cx, true);
                        }),
                    ))
                    .child(
                        button(
                            "delete",
                            "\u{5220}\u{9664}\u{8fde}\u{63a5}".to_string(),
                            theme,
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.delete_session(&delete_id, cx);
                            }),
                        ),
                    ),
            )
            .child(group_section)
            .child(div().flex().gap_1().child(
                button("pin-quick-access", pin_label, theme).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_pin_quick_access(&pin_id, cx);
                    }),
                ),
            ))
    }

    fn drop_session(
        &mut self,
        drag: &DraggedSession,
        group: &str,
        target: Option<&str>,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        if target == Some(drag.id.as_str()) {
            self.drag_hover.replace(None);
            cx.notify();
            return;
        }
        if let Err(error) = self.sessions.move_session(&drag.id, group, target, after) {
            self.set_notice(NoticeLevel::Error, error);
            return;
        }
        self.drag_hover.replace(None);
        self.sync(cx);
        cx.notify();
    }

    fn delete_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let name = self
            .sessions
            .get(id)
            .map(|profile| profile.name)
            .unwrap_or_else(|| id.to_string());
        if let Err(error) = self.sessions.delete(id) {
            self.set_notice(NoticeLevel::Error, error);
        } else {
            self.session_menu = None;
            self.session_group_picker = None;
            self.sync(cx);
            self.set_notice(
                NoticeLevel::Info,
                self.tr_args("Connection deleted: {name}", &[("name", name)]),
            );
        }
        cx.notify();
    }

    fn delete_group(&mut self, group: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.sessions.delete_group(group) {
            self.set_notice(NoticeLevel::Error, error);
            cx.notify();
            return;
        }
        {
            let prefix = format!("{group}/");
            let mut collapsed = self.collapsed_groups.borrow_mut();
            collapsed.retain(|item| item != group && !item.starts_with(&prefix));
        }
        self.group_menu = None;
        self.sync(cx);
        self.set_notice(
            NoticeLevel::Info,
            self.tr_args("Group deleted: {name}", &[("name", group.to_string())]),
        );
        cx.notify();
    }

    fn move_session_to_group(&mut self, id: &str, group: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.sessions.move_session(id, group, None, true) {
            self.set_notice(NoticeLevel::Error, error);
            return;
        }
        self.session_menu = None;
        self.session_group_picker = None;
        self.session_group_ready = false;
        self.drag_hover.replace(None);
        self.sync(cx);
        cx.notify();
    }

    fn render_sidebar_menu(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let button = |suffix: &str, label: &str, theme: &Theme| {
            div()
                .id(SharedString::from(format!("sidebar-menu-{suffix}")))
                .min_w(px(96.))
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .bg(rgbc(theme.background))
                .text_size(px(10.5))
                .text_color(rgbc(theme.foreground))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel)))
                .child(label.to_string())
        };
        div()
            .mx_2()
            .mb_1()
            .p_1()
            .flex()
            .flex_wrap()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel_alt))
            .child(button("new-session", "新建连接", theme).on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.sidebar_menu = false;
                    this.open_session_dialog_in_group("Sessions", cx);
                }),
            ))
            .child(button("new-group", "新建分组", theme).on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.sidebar_menu = false;
                    this.open_group_dialog(cx);
                }),
            ))
    }

    fn render_group_menu(&self, group: &str, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let rename_group = group.to_string();
        let collapse_group = group.to_string();
        let new_session_group = group.to_string();
        let new_subgroup_parent = group.to_string();
        let delete_group = group.to_string();
        let collapsed = self.collapsed_groups.borrow().contains(group);
        let button = |suffix: &str, label: String, theme: &Theme| {
            div()
                .id(SharedString::from(format!("group-menu-{suffix}-{group}")))
                .flex_1()
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .bg(rgbc(theme.background))
                .text_size(px(10.5))
                .text_color(rgbc(theme.foreground))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel)))
                .child(label)
        };
        div()
            .mx_2()
            .mb_1()
            .p_1()
            .flex()
            .flex_wrap()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel_alt))
            .child(
                button("new-session", "新建连接".to_string(), theme).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.group_menu = None;
                        this.open_session_dialog_in_group(&new_session_group, cx);
                    }),
                ),
            )
            .child(
                button("new-group-child", "新建分组".to_string(), theme).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_group_dialog_with_parent(&new_subgroup_parent, cx);
                    }),
                ),
            )
            .child(
                button("rename", self.tr("Rename group"), theme).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_rename_group_dialog(&rename_group, cx);
                    }),
                ),
            )
            .child(
                button(
                    "collapse",
                    self.tr(if collapsed { "Expand" } else { "Collapse" }),
                    theme,
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_group(&collapse_group, cx);
                        this.group_menu = None;
                        cx.notify();
                    }),
                ),
            )
            .child(
                button("delete-group", "删除分组".to_string(), theme).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.delete_group(&delete_group, cx);
                    }),
                ),
            )
    }

    fn toggle_group(&mut self, group: &str, cx: &mut Context<Self>) {
        {
            let mut collapsed = self.collapsed_groups.borrow_mut();
            if !collapsed.remove(group) {
                collapsed.insert(group.to_string());
            }
        }
        cx.notify();
    }

    fn drop_group(
        &mut self,
        drag: &DraggedGroup,
        target: &str,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        if drag.name == target {
            self.group_drag_hover.replace(None);
            cx.notify();
            return;
        }
        if let Err(error) = self.sessions.move_group(&drag.name, Some(target), after) {
            self.set_notice(NoticeLevel::Error, error);
            return;
        }
        self.group_drag_hover.replace(None);
        self.group_menu = None;
        self.sync(cx);
        cx.notify();
    }

    fn copied_session_name(&self, base: &str) -> String {
        let names = self
            .sessions
            .list()
            .into_iter()
            .map(|profile| profile.name)
            .collect::<Vec<_>>();
        let first = self.tr_args("{name} copy", &[("name", base.to_string())]);
        if !names.iter().any(|name| name == &first) {
            return first;
        }
        for index in 2..10_000 {
            let candidate = self.tr_args(
                "{name} copy {index}",
                &[("name", base.to_string()), ("index", index.to_string())],
            );
            if !names.iter().any(|name| name == &candidate) {
                return candidate;
            }
        }
        first
    }

    fn duplicate_session(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        let Some(profile) = self.sessions.get(profile_id) else {
            self.set_notice(NoticeLevel::Error, self.tr("Session no longer exists."));
            return;
        };
        let name = self.copied_session_name(&profile.name);
        let mut copy = profile.duplicate(name.clone());
        let secret = match &profile.auth {
            AuthKind::Password { .. } => self
                .sessions
                .password(&profile)
                .map(|password| (true, password)),
            AuthKind::PublicKey { .. } => self
                .sessions
                .passphrase(&profile)
                .map(|passphrase| (false, passphrase)),
            _ => None,
        };
        let result = match secret {
            Some((true, password)) => {
                if let AuthKind::Password { secret_id, .. } = &mut copy.auth {
                    *secret_id = None;
                }
                self.sessions.store_password(&copy, &password)
            }
            Some((false, passphrase)) => {
                if let AuthKind::PublicKey { secret_id, .. } = &mut copy.auth {
                    *secret_id = None;
                }
                self.sessions.store_passphrase(&copy, &passphrase)
            }
            None => self.sessions.save(copy.clone()),
        };
        if let Err(error) = result {
            self.set_notice(NoticeLevel::Error, error);
            return;
        }
        self.session_menu = None;
        self.sync(cx);
        self.set_notice(
            NoticeLevel::Info,
            self.tr_args("Copied session to {name}", &[("name", name)]),
        );
        self.open_session_dialog(Some(copy.id), cx);
    }

    fn scroll_tab_bar(&self, delta: f32, cx: &mut Context<Self>) {
        let offset = self.tab_scroll.offset();
        let max = self.tab_scroll.max_offset().width;
        let x = (f32::from(offset.x) + delta).clamp(-f32::from(max), 0.0);
        self.tab_scroll.set_offset(point(px(x), offset.y));
        cx.notify();
    }

    fn tab_bar_text_width(text: &str) -> f32 {
        text.chars()
            .map(|ch| if ch.is_ascii() { 7.5 } else { 14.0 })
            .sum()
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let mut tabs = div().flex().items_center().gap_1().flex_shrink_0().px_2();
        let groups = self.tab_groups.borrow().clone();
        let assignments = self.tab_group_of.borrow().clone();
        let mut content_width = 24.0;
        if !groups.is_empty() {
            content_width += Self::tab_bar_text_width(&self.tr("Ungrouped")) + 28.0;
        }
        if !groups.is_empty() {
            tabs = tabs.child(
                div()
                    .id("tab-group-ungrouped")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .text_size(px(8.5))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.muted))
                    .on_drop::<DraggedTab>(cx.listener(move |this, drag: &DraggedTab, _, cx| {
                        this.assign_tab_to_group(drag.id, None, cx);
                    }))
                    .child(self.tr("Ungrouped")),
            );
        }
        for tab in &self.tabs {
            if !assignments.contains_key(&tab.id) {
                content_width += Self::tab_bar_text_width(&tab.title) + 76.0;
                tabs = tabs.child(self.render_tab_item(tab, cx));
            }
        }
        for group in groups {
            let group_tabs = self
                .tabs
                .iter()
                .filter(|tab| assignments.get(&tab.id) == Some(&group.id))
                .collect::<Vec<_>>();
            let group_id = group.id.clone();
            let toggle_id = group.id.clone();
            let menu_id = group.id.clone();
            let collapsed = self.collapsed_tab_groups.borrow().contains(&group.id);
            content_width += Self::tab_bar_text_width(&group.name) + 90.0;
            tabs = tabs.child(
                div()
                    .id(SharedString::from(format!("tab-group-{}", group.id)))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgbc(theme.accent))
                    .bg(rgba(theme.accent, 0.12))
                    .text_size(px(8.5))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.accent))
                    .cursor_pointer()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                            if event.click_count >= 2 {
                                this.close_tab_group(&toggle_id, cx);
                            } else {
                                this.toggle_tab_group(&toggle_id, cx);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            this.tab_group_menu = Some(menu_id.clone());
                            this.tab_menu = None;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_drop::<DraggedTab>(cx.listener(move |this, drag: &DraggedTab, _, cx| {
                        this.assign_tab_to_group(drag.id, Some(group_id.clone()), cx);
                    }))
                    .child(format!(
                        "{} {} ({})",
                        if collapsed { "▸" } else { "▾" },
                        group.name,
                        group_tabs.len()
                    )),
            );
            if collapsed {
                continue;
            }
            for tab in group_tabs {
                content_width += Self::tab_bar_text_width(&tab.title) + 76.0;
                tabs = tabs.child(self.render_tab_item(tab, cx));
            }
        }
        tabs = tabs.w(px(content_width.max(240.)));

        let can_scroll = f32::from(self.tab_scroll.max_offset().width) > 0.5 || self.tabs.len() > 3;
        let mut bar = div()
            .h(px(42.))
            .flex()
            .items_center()
            .bg(rgbc(theme.panel))
            .border_b_1()
            .border_color(rgbc(theme.border))
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                if event.modifiers.shift {
                    let delta = match event.delta {
                        ScrollDelta::Lines(delta) => f32::from(delta.y) * 28.0,
                        ScrollDelta::Pixels(delta) => f32::from(delta.y),
                    };
                    this.scroll_tab_bar(-delta, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .id("tab-bar-scroll")
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .child(tabs),
            );
        if can_scroll {
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .child(
                        div()
                            .id("tab-scroll-left")
                            .w(px(22.))
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgbc(theme.panel_alt)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.scroll_tab_bar(140.0, cx)),
                            )
                            .child("‹"),
                    )
                    .child(
                        div()
                            .id("tab-scroll-right")
                            .w(px(22.))
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgbc(theme.panel_alt)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.scroll_tab_bar(-140.0, cx)),
                            )
                            .child("›"),
                    ),
            );
        }
        bar
    }

    fn render_tab_group_menu(&self, group_id: &str, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(group) = self
            .tab_groups
            .borrow()
            .iter()
            .find(|group| group.id == group_id)
            .cloned()
        else {
            return div();
        };
        let count = self
            .tab_group_of
            .borrow()
            .values()
            .filter(|id| id.as_str() == group_id)
            .count();
        let close_id = group.id.clone();
        div()
            .px_2()
            .pb_2()
            .bg(rgbc(theme.panel))
            .border_b_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .w(px(560.))
                    .p_2()
                    .rounded_md()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr("Group actions")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgbc(theme.foreground))
                                    .child(group.name),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("tab-group-menu-close")
                                    .px_1()
                                    .rounded_sm()
                                    .text_color(rgbc(theme.muted))
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgbc(theme.danger)))
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.tab_group_menu = None;
                                            cx.notify();
                                        }),
                                    )
                                    .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(10.))
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr_args(
                                        "Closing this group also closes {count} tab(s).",
                                        &[("count", count.to_string())],
                                    )),
                            )
                            .child(primary_button(self.tr("Close group"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.close_tab_group(&close_id, cx);
                                }),
                            )),
                    ),
            )
    }

    fn render_tab_menu(&self, tab_id: TerminalId, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == tab_id) else {
            return div();
        };
        let groups = self.tab_groups.borrow().clone();
        let position = self.tabs.iter().position(|entry| entry.id == tab_id);
        let has_left = position.is_some_and(|index| index > 0);
        let has_right = position.is_some_and(|index| index + 1 < self.tabs.len());
        let rename_tab = tab_id;
        let detach_window = tab_id;
        let close_current = tab_id;
        let close_all = tab_id;
        let close_right = tab_id;
        let close_left = tab_id;
        let create_group = tab_id;
        let move_tab = tab_id;
        let button = |suffix: &str, label: String, enabled: bool, theme: &Theme| {
            div()
                .id(SharedString::from(format!("tab-menu-{suffix}")))
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.border))
                .text_size(px(10.5))
                .text_color(if enabled {
                    rgbc(theme.foreground)
                } else {
                    rgbc(theme.muted)
                })
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.background)))
                .child(label)
        };
        let mut join_chips = div().flex().items_center().gap_1().flex_wrap();
        for group in &groups {
            let group_id = group.id.clone();
            let label = group.name.clone();
            join_chips = join_chips.child(
                div()
                    .id(SharedString::from(format!("tab-menu-group-{}", group.id)))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgbc(theme.accent))
                    .text_size(px(10.))
                    .text_color(rgbc(theme.accent))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgbc(theme.background)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.assign_tab_to_group(move_tab, Some(group_id.clone()), cx);
                            this.tab_menu = None;
                            cx.notify();
                        }),
                    )
                    .child(label),
            );
        }
        join_chips = join_chips.child(
            div()
                .id("tab-menu-group-ungrouped")
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.border))
                .text_size(px(10.))
                .text_color(rgbc(theme.muted))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.background)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.assign_tab_to_group(move_tab, None, cx);
                        this.tab_menu = None;
                        cx.notify();
                    }),
                )
                .child(self.tr("Ungrouped")),
        );
        div()
            .px_2()
            .pb_2()
            .bg(rgbc(theme.panel))
            .border_b_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .w(px(700.))
                    .p_2()
                    .rounded_md()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr("Tab actions")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgbc(theme.foreground))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(tab.title.clone()),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("tab-menu-close")
                                    .px_1()
                                    .rounded_sm()
                                    .text_color(rgbc(theme.muted))
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgbc(theme.danger)))
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.tab_menu = None;
                                            cx.notify();
                                        }),
                                    )
                                    .child("×"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                button("rename-tab", self.tr("Rename"), true, theme)
                                    .w_full()
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_tab_rename_dialog(rename_tab, cx);
                                        }),
                                    ),
                            )
                            .child(
                                button("detach-window", self.tr("Open in new window"), true, theme)
                                    .w_full()
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_detached_terminal(detach_window, cx);
                                        }),
                                    ),
                            )
                            .child(
                                button("close-current", self.tr("Close current"), true, theme)
                                    .w_full()
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.close_tab_ids(vec![close_current], cx);
                                        }),
                                    ),
                            )
                            .child(
                                button("close-all", self.tr("Close all"), true, theme)
                                    .w_full()
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let _ = close_all;
                                            this.close_all_tabs(cx);
                                        }),
                                    ),
                            )
                            .child(
                                button(
                                    "close-right",
                                    self.tr("Close to the right"),
                                    has_right,
                                    theme,
                                )
                                .w_full()
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let _ = close_right;
                                        this.tab_menu = Some(close_right);
                                        this.close_tab_side(true, cx);
                                    }),
                                ),
                            )
                            .child(
                                button("close-left", self.tr("Close to the left"), has_left, theme)
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.tab_menu = Some(close_left);
                                            this.close_tab_side(false, cx);
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                button("create-group", self.tr("Create group"), true, theme)
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_tab_group_dialog_for_tab(create_group, cx);
                                            cx.notify();
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr("Join group:")),
                            )
                            .child(join_chips),
                    ),
            )
    }

    fn render_tab_item(&self, tab: &TabInfo, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = self.theme();
        let active = Some(tab.id) == self.active;
        let tab_id = tab.id;
        let dot = match &tab.status {
            TabStatus::Connected => rgbc(theme.success),
            TabStatus::Connecting => rgbc(theme.accent),
            TabStatus::Failed(_) => rgbc(theme.danger),
            TabStatus::Closed => rgbc(theme.muted),
        };
        let tab_theme = theme.clone();
        let drag_name = tab.title.clone();
        let drop_target = tab.id;
        let hover = self
            .tab_drag_hover
            .borrow()
            .as_ref()
            .is_some_and(|(target, _)| *target == tab.id);
        div()
            .id(SharedString::from(format!("tab-{}", tab.id)))
            .h(px(34.))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .rounded_md()
            .bg(if hover {
                rgba(theme.accent, 0.16)
            } else if active {
                rgbc(theme.background)
            } else {
                rgba(theme.panel_alt, 0.0)
            })
            .border_1()
            .border_color(if active {
                rgbc(theme.border)
            } else {
                rgba(theme.border, 0.0)
            })
            .cursor_pointer()
            .hover(|style| style.bg(rgbc(theme.panel_alt)))
            .on_drag(
                DraggedTab {
                    id: tab.id,
                    name: drag_name,
                },
                move |drag, _, _, cx| {
                    let theme = tab_theme.clone();
                    cx.new(|_| TabDragPreview {
                        name: drag.name.clone(),
                        theme,
                    })
                },
            )
            .on_drag_move::<DraggedTab>(cx.listener(
                move |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                    let after = event.event.position.y >= event.bounds.center().y;
                    this.tab_drag_hover.replace(Some((drop_target, after)));
                    cx.notify();
                },
            ))
            .on_drop::<DraggedTab>(cx.listener(move |this, drag: &DraggedTab, _, cx| {
                if drag.id != drop_target {
                    let after = this
                        .tab_drag_hover
                        .borrow()
                        .as_ref()
                        .filter(|(target, _)| *target == drop_target)
                        .map(|(_, after)| *after)
                        .unwrap_or(true);
                    let target_group = this.tab_group_of.borrow().get(&drop_target).cloned();
                    match target_group {
                        Some(group) => {
                            this.tab_group_of.borrow_mut().insert(drag.id, group);
                        }
                        None => {
                            this.tab_group_of.borrow_mut().remove(&drag.id);
                        }
                    }
                    this.workspace.move_tab(drag.id, drop_target, after);
                    this.sync(cx);
                }
                this.tab_drag_hover.replace(None);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| {
                    this.tab_menu = Some(tab_id);
                    this.session_menu = None;
                    this.group_menu = None;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.start_tab_tearoff_watch(tab_id, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    if event.click_count >= 2 {
                        this.close_tab_ids(vec![tab_id], cx);
                        return;
                    }
                    this.tab_menu = None;
                    this.workspace.select(tab_id);
                    this.pending_focus = Some(PendingFocus::Terminal);
                    let _ = window;
                    this.sync(cx);
                    cx.notify();
                }),
            )
            .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(dot))
            .child(
                div()
                    .max_w(px(180.))
                    .text_size(px(12.))
                    .text_color(if active {
                        rgbc(theme.foreground)
                    } else {
                        rgbc(theme.muted)
                    })
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(tab.title.clone()),
            )
            .child(
                div()
                    .id(SharedString::from(format!("close-{}", tab.id)))
                    .px_1()
                    .rounded_sm()
                    .text_size(px(12.))
                    .text_color(rgbc(theme.muted))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgbc(theme.danger)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.workspace.close(tab_id);
                            this.tab_group_of.borrow_mut().remove(&tab_id);
                            this.tab_drag_hover.replace(None);
                            this.sync(cx);
                            cx.notify();
                        }),
                    )
                    .child("×"),
            )
    }

    fn snippet_label(&self, name: &str) -> String {
        match name {
            "List files" | "Disk usage" | "Tail syslog" => self.tr(name),
            _ => name.to_string(),
        }
    }

    fn toggle_automation(&mut self, cx: &mut Context<Self>) {
        self.automation_open = !self.automation_open;
        if !self.automation_open {
            self.automation_fullscreen = false;
        }
        if self.automation_open {
            self.automation_error = None;
            self.refresh_automation_scripts(cx);
            if let Some(run_id) = self.automation_run_id {
                self.automation_run = self.automation.run_snapshot(run_id);
            }
            self.ensure_automation_editor(cx);
        }
        cx.notify();
    }

    fn ensure_automation_editor(&mut self, cx: &mut Context<Self>) {
        let theme = self.theme();
        if self.automation_editor.is_none() {
            self.automation_editor = Some(cx.new(|cx| {
                ScriptEditor::new(
                    rgbc(theme.foreground).into(),
                    rgbc(theme.muted).into(),
                    rgbc(theme.accent).into(),
                    rgbc(theme.danger).into(),
                    cx,
                )
            }));
        }
        let source = self.automation_source.clone();
        if let Some(editor) = self.automation_editor.clone() {
            editor.update(cx, |editor, cx| editor.set_value(source, cx));
        }
        self.automation_editor_revision = 0;
        self.validate_automation_editor(cx);
    }

    fn refresh_automation_scripts(&mut self, cx: &mut Context<Self>) {
        self.automation_scripts = self.automation.scripts();
        if self.automation_selected.as_ref().is_some_and(|id| {
            !self
                .automation_scripts
                .iter()
                .any(|script| &script.id == id)
        }) {
            self.automation_selected = None;
        }
        if self.automation_selected.is_none() {
            self.automation_selected = self
                .automation_scripts
                .first()
                .map(|script| script.id.clone());
        }
        self.reload_automation_source(cx);
    }

    fn validate_automation_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.automation_editor.clone() else {
            self.automation_diagnostic = None;
            return;
        };
        let revision = editor.read(cx).revision();
        if revision == self.automation_editor_revision {
            return;
        }
        let source = editor.read(cx).value().to_string();
        let diagnostic = self.automation.validate(&source);
        let line = diagnostic.as_ref().map(|diagnostic| diagnostic.line);
        editor.update(cx, |editor, cx| editor.set_error_line(line, cx));
        self.automation_diagnostic = diagnostic;
        self.automation_editor_revision = revision;
        cx.notify();
    }

    fn automation_diagnostic_text(&self) -> Option<String> {
        self.automation_diagnostic.as_ref().map(|diagnostic| {
            format!(
                "{} {} {}, {} {}: {}",
                self.tr("Syntax error"),
                self.tr("Line"),
                diagnostic.line,
                self.tr("Column"),
                diagnostic.column,
                diagnostic.message
            )
        })
    }

    fn automation_help_plain_text() -> String {
        [
            "send(text)                发送文本，不回车",
            "send_line(text)           发送文本并回车",
            "send_key(key)             enter/tab/escape/ctrl+c/up…",
            "expect(pattern, ms)       等待文本，返回 pattern/text/before",
            "expect_regex(pattern, ms) 正则等待",
            "expect_any([..], ms)      等待任意一个模式",
            "wait_idle(idle_ms, timeout) 等待输出静止",
            "read_screen() / read_scrollback(n) 读取终端文本",
            "sleep(ms) / log(msg) / fail(msg) 工具函数",
            "",
            "let m = expect_any([\"ok\", \"failed\"], 5000);",
            "if m.pattern == \"ok\" { log(\"done\"); }",
            "// 监听仅在 send/send_line 之前开始",
            "// expect 只匹配本次发送后的新输出",
        ]
        .join("\n")
    }

    fn render_automation_help(&self, _compact: bool) -> impl IntoElement {
        let theme = self.theme();
        div()
            .p_2()
            .rounded_md()
            .bg(rgbc(theme.panel))
            .border_1()
            .border_color(rgbc(theme.border))
            .child(self.automation_help.clone())
    }

    /// Reload the selected script from disk for each run. If the editor has
    /// unsaved edits, save those first; otherwise external file changes win.
    fn sync_automation_source_from_disk(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(script) = self.automation_selected_script() else {
            self.automation_error = Some(self.tr("Select a script first."));
            return false;
        };
        let disk_source = match std::fs::read_to_string(&script.path) {
            Ok(source) => source
                .strip_prefix('\u{feff}')
                .unwrap_or(&source)
                .to_string(),
            Err(error) => {
                self.automation_error = Some(format!("Could not read script file: {error}"));
                return false;
            }
        };
        let editor_value = self
            .automation_editor
            .as_ref()
            .map(|editor| editor.read(cx).value().to_string());
        let source = match editor_value {
            Some(value) if value != self.automation_source => {
                if let Err(error) = std::fs::write(&script.path, &value) {
                    self.automation_error = Some(format!("Could not save script file: {error}"));
                    return false;
                }
                self.automation_source = value.clone();
                value
            }
            Some(_) => {
                self.automation_source = disk_source.clone();
                if let Some(editor) = self.automation_editor.clone() {
                    editor.update(cx, |editor, cx| editor.set_value(disk_source.clone(), cx));
                }
                self.automation_editor_revision = 0;
                disk_source
            }
            None => {
                self.automation_source = disk_source.clone();
                disk_source
            }
        };
        let diagnostic = self.automation.validate(&source);
        if let Some(editor) = self.automation_editor.clone() {
            let line = diagnostic.as_ref().map(|diagnostic| diagnostic.line);
            editor.update(cx, |editor, cx| editor.set_error_line(line, cx));
        }
        self.automation_diagnostic = diagnostic;
        self.automation_error = None;
        true
    }

    fn reload_automation_source(&mut self, cx: &mut Context<Self>) {
        self.automation_source = self
            .automation_selected
            .as_ref()
            .and_then(|id| self.automation.script_source(id))
            .unwrap_or_default();
        let source = self.automation_source.clone();
        if let Some(editor) = self.automation_editor.clone() {
            editor.update(cx, |editor, cx| editor.set_value(source, cx));
        }
        self.automation_editor_revision = 0;
        self.automation_diagnostic = None;
        self.validate_automation_editor(cx);
        cx.notify();
    }

    fn save_automation_source(&mut self, cx: &mut Context<Self>) {
        let Some(script) = self.automation_selected_script() else {
            self.automation_error = Some(self.tr("Select a script first."));
            cx.notify();
            return;
        };
        let Some(editor) = self.automation_editor.clone() else {
            return;
        };
        let source = editor.read(cx).value().to_string();
        let diagnostic = self.automation.validate(&source);
        let line = diagnostic.as_ref().map(|diagnostic| diagnostic.line);
        editor.update(cx, |editor, cx| editor.set_error_line(line, cx));
        self.automation_diagnostic = diagnostic;
        match std::fs::write(&script.path, &source) {
            Ok(()) => {
                self.automation_source = source;
                self.automation_error = None;
            }
            Err(error) => self.automation_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn select_automation_script(&mut self, id: String, cx: &mut Context<Self>) {
        self.automation_selected = Some(id);
        self.reload_automation_source(cx);
    }

    fn cycle_automation_script(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.automation_scripts.is_empty() {
            return;
        }
        let current = self
            .automation_selected
            .as_ref()
            .and_then(|id| {
                self.automation_scripts
                    .iter()
                    .position(|script| &script.id == id)
            })
            .unwrap_or(0) as isize;
        let index = (current + delta).rem_euclid(self.automation_scripts.len() as isize) as usize;
        self.automation_selected = Some(self.automation_scripts[index].id.clone());
        self.reload_automation_source(cx);
    }

    fn automation_selected_script(&self) -> Option<ScriptInfo> {
        self.automation_selected.as_ref().and_then(|id| {
            self.automation_scripts
                .iter()
                .find(|script| &script.id == id)
                .cloned()
        })
    }

    fn create_automation_script(&mut self, cx: &mut Context<Self>) {
        match self.automation.create_script("script") {
            Ok(script) => {
                self.automation_selected = Some(script.id.clone());
                self.refresh_automation_scripts(cx);
                self.open_automation_editor(&script.path);
            }
            Err(error) => self.automation_error = Some(error),
        }
        cx.notify();
    }

    fn edit_automation_script(&mut self, cx: &mut Context<Self>) {
        if let Some(script) = self.automation_selected_script() {
            self.open_automation_editor(&script.path);
        }
        cx.notify();
    }

    fn open_automation_editor(&self, path: &str) {
        let _ = self.try_open_automation_editor_with(&self.settings.editor_command, path);
    }

    fn try_open_automation_editor_with(
        &self,
        program: &str,
        path: &str,
    ) -> std::result::Result<(), String> {
        let program = program.trim();
        let program = if program.is_empty() {
            "notepad.exe"
        } else {
            program
        };
        #[cfg(target_os = "windows")]
        {
            let lower = program.to_ascii_lowercase();
            let through_cmd = lower == "code"
                || lower == "zed"
                || lower.ends_with(".cmd")
                || lower.ends_with(".bat");
            let mut command = if through_cmd {
                let mut command = std::process::Command::new("cmd.exe");
                command.arg("/C").arg(program);
                if lower == "code" {
                    command.arg("--reuse-window");
                }
                command.arg(path);
                command
            } else {
                let mut command = std::process::Command::new(program);
                command.arg(path);
                command
            };
            return command
                .spawn()
                .map(|_| ())
                .map_err(|error| error.to_string());
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::process::Command::new(program)
                .arg(path)
                .spawn()
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
    }

    fn choose_automation_editor(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(self.tr("Choose editor program").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.settings.editor_command = path.to_string_lossy().into_owned();
                if let Err(error) = this.sessions.save_settings(this.settings.clone()) {
                    this.automation_error = Some(error);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn launch_automation_editor(&mut self, program: &str, cx: &mut Context<Self>) {
        if let Some(script) = self.automation_selected_script() {
            if let Err(error) = self.try_open_automation_editor_with(program, &script.path) {
                self.automation_error = Some(format!("{}: {error}", program));
            }
        }
        cx.notify();
    }

    fn ensure_automation_log(&mut self, cx: &mut Context<Self>) {
        let theme = self.theme();
        let text = self
            .automation_run
            .as_ref()
            .map(|run| {
                run.logs
                    .iter()
                    .map(|log| {
                        format!(
                            "[{}] {}",
                            match log.level {
                                ScriptLogLevel::Info => "info",
                                ScriptLogLevel::Warning => "warn",
                                ScriptLogLevel::Error => "error",
                            },
                            log.message
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if self.automation_log.is_none() {
            self.automation_log = Some(cx.new(|cx| {
                SelectableText::new(
                    0,
                    self.automation_log_owner.clone(),
                    text.clone(),
                    rgbc(theme.muted),
                    10.0,
                    rgbc(theme.selection),
                    cx,
                )
            }));
        } else if let Some(log) = self.automation_log.clone() {
            log.update(cx, |log, cx| log.set_text(text, cx));
        }
    }

    fn open_automation_folder(&mut self, cx: &mut Context<Self>) {
        let dir = self.automation.scripts_dir();
        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(dir).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        cx.notify();
    }

    fn start_automation(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.automation_selected.clone() else {
            self.automation_error = Some(self.tr("Select a script first."));
            cx.notify();
            return;
        };
        let Some(tab) = self.active else {
            self.automation_error = Some(self.tr("Open a terminal tab first."));
            cx.notify();
            return;
        };
        if !self.sync_automation_source_from_disk(cx) {
            cx.notify();
            return;
        }
        if let Some(diagnostic) = self.automation_diagnostic.as_ref() {
            self.automation_error = Some(format!(
                "{} {} {}, {} {}: {}",
                self.tr("Syntax error"),
                self.tr("Line"),
                diagnostic.line,
                self.tr("Column"),
                diagnostic.column,
                diagnostic.message
            ));
            cx.notify();
            return;
        }
        match self.automation.run(&id, tab) {
            Ok(run) => {
                self.automation_run_id = Some(run.run_id);
                self.automation_run = Some(run);
                self.automation_error = None;
                self.automation_tick(cx);
            }
            Err(error) => self.automation_error = Some(error),
        }
        cx.notify();
    }

    fn stop_automation(&mut self, cx: &mut Context<Self>) {
        let run_id = self
            .automation_run_id
            .or_else(|| self.automation_run.as_ref().map(|run| run.run_id));
        if let Some(run_id) = run_id {
            self.automation.stop(run_id);
            self.automation_run = self.automation.run_snapshot(run_id);
        }
        cx.notify();
    }

    fn automation_tick(&mut self, cx: &mut Context<Self>) {
        self.automation.pump();
        let Some(run_id) = self.automation_run_id else {
            return;
        };
        let Some(run) = self.automation.run_snapshot(run_id) else {
            return;
        };
        if run.status == RunStatus::Running {
            if let Some(text) = self.workspace.history_text(run.terminal) {
                self.automation.update_terminal(run.terminal, text);
            }
        }
        let changed = self.automation_run.as_ref().is_none_or(|previous| {
            previous.status != run.status
                || previous.logs.len() != run.logs.len()
                || previous.current_line != run.current_line
                || previous.error != run.error
        });
        if let Some(editor) = self.automation_editor.clone() {
            let line = (run.current_line > 0 && run.status == RunStatus::Running)
                .then_some(run.current_line);
            editor.update(cx, |editor, cx| editor.set_active_line(line, cx));
        }
        self.automation_run = Some(run);
        if changed {
            // Keep the quick bar's running stop control up to date even when
            // the automation panel is closed.
            cx.notify();
        }
    }

    fn on_automation_event(&mut self, event: AutomationEvent, cx: &mut Context<Self>) {
        match event {
            AutomationEvent::Changed { run_id } => {
                if self.automation_run_id == Some(run_id)
                    || self
                        .automation_run
                        .as_ref()
                        .is_some_and(|run| run.run_id == run_id)
                {
                    self.automation_run = self.automation.run_snapshot(run_id);
                    self.automation_tick(cx);
                    if self.automation_open {
                        cx.notify();
                    }
                } else if let Some(run) = self.automation.active_run() {
                    self.automation_run_id = Some(run.run_id);
                    self.automation_run = Some(run);
                    self.automation_tick(cx);
                }
            }
            AutomationEvent::ScriptsChanged => {
                self.automation_scripts = self.automation.scripts();
                if self.automation_selected.is_some() {
                    self.reload_automation_source(cx);
                }
                if self.automation_open {
                    self.ensure_automation_editor(cx);
                }
                cx.notify();
            }
        }
    }

    fn open_b64_upload(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            self.set_notice(
                NoticeLevel::Warning,
                self.tr("Open a terminal tab before sending a file."),
            );
            return;
        };
        self.b64_upload_open = true;
        self.b64_upload_source = None;
        self.b64_upload_size = 0;
        self.b64_upload_error = None;
        self.b64_uploading = false;
        self.b64_upload_status = None;
        self.b64_upload_cancel = Rc::new(Cell::new(false));
        self.b64_upload_temp_path = None;
        self.b64_upload_tab = Some(tab);
        self.b64_upload_temp_input
            .update(cx, |input, cx| input.set_value("/tmp", cx));
        self.b64_upload_dest_input
            .update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn close_b64_upload(&mut self, cx: &mut Context<Self>) {
        if self.b64_uploading {
            self.cancel_b64_upload(cx);
        }
        self.b64_upload_open = false;
        self.b64_upload_status = None;
        cx.notify();
    }

    fn pick_b64_upload_source(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(self.tr("Select a file to send").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            let _ = this.update(cx, |app, cx| {
                app.b64_upload_source = Some(path.clone());
                app.b64_upload_size = size;
                app.b64_upload_error = None;
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file");
                app.b64_upload_dest_input
                    .update(cx, |input, cx| input.set_value(format!("/tmp/{name}"), cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn start_b64_upload(&mut self, cx: &mut Context<Self>) {
        if self.b64_uploading {
            return;
        }
        let Some(source) = self.b64_upload_source.clone() else {
            self.b64_upload_error = Some(self.tr("Choose the local file to send."));
            cx.notify();
            return;
        };
        let temp_dir = self
            .b64_upload_temp_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let destination = self
            .b64_upload_dest_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if temp_dir.is_empty() || destination.is_empty() {
            self.b64_upload_error =
                Some(self.tr("Temporary directory and destination are required."));
            cx.notify();
            return;
        }
        let Some(tab) = self.active else {
            self.b64_upload_error = Some(self.tr("Open a terminal tab before sending a file."));
            cx.notify();
            return;
        };
        self.b64_uploading = true;
        self.b64_upload_error = None;
        self.b64_upload_status = Some(self.tr("Reading local file…"));
        self.b64_upload_cancel = Rc::new(Cell::new(false));
        self.b64_upload_tab = Some(tab);
        cx.notify();

        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_string();
        let task = cx.background_executor().spawn(async move {
            let bytes = std::fs::read(&source).map_err(|error| error.to_string())?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let mut payload = String::with_capacity(encoded.len() + encoded.len() / 76 + 2);
            for chunk in encoded.as_bytes().chunks(76) {
                payload.push_str(std::str::from_utf8(chunk).unwrap_or(""));
                payload.push('\n');
            }
            Ok::<String, String>(payload)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| match result {
                Ok(payload) => {
                    if app.b64_upload_cancel.get() {
                        app.b64_uploading = false;
                        app.b64_upload_status = None;
                        app.set_notice(NoticeLevel::Info, app.tr("Transfer cancelled."));
                        cx.notify();
                        return;
                    }
                    app.begin_b64_upload_payload(tab, temp_dir, destination, name, payload, cx);
                }
                Err(error) => {
                    app.b64_uploading = false;
                    app.b64_upload_status = None;
                    app.b64_upload_error = Some(
                        app.tr_args("Could not read local file: {error}", &[("error", error)]),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn begin_b64_upload_payload(
        &mut self,
        tab: TerminalId,
        temp_dir: String,
        destination: String,
        name: String,
        payload: String,
        cx: &mut Context<Self>,
    ) {
        if !self.b64_uploading || self.b64_upload_tab != Some(tab) {
            return;
        }
        let temp_file = format!(
            "{}/xcord-b64-{}-{}.part",
            temp_dir.trim_end_matches('/'),
            epoch_seconds(),
            sanitize_filename(&name)
        );
        self.b64_upload_temp_path = Some(temp_file.clone());
        let temp_quoted = shell_quote(&temp_file);
        let dest_quoted = shell_quote(&destination);
        let dir_quoted = shell_quote(&temp_dir);
        let command = format!(
            "stty -echo; mkdir -p {dir_quoted}; mkdir -p \"$(dirname {dest_quoted})\"; base64 -d > {temp_quoted}; s=$?; if [ $s -eq 0 ]; then mv {temp_quoted} {dest_quoted}; s=$?; fi; stty echo; echo __XCORD_B64_DONE__:$s"
        );
        self.workspace.write(tab, command.as_bytes());
        self.workspace.write(tab, b"\r");
        self.b64_upload_status = Some(self.tr("Transferring…"));
        let workspace = self.workspace.clone();
        let cancel = self.b64_upload_cancel.clone();
        let total = payload.len();
        let fallback_temp = temp_file.clone();
        cx.spawn(async move |this, cx| {
            Timer::after(Duration::from_millis(250)).await;
            let bytes = payload.as_bytes();
            let mut sent = 0;
            let mut chunks = 0usize;
            while sent < total {
                if cancel.get() {
                    workspace.write(tab, b"\x03");
                    Timer::after(Duration::from_millis(250)).await;
                    workspace.write(
                        tab,
                        format!("stty echo; rm -f {}\r", shell_quote(&fallback_temp)).as_bytes(),
                    );
                    let _ = this.update(cx, |app, cx| {
                        app.b64_uploading = false;
                        app.b64_upload_temp_path = None;
                        app.b64_upload_status = None;
                        app.b64_upload_open = false;
                        app.set_notice(NoticeLevel::Info, app.tr("Transfer cancelled."));
                        cx.notify();
                    });
                    return;
                }
                let end = (sent + 4096).min(total);
                workspace.write(tab, &bytes[sent..end]);
                sent = end;
                chunks += 1;
                if chunks % 8 == 0 {
                    Timer::after(Duration::from_millis(4)).await;
                }
                if chunks % 24 == 0 {
                    let percent = if total == 0 {
                        100
                    } else {
                        (sent * 100 / total).min(100)
                    };
                    let _ = this.update(cx, |app, cx| {
                        app.b64_upload_status = Some(app.tr_args(
                            "Transferring… {percent}%",
                            &[("percent", percent.to_string())],
                        ));
                        cx.notify();
                    });
                }
            }
            workspace.write(tab, b"\x04");
            let deadline = Instant::now() + Duration::from_secs(600);
            loop {
                Timer::after(Duration::from_millis(300)).await;
                if cancel.get() {
                    workspace.write(tab, b"\x03");
                    Timer::after(Duration::from_millis(250)).await;
                    workspace.write(
                        tab,
                        format!("stty echo; rm -f {}\r", shell_quote(&fallback_temp)).as_bytes(),
                    );
                    let _ = this.update(cx, |app, cx| {
                        app.b64_uploading = false;
                        app.b64_upload_temp_path = None;
                        app.b64_upload_status = None;
                        app.b64_upload_open = false;
                        app.set_notice(NoticeLevel::Info, app.tr("Transfer cancelled."));
                        cx.notify();
                    });
                    return;
                }
                let done = workspace.snapshot(tab).and_then(|snapshot| {
                    snapshot.lines.iter().rev().find_map(|line| {
                        line.text
                            .find("__XCORD_B64_DONE__:")
                            .and_then(|index| {
                                line.text[index + "__XCORD_B64_DONE__:".len()..]
                                    .split_whitespace()
                                    .next()
                            })
                            .and_then(|status| status.parse::<i32>().ok())
                    })
                });
                if let Some(status) = done {
                    let _ = this.update(cx, |app, cx| {
                        app.b64_uploading = false;
                        app.b64_upload_status = None;
                        app.b64_upload_temp_path = None;
                        if status == 0 {
                            app.b64_upload_open = false;
                            app.set_notice(
                                NoticeLevel::Success,
                                app.tr_args(
                                    "Base64 transfer complete: {path}",
                                    &[("path", destination.clone())],
                                ),
                            );
                        } else {
                            app.b64_upload_error = Some(app.tr_args(
                                "Remote transfer failed with status {status}.",
                                &[("status", status.to_string())],
                            ));
                        }
                        cx.notify();
                    });
                    return;
                }
                if Instant::now() >= deadline {
                    workspace.write(tab, b"\x03");
                    Timer::after(Duration::from_millis(250)).await;
                    workspace.write(
                        tab,
                        format!("stty echo; rm -f {}\r", shell_quote(&fallback_temp)).as_bytes(),
                    );
                    let _ = this.update(cx, |app, cx| {
                        app.b64_uploading = false;
                        app.b64_upload_status = None;
                        app.b64_upload_temp_path = None;
                        app.b64_upload_error = Some(app.tr("Remote transfer timed out."));
                        cx.notify();
                    });
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn cancel_b64_upload(&mut self, cx: &mut Context<Self>) {
        self.b64_upload_cancel.set(true);
        self.b64_upload_status = Some(self.tr("Cancelling…"));
        cx.notify();
    }

    fn automation_status(&self, status: RunStatus) -> String {
        match status {
            RunStatus::Running => self.tr("Script running"),
            RunStatus::Success => self.tr("Script succeeded"),
            RunStatus::Failed => self.tr("Script failed"),
            RunStatus::Stopped => self.tr("Script stopped"),
        }
    }

    fn render_automation_panel(&mut self, cx: &mut Context<Self>) -> Div {
        self.validate_automation_editor(cx);
        self.ensure_automation_log(cx);
        let theme = self.theme();
        let selected = self.automation_selected_script();
        let running = self
            .automation_run
            .as_ref()
            .is_some_and(|run| run.status == RunStatus::Running);
        let status = self
            .automation_run
            .as_ref()
            .map(|run| self.automation_status(run.status))
            .unwrap_or_else(|| self.tr("Idle"));
        let current_line = self
            .automation_run
            .as_ref()
            .map(|run| run.current_line)
            .unwrap_or(0);
        let target = self
            .active
            .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
            .map(|tab| tab.title.clone())
            .unwrap_or_else(|| self.tr("No active terminal"));
        let editor = self.automation_editor.clone();
        div()
            .w(px(self.settings.automation_width.clamp(320.0, 760.0)))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgbc(theme.panel_alt))
            .border_l_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .h(px(42.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgbc(theme.border))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Terminal automation")),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(if running {
                                rgbc(theme.accent)
                            } else {
                                rgbc(theme.muted)
                            })
                            .child(if current_line > 0 {
                                format!("{status} · {} {current_line}", self.tr("Line"))
                            } else {
                                status
                            }),
                    )
                    .child(div().flex_1())
                    .child(self.tiny_text_button(self.tr("Edit with AI"), cx, |this, cx| {
                        let name = this
                            .automation_selected_script()
                            .map(|script| script.name)
                            .unwrap_or_else(|| "new script".to_string());
                        let source = this
                            .automation_editor
                            .as_ref()
                            .map(|editor| editor.read(cx).value().to_string())
                            .unwrap_or_else(|| this.automation_source.clone());
                        let prompt = format!(
                            "I am editing the Xcord automation script `{name}`.\n\n                             Current source:\n```rhai\n{source}\n```\n\n                             Review it and help me generate or modify it. When I ask for a change,                              return the complete replacement script. If writes are allowed, use the                              automation_write_script or automation_create_script tool to apply it."
                        );
                        this.ai_open = true;
                        this.ai_input
                            .update(cx, |input, cx| input.set_value(prompt, cx));
                        this.pending_focus = Some(PendingFocus::AiInput);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id("automation-fullscreen")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.accent)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.automation_fullscreen = true;
                                    cx.notify();
                                }),
                            )
                            .child(self.tr("Fullscreen")),
                    )
                    .child(
                        div()
                            .id("automation-panel-close")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.automation_open = false;
                                    this.automation_fullscreen = false;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(11.))
                                    .text_color(rgbc(theme.foreground))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(
                                        selected
                                            .as_ref()
                                            .map(|script| script.name.clone())
                                            .unwrap_or_else(|| self.tr("No script selected.")),
                                    ),
                            )
                            .child(self.tiny_button("‹", cx, |this, cx| {
                                this.cycle_automation_script(-1, cx)
                            }))
                            .child(self.tiny_button("›", cx, |this, cx| {
                                this.cycle_automation_script(1, cx)
                            }))
                            .child(small_button(self.tr("New"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.create_automation_script(cx)),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .child(format!("{}: {target}", self.tr("Target")))
                            .child(div().flex_1())
                            .child(format!("{} {current_line}", self.tr("Line"))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(primary_button(self.tr("Save"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.save_automation_source(cx)),
                            ))
                            .child(small_button(self.tr("Reload"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.reload_automation_source(cx)),
                            ))
                            .child(primary_button(self.tr("Run script"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.start_automation(cx)),
                            ))
                            .child(small_button(self.tr("Stop script"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.stop_automation(cx)),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(9.))
                            .text_color(rgbc(theme.muted))
                            .child(self.tr("External editor"))
                            .child(self.tiny_text_button("VS Code", cx, |this, cx| {
                                this.launch_automation_editor("code", cx)
                            }))
                            .child(self.tiny_text_button("Zed", cx, |this, cx| {
                                this.launch_automation_editor("zed", cx)
                            }))
                            .child(self.tiny_text_button("Notepad", cx, |this, cx| {
                                this.launch_automation_editor("notepad.exe", cx)
                            }))
                            .child(self.tiny_text_button(self.tr("Choose…"), cx, |this, cx| {
                                this.choose_automation_editor(cx)
                            }))
                            .child(div().flex_1())
                            .child(self.tiny_text_button(self.tr("Custom"), cx, |this, cx| {
                                let program = this.settings.editor_command.clone();
                                this.launch_automation_editor(&program, cx)
                            })),
                    )
                    .when_some(self.automation_error.clone(), |panel, error| {
                        panel.child(
                            div()
                                .text_size(px(9.5))
                                .text_color(rgbc(theme.danger))
                                .child(error),
                        )
                    })
                    .when_some(self.automation_diagnostic_text(), |panel, error| {
                        panel.child(
                            div()
                                .text_size(px(9.5))
                                .text_color(rgbc(theme.danger))
                                .child(error),
                        )
                    })
                    .when(
                        self.automation_diagnostic.is_none() && self.automation_editor.is_some(),
                        |panel| {
                            panel.child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgbc(theme.success))
                                    .child(self.tr("Syntax check passed")),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr("Syntax help")),
                            )
                            .child(div().flex_1())
                            .child(self.tiny_text_button(
                                if self.automation_help_open {
                                    self.tr("Hide")
                                } else {
                                    self.tr("Show")
                                },
                                cx,
                                |this, cx| {
                                    this.automation_help_open = !this.automation_help_open;
                                    cx.notify();
                                },
                            )),
                    )
                    .when(self.automation_help_open, |panel| {
                        panel.child(
                            div()
                                .id("automation-panel-help-scroll")
                                .max_h(px(190.))
                                .overflow_y_scroll()
                                .child(self.render_automation_help(true)),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .mx_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .bg(rgbc(theme.panel))
                    .child(if let Some(editor) = editor {
                        div().size_full().child(editor)
                    } else {
                        div()
                            .p_3()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .child(self.tr("No script selected."))
                    }),
            )
            .child(self.render_resize_handle(ResizeKind::AutomationLog, cx))
            .child(
                div()
                    .h(px(self.settings.automation_log_height.clamp(70.0, 420.0)))
                    .mx_3()
                    .my_2()
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(9.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.muted))
                            .child(self.tr("Logs")),
                    )
                    .child(
                        div()
                            .id("automation-panel-log-scroll")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .px_2()
                            .child(if let Some(log) = self.automation_log.clone() {
                                div().size_full().child(log)
                            } else {
                                div()
                            }),
                    ),
            )
    }

    fn tiny_button(
        &self,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Div {
        let action = Rc::new(action);
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgbc(self.theme().border))
            .text_size(px(10.))
            .text_color(rgbc(self.theme().muted))
            .cursor_pointer()
            .hover(|style| style.bg(rgbc(self.theme().panel)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| action(this, cx)),
            )
            .child(label.into())
    }

    fn tiny_text_button(
        &self,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Div {
        let action = Rc::new(action);
        div()
            .px_1()
            .py_1()
            .rounded_sm()
            .text_size(px(9.))
            .text_color(rgbc(self.theme().accent))
            .cursor_pointer()
            .hover(|style| style.bg(rgbc(self.theme().panel)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| action(this, cx)),
            )
            .child(label.into())
    }

    fn render_automation(&mut self, cx: &mut Context<Self>) -> Div {
        self.validate_automation_editor(cx);
        self.ensure_automation_log(cx);
        let theme = self.theme();
        let editor_entity = self.automation_editor.clone();
        let log_entity = self.automation_log.clone();
        let mut scripts = div()
            .id("automation-scripts")
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll();
        if self.automation_scripts.is_empty() {
            scripts = scripts.child(
                div()
                    .p_2()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("No scripts yet.")),
            );
        }
        for script in &self.automation_scripts {
            let id = script.id.clone();
            let selected = self.automation_selected.as_deref() == Some(script.id.as_str());
            let path = script.path.clone();
            scripts = scripts.child(
                div()
                    .id(SharedString::from(format!(
                        "automation-script-{}",
                        script.id
                    )))
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if selected {
                        rgbc(theme.accent)
                    } else {
                        rgba(theme.border, 0.0)
                    })
                    .bg(if selected {
                        rgba(theme.accent, 0.12)
                    } else {
                        rgba(theme.panel_alt, 0.0)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(rgbc(theme.panel_alt)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                            if event.click_count >= 2 {
                                this.open_automation_editor(&path);
                            } else {
                                this.select_automation_script(id.clone(), cx);
                            }
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgbc(theme.foreground))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(script.name.clone()),
                    ),
            );
        }
        let selected = self.automation_selected_script();
        let target = self
            .active
            .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
            .map(|tab| tab.title.clone())
            .unwrap_or_else(|| self.tr("No active terminal"));
        let running = self
            .automation_run
            .as_ref()
            .is_some_and(|run| run.status == RunStatus::Running);
        let status = self
            .automation_run
            .as_ref()
            .map(|run| self.automation_status(run.status))
            .unwrap_or_else(|| self.tr("Idle"));
        let current_line = self
            .automation_run
            .as_ref()
            .map(|run| run.current_line)
            .unwrap_or(0);
        let script_path = selected
            .as_ref()
            .map(|script| script.path.clone())
            .unwrap_or_default();
        div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgbc(theme.panel))
            .child(
                div()
                    .h(px(48.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgbc(theme.border))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Terminal automation")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgbc(theme.muted))
                            .child("Rhai"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgbc(theme.muted))
                            .child(format!("{}: {target}", self.tr("Target"))),
                    )
                    .child(
                        div()
                            .id("automation-exit-fullscreen")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.accent)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.automation_fullscreen = false;
                                    cx.notify();
                                }),
                            )
                            .child(self.tr("Exit fullscreen")),
                    )
                    .child(
                        div()
                            .id("automation-close")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.automation_open = false;
                                    this.automation_fullscreen = false;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .p_3()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .w(px(280.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(scripts)
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(
                                        primary_button(self.tr("New script"), theme).on_mouse_up(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.create_automation_script(cx)
                                            }),
                                        ),
                                    )
                                    .child(small_button(self.tr("Refresh"), theme).on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.refresh_automation_scripts(cx)
                                        }),
                                    ))
                                    .child(
                                        small_button(self.tr("Open folder"), theme).on_mouse_up(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.open_automation_folder(cx)
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .text_size(px(11.5))
                                            .text_color(rgbc(theme.foreground))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(script_path),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(if running {
                                                rgbc(theme.accent)
                                            } else {
                                                rgbc(theme.muted)
                                            })
                                            .child(if current_line > 0 {
                                                format!(
                                                    "{status} · {} {current_line}",
                                                    self.tr("Line")
                                                )
                                            } else {
                                                status
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(primary_button(self.tr("Save"), theme).on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.save_automation_source(cx)
                                        }),
                                    ))
                                    .child(
                                        secondary_button(self.tr("Edit external"), theme)
                                            .on_mouse_up(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.edit_automation_script(cx)
                                                }),
                                            ),
                                    )
                                    .child(secondary_button(self.tr("Reload"), theme).on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.reload_automation_source(cx)
                                        }),
                                    ))
                                    .child(
                                        primary_button(self.tr("Run script"), theme).on_mouse_up(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| this.start_automation(cx)),
                                        ),
                                    )
                                    .child(small_button(self.tr("Stop script"), theme).on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| this.stop_automation(cx)),
                                    ))
                                    .child(div().flex_1())
                                    .child(self.tiny_text_button("VS Code", cx, |this, cx| {
                                        this.launch_automation_editor("code", cx)
                                    }))
                                    .child(self.tiny_text_button("Zed", cx, |this, cx| {
                                        this.launch_automation_editor("zed", cx)
                                    }))
                                    .child(self.tiny_text_button("Notepad", cx, |this, cx| {
                                        this.launch_automation_editor("notepad.exe", cx)
                                    }))
                                    .child(self.tiny_text_button(
                                        self.tr("Choose…"),
                                        cx,
                                        |this, cx| this.choose_automation_editor(cx),
                                    )),
                            )
                            .when_some(self.automation_error.clone(), |panel, error| {
                                panel.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgbc(theme.danger))
                                        .child(error),
                                )
                            })
                            .when_some(self.automation_diagnostic_text(), |panel, error| {
                                panel.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgbc(theme.danger))
                                        .child(error),
                                )
                            })
                            .when(
                                self.automation_diagnostic.is_none()
                                    && self.automation_editor.is_some(),
                                |panel| {
                                    panel.child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(rgbc(theme.success))
                                            .child(self.tr("Syntax check passed")),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.))
                                    .flex()
                                    .flex_col()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgbc(theme.border))
                                    .child(if let Some(editor) = editor_entity.clone() {
                                        div().size_full().child(editor)
                                    } else {
                                        div()
                                            .p_3()
                                            .text_size(px(10.5))
                                            .text_color(rgbc(theme.muted))
                                            .child(self.tr("No script selected."))
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(rgbc(theme.muted))
                                            .child(self.tr("Logs")),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .text_size(px(9.5))
                                            .text_color(rgbc(theme.muted))
                                            .child(format!(
                                                "{}  {}",
                                                selected.map(|s| s.name).unwrap_or_default(),
                                                self.automation_run
                                                    .as_ref()
                                                    .map(|run| run.script_name.clone())
                                                    .unwrap_or_default()
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("automation-fullscreen-logs")
                                    .h(px(190.))
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgbc(theme.border))
                                    .overflow_y_scroll()
                                    .p_1()
                                    .child(if let Some(log) = log_entity.clone() {
                                        div().size_full().child(log)
                                    } else {
                                        div()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr("Syntax help")),
                            )
                            .child(
                                div()
                                    .id("automation-fullscreen-help")
                                    .h(px(180.))
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgbc(theme.border))
                                    .overflow_y_scroll()
                                    .child(self.render_automation_help(false)),
                            ),
                    ),
            )
    }

    fn render_b64_upload(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let source = self
            .b64_upload_source
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.tr("No file selected"));
        let large = self.b64_upload_size > 1_048_576;
        div()
            .w(px(640.))
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(15.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Base64 file transfer")),
                    )
                    .child(
                        div()
                            .id("b64-upload-close")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.close_b64_upload(cx)),
                            )
                            .child("×"),
                    ),
            )
            .child(self.b64_upload_label(self.tr("Local file"), theme))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(30.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .bg(rgbc(theme.panel_alt))
                            .border_1()
                            .border_color(rgbc(theme.border))
                            .text_size(px(10.5))
                            .text_color(rgbc(theme.muted))
                            .child(source),
                    )
                    .child(small_button(self.tr("Browse…"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.pick_b64_upload_source(cx)),
                    )),
            )
            .when(large, |panel| {
                panel.child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgbc(theme.accent))
                        .child(self.tr_args(
                            "The file is large ({size}). Base64 transfer may take a long time.",
                            &[("size", format_size(self.b64_upload_size))],
                        )),
                )
            })
            .child(self.b64_upload_label(self.tr("Remote temp directory"), theme))
            .child(self.b64_upload_input(self.b64_upload_temp_input.clone(), theme))
            .child(self.b64_upload_label(self.tr("Destination file"), theme))
            .child(self.b64_upload_input(self.b64_upload_dest_input.clone(), theme))
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr(
                        "The file is sent as Base64 through the terminal and decoded on the remote host.",
                    )),
            )
            .when_some(self.b64_upload_error.clone(), |panel, error| {
                panel.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgbc(theme.danger))
                        .child(error),
                )
            })
            .when_some(self.b64_upload_status.clone(), |panel, status| {
                panel.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgbc(theme.accent))
                        .child(status),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(secondary_button(self.tr("Close"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close_b64_upload(cx)),
                    ))
                    .when(self.b64_uploading, |actions| {
                        actions.child(primary_button(self.tr("Cancel"), theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.cancel_b64_upload(cx)),
                        ))
                    })
                    .when(!self.b64_uploading, |actions| {
                        actions.child(primary_button(self.tr("Start transfer"), theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.start_b64_upload(cx)),
                        ))
                    }),
            )
    }

    fn b64_upload_label(&self, label: String, theme: &Theme) -> Div {
        div()
            .text_size(px(10.5))
            .text_color(rgbc(theme.muted))
            .child(label)
    }

    fn b64_upload_input(&self, input: Entity<TextInput>, theme: &Theme) -> Div {
        div()
            .h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .rounded_md()
            .bg(rgbc(theme.panel_alt))
            .border_1()
            .border_color(rgbc(theme.border))
            .child(input)
    }

    fn prompt_move_saved_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(self.tr("Choose folder for the saved file").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                let _ = this.update(cx, |app, cx| {
                    app.set_notice(
                        NoticeLevel::Info,
                        app.tr_args(
                            "File saved: {path}",
                            &[("path", path.display().to_string())],
                        ),
                    );
                    cx.notify();
                });
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let moved = move_saved_file(&path, &dir);
            let _ = this.update(cx, |app, _cx| match moved {
                Ok(new_path) => app.set_notice(
                    NoticeLevel::Success,
                    app.tr_args(
                        "File moved to: {path}",
                        &[("path", new_path.display().to_string())],
                    ),
                ),
                Err(error) => app.set_notice(
                    NoticeLevel::Error,
                    app.tr_args("Could not move saved file: {error}", &[("error", error)]),
                ),
            });
        })
        .detach();
    }

    fn toggle_base64_capture(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active else {
            self.set_notice(
                NoticeLevel::Warning,
                self.tr("Open a terminal tab before enabling Base64 capture."),
            );
            return;
        };
        if self.base64_target == Some(id) {
            self.cancel_base64_capture(cx, true);
            return;
        }
        if let Some(old) = self.base64_target.take() {
            self.workspace.take_output_capture(old);
        }
        self.base64_target = Some(id);
        self.base64_capturing = false;
        self.base64_last_output = None;
        self.base64_started = Some(Instant::now());
        self.base64_filename = None;
        self.base64_timeout_generation
            .set(self.base64_timeout_generation.get() + 1);
        self.base64_error = None;
        let prompt = self.workspace.snapshot(id).and_then(|snapshot| {
            snapshot
                .lines
                .iter()
                .rev()
                .find(|line| !line.text.trim().is_empty())
                .map(|line| line.text.trim_end().to_string())
                .filter(|line| line.chars().count() <= 200)
        });
        log::info!("base64 capture armed: prompt={prompt:?}");
        self.base64_prompt = prompt;
        self.workspace.begin_output_capture(id);
        self.set_notice(
            NoticeLevel::Info,
            self.tr("Base64 capture armed. Run the next command."),
        );
        cx.notify();
    }

    fn cancel_base64_capture(&mut self, cx: &mut Context<Self>, notify: bool) {
        if let Some(id) = self.base64_target.take() {
            self.workspace.take_output_capture(id);
        }
        self.base64_capturing = false;
        self.base64_last_output = None;
        self.base64_started = None;
        self.base64_prompt = None;
        self.base64_timeout_generation
            .set(self.base64_timeout_generation.get() + 1);
        if notify {
            self.set_notice(NoticeLevel::Info, self.tr("Base64 capture cancelled."));
        }
        cx.notify();
    }

    fn on_base64_command_submitted(&mut self, id: TerminalId, cx: &mut Context<Self>) {
        if self.base64_target != Some(id) || self.base64_capturing {
            return;
        }
        log::info!("base64 capture command submitted for terminal {id:?}");
        self.base64_filename = self
            .workspace
            .last_command(id)
            .and_then(|command| filename_from_command(&command));
        self.base64_capturing = true;
        self.base64_started = Some(Instant::now());
        self.base64_last_output = None;
        let generation = self.base64_timeout_generation.get() + 1;
        self.base64_timeout_generation.set(generation);
        cx.spawn(async move |this, cx| loop {
            Timer::after(Duration::from_secs(1)).await;
            let alive = this
                .update(cx, |app, cx| {
                    if app.base64_target != Some(id)
                        || !app.base64_capturing
                        || app.base64_timeout_generation.get() != generation
                    {
                        return false;
                    }
                    app.finish_base64_on_prompt(id, cx);
                    if app.base64_target != Some(id) || !app.base64_capturing {
                        return false;
                    }
                    let idle = app.base64_last_output.map_or_else(
                        || {
                            app.base64_started
                                .is_some_and(|started| started.elapsed() >= Duration::from_secs(10))
                        },
                        |last| last.elapsed() >= Duration::from_secs(10),
                    );
                    if idle {
                        app.finish_base64_capture(cx);
                        false
                    } else {
                        true
                    }
                })
                .unwrap_or(false);
            if !alive {
                break;
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            // Absolute safety net; normal completion is the shell prompt.
            Timer::after(Duration::from_secs(24 * 60 * 60)).await;
            let _ = this.update(cx, |app, cx| {
                if app.base64_target == Some(id)
                    && app.base64_capturing
                    && app.base64_timeout_generation.get() == generation
                {
                    app.finish_base64_capture(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_base64_on_prompt(&mut self, id: TerminalId, cx: &mut Context<Self>) {
        let Some(prompt) = self.base64_prompt.clone() else {
            return;
        };
        let Some(started) = self.base64_started else {
            return;
        };
        if started.elapsed() < Duration::from_millis(1_200) {
            return;
        }
        let Some(snapshot) = self.workspace.snapshot(id) else {
            return;
        };
        let Some(last) = snapshot
            .lines
            .iter()
            .rev()
            .find(|line| !line.text.trim().is_empty())
        else {
            return;
        };
        let text = last.text.trim_end();
        // Do not require the exact prompt captured before the command: `cd`,
        // `sudo -i`, or a shell hook can change the directory/user segment.
        // Base64 data cannot contain these prompt marker characters, so a
        // trailing shell marker is a reliable completion signal.
        let prompt_marker = text.ends_with('$')
            || text.ends_with('#')
            || text.ends_with('%')
            || text.ends_with('>')
            || text.ends_with('❯')
            || text.ends_with('λ');
        if (!prompt.is_empty() && text.ends_with(&prompt)) || prompt_marker {
            self.finish_base64_capture(cx);
        }
    }

    fn finish_base64_capture(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.base64_target.take() else {
            return;
        };
        self.base64_capturing = false;
        self.base64_last_output = None;
        self.base64_started = None;
        self.base64_prompt = None;
        self.base64_timeout_generation
            .set(self.base64_timeout_generation.get() + 1);
        let raw_bytes = self.workspace.take_output_capture(id).unwrap_or_default();
        let preferred_name = self.base64_filename.take();
        let download_dir = configured_download_dir(&self.settings);
        let download_ask = self.settings.download_ask;
        let download_reveal = self.settings.download_reveal;
        self.set_notice(NoticeLevel::Info, self.tr("Decoding Base64 file…"));
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let raw_len = raw_bytes.len();
            let raw = String::from_utf8_lossy(&raw_bytes);
            match decode_base64_output(&raw) {
                Ok((decoded_name, bytes)) => {
                    let name = preferred_name.unwrap_or(decoded_name);
                    let bytes_len = bytes.len();
                    match save_base64_file(&name, &bytes, &download_dir) {
                        Ok(path) => Base64CaptureOutcome::Saved {
                            path,
                            raw_len,
                            bytes_len,
                        },
                        Err(error) => Base64CaptureOutcome::SaveError(error),
                    }
                }
                Err(error) => Base64CaptureOutcome::DecodeError(error),
            }
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |app, cx| {
                match outcome {
                    Base64CaptureOutcome::DecodeError(Base64DecodeError::Empty) => {
                        app.base64_error =
                            Some(app.tr("The command produced no output. Base64 parsing failed."));
                    }
                    Base64CaptureOutcome::DecodeError(Base64DecodeError::NotFound) => {
                        app.base64_error =
                            Some(app.tr("No Base64 text found in the command output."));
                    }
                    Base64CaptureOutcome::DecodeError(Base64DecodeError::Invalid(error)) => {
                        app.base64_error = Some(
                            app.tr_args("Base64 data is invalid: {error}", &[("error", error)]),
                        );
                    }
                    Base64CaptureOutcome::SaveError(error) => {
                        app.base64_error =
                            Some(app.tr_args(
                                "Could not save decoded file: {error}",
                                &[("error", error)],
                            ));
                    }
                    Base64CaptureOutcome::Saved {
                        path,
                        raw_len,
                        bytes_len,
                    } => {
                        log::info!(
                            "base64 capture decoded: raw={} bytes, output={} bytes",
                            raw_len,
                            bytes_len
                        );
                        if download_ask {
                            app.prompt_move_saved_file(path, cx);
                        } else {
                            if download_reveal {
                                reveal_in_file_manager(&path.to_string_lossy());
                            }
                            app.set_notice(
                                NoticeLevel::Success,
                                app.tr_args(
                                    "Base64 file saved: {path}",
                                    &[("path", path.to_string_lossy().into_owned())],
                                ),
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_base64_error(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let message = self.base64_error.clone().unwrap_or_default();
        div()
            .w(px(520.))
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(rgbc(theme.danger))
            .bg(rgbc(theme.panel))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.danger))
                    .child(self.tr("Base64 decode failed")),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgbc(theme.foreground))
                    .child(message),
            )
            .child(div().flex().justify_end().child(
                primary_button(self.tr("Close"), theme).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.base64_error = None;
                        cx.notify();
                    }),
                ),
            ))
    }

    fn open_quick_commands(&mut self, cx: &mut Context<Self>) {
        self.quick_commands_open = true;
        self.quick_editing = None;
        self.quick_action = SnippetAction::Command;
        self.quick_script = None;
        self.quick_script_file = None;
        self.quick_error = None;
        self.quick_name.update(cx, |input, cx| input.clear(cx));
        self.quick_command.update(cx, |input, cx| input.clear(cx));
        self.quick_search.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn load_quick_command(&mut self, snippet: Snippet, cx: &mut Context<Self>) {
        self.quick_editing = Some(snippet.id.clone());
        self.quick_action = snippet.action;
        self.quick_script = (!snippet.script_id.is_empty()).then(|| snippet.script_id.clone());
        self.quick_script_file =
            (!snippet.script_file.is_empty()).then(|| snippet.script_file.clone());
        self.quick_error = None;
        let display_name = self.snippet_label(&snippet.name);
        self.quick_name
            .update(cx, |input, cx| input.set_value(display_name, cx));
        self.quick_command
            .update(cx, |input, cx| input.set_value(snippet.command.clone(), cx));
        cx.notify();
    }

    fn new_quick_command(&mut self, cx: &mut Context<Self>) {
        self.quick_editing = None;
        self.quick_action = SnippetAction::Command;
        self.quick_script = None;
        self.quick_script_file = None;
        self.quick_error = None;
        self.quick_name.update(cx, |input, cx| input.clear(cx));
        self.quick_command.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn pick_quick_script_file(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(self.tr("Select an automation script file").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path = path.to_string_lossy().into_owned();
            let _ = this.update(cx, |this, cx| {
                this.quick_script_file = Some(path);
                this.quick_script = None;
                this.quick_error = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn save_quick_command(&mut self, cx: &mut Context<Self>) {
        let name = self.quick_name.read(cx).value().trim().to_string();
        let command = self.quick_command.read(cx).value().to_string();
        if name.is_empty() {
            self.quick_error = Some(self.tr("Quick command name cannot be empty."));
            cx.notify();
            return;
        }
        let script_id = self.quick_script.clone().unwrap_or_default();
        let script_file = self.quick_script_file.clone().unwrap_or_default();
        if self.quick_action == SnippetAction::Command && command.trim().is_empty() {
            self.quick_error = Some(self.tr("Quick command cannot be empty."));
            cx.notify();
            return;
        }
        if self.quick_action == SnippetAction::Script {
            if !script_file.trim().is_empty() {
                if !Path::new(&script_file).is_file() {
                    self.quick_error = Some(self.tr("Script file not found. Choose it again."));
                    cx.notify();
                    return;
                }
            } else {
                if script_id.is_empty() {
                    self.quick_error = Some(self.tr("Select an automation script or file."));
                    cx.notify();
                    return;
                }
                if !self
                    .automation
                    .scripts()
                    .iter()
                    .any(|script| script.id == script_id)
                {
                    self.quick_error = Some(self.tr("Automation script not found."));
                    cx.notify();
                    return;
                }
            }
        }
        let mut snippet = self
            .quick_editing
            .as_ref()
            .and_then(|id| {
                self.sessions
                    .snippets()
                    .into_iter()
                    .find(|snippet| &snippet.id == id)
            })
            .unwrap_or_else(|| Snippet::new(name.clone(), command.clone()));
        snippet.name = name;
        snippet.command = command;
        snippet.action = self.quick_action;
        if self.quick_action == SnippetAction::Script && !script_file.trim().is_empty() {
            snippet.script_file = script_file;
            snippet.script_id = String::new();
        } else {
            snippet.script_file = String::new();
            snippet.script_id = if self.quick_action == SnippetAction::Script {
                script_id
            } else {
                String::new()
            };
        }
        snippet.send_enter = self.quick_action == SnippetAction::Command;
        if let Err(error) = self.sessions.save_snippet(snippet.clone()) {
            self.quick_error = Some(error);
            cx.notify();
            return;
        }
        self.quick_editing = Some(snippet.id);
        self.quick_error = None;
        self.set_notice(
            NoticeLevel::Success,
            self.tr_args("Quick command saved: {name}", &[("name", snippet.name)]),
        );
        cx.notify();
    }

    fn delete_quick_command(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.quick_editing.clone() else {
            return;
        };
        match self.sessions.delete_snippet(&id) {
            Ok(()) => {
                self.new_quick_command(cx);
                self.set_notice(NoticeLevel::Info, self.tr("Quick command deleted."));
            }
            Err(error) => self.quick_error = Some(error),
        }
        cx.notify();
    }

    fn insert_quick_command(&mut self, command: &str, cx: &mut Context<Self>) {
        if command.trim().is_empty() {
            self.quick_error = Some(self.tr("Quick command cannot be empty."));
            cx.notify();
            return;
        }
        let decoded = decode_quick_command(command);
        self.compose
            .update(cx, |input, cx| input.set_value(decoded, cx));
        self.quick_commands_open = false;
        self.settings.compose_bar = true;
        self.pending_focus = Some(PendingFocus::Compose);
        cx.notify();
    }

    fn start_tab_tearoff_watch(
        &mut self,
        tab_id: TerminalId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(windows)]
        {
            if self.tearoff_watch.get() {
                return;
            }
            let Some(rect) = screen_drag::client_rect() else {
                return;
            };
            self.tearoff_watch.set(true);
            cx.spawn_in(window, async move |this, cx| {
                let mut outside = false;
                loop {
                    Timer::after(Duration::from_millis(30)).await;
                    if !screen_drag::left_down() {
                        break;
                    }
                    if let Some((x, y)) = screen_drag::cursor() {
                        if !rect.contains(x, y) {
                            outside = true;
                        }
                    }
                }
                let released_cursor = screen_drag::cursor();
                if let Some((x, y)) = released_cursor {
                    if !rect.contains(x, y) {
                        outside = true;
                    }
                }
                let released_outside = outside;
                if released_outside {
                    let _ = cx.update(|window, cx| {
                        cx.stop_active_drag(window);
                    });
                }
                let _ = this.update(cx, |this, cx| {
                    this.tearoff_watch.set(false);
                    if released_outside {
                        this.open_detached_terminal_at(tab_id, screen_drag::cursor(), cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(not(windows))]
        {
            let _ = (tab_id, window, cx);
        }
    }

    fn open_detached_terminal(&mut self, tab_id: TerminalId, cx: &mut Context<Self>) {
        self.open_detached_terminal_at(tab_id, None, cx);
    }

    fn open_detached_terminal_at(
        &mut self,
        tab_id: TerminalId,
        cursor: Option<(i32, i32)>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == tab_id).cloned() else {
            self.set_notice(NoticeLevel::Warning, self.tr("Terminal tab not found."));
            cx.notify();
            return;
        };
        let workspace = self.workspace.clone();
        let themes = self.themes.clone();
        let highlights = self.highlights.clone();
        let settings = self.settings.clone();
        let i18n = self.i18n.clone();
        let title = format!("{} — Xcord", tab.title);
        let detached_index = self.detached_windows;
        self.detached_windows += 1;
        let displays = cx.displays();
        let cursor_display = cursor.and_then(|(x, y)| {
            let cursor = point(px(x as f32), px(y as f32));
            displays
                .iter()
                .find(|display| {
                    let bounds = display.bounds();
                    cursor.x >= bounds.origin.x
                        && cursor.x < bounds.origin.x + bounds.size.width
                        && cursor.y >= bounds.origin.y
                        && cursor.y < bounds.origin.y + bounds.size.height
                })
                .cloned()
        });
        let display = cursor_display
            .or_else(|| {
                if displays.len() > 1 {
                    displays
                        .get(if detached_index % 2 == 0 { 1 } else { 0 })
                        .cloned()
                } else {
                    displays.first().cloned()
                }
            })
            .or_else(|| cx.primary_display());
        let bounds = Bounds::centered(
            display.map(|display| display.id()),
            size(px(1000.), px(720.)),
            cx,
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.clone().into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let tab_title = tab.title.clone();
        self.detached_tabs.borrow_mut().insert(tab_id);
        self.sync(cx);
        let main_hwnd = screen_drag::foreground_window().unwrap_or(0);
        let registry = self.detached_tabs.clone();
        let registry_for_view = registry.clone();
        let workspace_for_close = workspace.clone();
        match cx.open_window(options, move |window, cx| {
            window.on_window_should_close(cx, move |_, _| {
                let still_detached = registry.borrow().contains(&tab_id);
                registry.borrow_mut().remove(&tab_id);
                if still_detached {
                    workspace_for_close.close(tab_id);
                }
                true
            });
            let view = cx.new(|cx| {
                DetachedTerminal::new(
                    workspace,
                    themes,
                    highlights,
                    settings,
                    i18n,
                    tab_id,
                    tab_title,
                    main_hwnd,
                    registry_for_view,
                    cx,
                )
            });
            window.activate_window();
            let focus = view.read(cx).focus_handle();
            window.focus(&focus);
            let focus_for_defer = focus.clone();
            window.defer(cx, move |window, _| {
                window.focus(&focus_for_defer);
            });
            view
        }) {
            Ok(_) => {
                self.tab_menu = None;
                self.set_notice(
                    NoticeLevel::Info,
                    self.tr("Terminal moved to a new window. Drag it to another display."),
                );
            }
            Err(error) => {
                self.detached_tabs.borrow_mut().remove(&tab_id);
                self.sync(cx);
                self.set_notice(NoticeLevel::Error, error.to_string());
            }
        }
        cx.notify();
    }

    fn execute_quick_command(&mut self, snippet: Snippet, cx: &mut Context<Self>) {
        self.quick_commands_open = false;
        if snippet.action == SnippetAction::Script {
            if !snippet.script_file.trim().is_empty() {
                self.run_automation_from_quick_file(&snippet.script_file, cx);
            } else {
                self.run_automation_from_quick(&snippet.script_id, cx);
            }
            return;
        }
        let Some(id) = self.active else {
            self.set_notice(NoticeLevel::Warning, self.tr("Open a terminal tab first."));
            cx.notify();
            return;
        };
        let decoded = decode_quick_command(&snippet.command);
        if decoded.is_empty() {
            self.set_notice(
                NoticeLevel::Warning,
                self.tr("Quick command cannot be empty."),
            );
            cx.notify();
            return;
        }
        self.workspace.write(id, decoded.as_bytes());
        if snippet.send_enter {
            self.workspace.write(id, b"\r");
        }
        self.pending_focus = Some(PendingFocus::Terminal);
        cx.notify();
    }

    fn run_automation_from_quick(&mut self, script_id: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            self.set_notice(NoticeLevel::Warning, self.tr("Open a terminal tab first."));
            cx.notify();
            return;
        };
        let Some(script) = self
            .automation
            .scripts()
            .into_iter()
            .find(|script| script.id == script_id)
        else {
            self.set_notice(
                NoticeLevel::Warning,
                self.tr("Automation script not found."),
            );
            cx.notify();
            return;
        };
        let Some(source) = self.automation.script_source(&script.id) else {
            self.set_notice(
                NoticeLevel::Warning,
                self.tr("Automation script not found."),
            );
            cx.notify();
            return;
        };

        self.automation_open = true;
        self.automation_fullscreen = false;
        self.automation_scripts = self.automation.scripts();
        self.automation_selected = Some(script.id.clone());
        self.automation_source = source.clone();
        self.ensure_automation_editor(cx);
        self.automation_editor_revision = 0;
        self.automation_diagnostic = self.automation.validate(&source);
        if let Some(editor) = self.automation_editor.clone() {
            let line = self
                .automation_diagnostic
                .as_ref()
                .map(|diagnostic| diagnostic.line);
            editor.update(cx, |editor, cx| editor.set_error_line(line, cx));
        }
        if let Some(diagnostic) = self.automation_diagnostic.as_ref() {
            self.automation_error = Some(format!(
                "{} {} {}, {} {}: {}",
                self.tr("Syntax error"),
                self.tr("Line"),
                diagnostic.line,
                self.tr("Column"),
                diagnostic.column,
                diagnostic.message
            ));
            self.set_notice(
                NoticeLevel::Error,
                self.tr("Fix the syntax error before running."),
            );
            cx.notify();
            return;
        }

        match self.automation.run(&script.id, tab) {
            Ok(run) => {
                self.automation_run_id = Some(run.run_id);
                self.automation_run = Some(run);
                self.automation_error = None;
                self.automation_tick(cx);
            }
            Err(error) => {
                self.automation_error = Some(error.clone());
                self.set_notice(NoticeLevel::Error, error);
            }
        }
        cx.notify();
    }

    fn run_automation_from_quick_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.active else {
            self.set_notice(NoticeLevel::Warning, self.tr("Open a terminal tab first."));
            cx.notify();
            return;
        };
        let path_buf = PathBuf::from(path);
        if !path_buf.is_file() {
            self.set_notice(
                NoticeLevel::Warning,
                self.tr("Script file not found. Choose it again."),
            );
            cx.notify();
            return;
        }
        let source = match std::fs::read_to_string(&path_buf) {
            Ok(source) => source,
            Err(error) => {
                self.set_notice(NoticeLevel::Error, error.to_string());
                cx.notify();
                return;
            }
        };
        if source.len() > 1_000_000 {
            self.set_notice(NoticeLevel::Error, self.tr("Script is larger than 1 MB."));
            cx.notify();
            return;
        }
        if let Some(diagnostic) = self.automation.validate(&source) {
            let message = format!(
                "{} {} {}, {} {}: {}",
                self.tr("Syntax error"),
                self.tr("Line"),
                diagnostic.line,
                self.tr("Column"),
                diagnostic.column,
                diagnostic.message
            );
            self.set_notice(NoticeLevel::Error, message);
            cx.notify();
            return;
        }
        match self.automation.run_file(path, tab) {
            Ok(run) => {
                let name = path_buf
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(path)
                    .to_string();
                self.automation_run_id = Some(run.run_id);
                self.automation_run = Some(run);
                self.automation_error = None;
                self.automation_tick(cx);
                let message = self.tr_args("Running script file: {name}", &[("name", name)]);
                self.set_notice(NoticeLevel::Info, message);
            }
            Err(error) => {
                self.automation_error = Some(error.clone());
                self.set_notice(NoticeLevel::Error, error);
            }
        }
        cx.notify();
    }

    fn portable_profile(&self, profile: &SessionProfile) -> PortableProfile {
        let (auth, key_path) = match &profile.auth {
            AuthKind::Password { .. } => ("password".to_string(), String::new()),
            AuthKind::PublicKey { path, .. } => ("public_key".to_string(), path.clone()),
            AuthKind::Agent => ("agent".to_string(), String::new()),
            AuthKind::None => ("none".to_string(), String::new()),
        };
        PortableProfile {
            name: profile.name.clone(),
            group: if profile.group.trim().is_empty() {
                "Sessions".to_string()
            } else {
                profile.group.clone()
            },
            host: profile.host.clone(),
            port: profile.port,
            user: profile.user.clone(),
            auth,
            key_path,
            password: self.sessions.password(profile),
            passphrase: self.sessions.passphrase(profile),
            login_script: profile.login_script.clone(),
            startup_command: profile.startup_command.clone(),
            term: if profile.term.trim().is_empty() {
                "xterm-256color".to_string()
            } else {
                profile.term.clone()
            },
            keepalive_secs: profile.keepalive_secs.max(1),
            logging: profile.logging,
            tags: profile.tags.clone(),
        }
    }

    fn apply_imported_profiles(
        &mut self,
        imported: Vec<PortableProfile>,
        mut warnings: Vec<String>,
        source: &str,
        cx: &mut Context<Self>,
    ) {
        let mut imported_count = 0usize;
        let mut failed_count = 0usize;
        for item in imported {
            if item.host.trim().is_empty() {
                failed_count += 1;
                continue;
            }
            let name = if item.name.trim().is_empty() {
                item.host.clone()
            } else {
                item.name.trim().to_string()
            };
            let group = if item.group.trim().is_empty() {
                "Sessions".to_string()
            } else {
                item.group.trim().to_string()
            };
            let mut profile = SessionProfile::new(name.clone());
            profile.group = group.clone();
            profile.host = item.host.trim().to_string();
            profile.port = if item.port == 0 { 22 } else { item.port };
            profile.user = item.user;
            profile.login_script = item.login_script;
            profile.startup_command = item.startup_command;
            profile.term = if item.term.trim().is_empty() {
                "xterm-256color".to_string()
            } else {
                item.term
            };
            profile.keepalive_secs = item.keepalive_secs.max(1);
            profile.logging = item.logging;
            profile.tags = item.tags;
            profile.auth = match item.auth.as_str() {
                "public_key" => AuthKind::PublicKey {
                    path: item.key_path,
                    save_passphrase: item.passphrase.is_some(),
                    secret_id: None,
                },
                "agent" => AuthKind::Agent,
                "none" => AuthKind::None,
                _ => AuthKind::Password {
                    save: item.password.is_some(),
                    secret_id: None,
                },
            };
            if let Err(_) = self.sessions.create_group(&group) {
                // The group is best effort; the profile can still be saved.
            }
            match self.sessions.save(profile.clone()) {
                Ok(()) => {
                    if let Some(password) = item.password {
                        if let Err(error) = self.sessions.store_password(&profile, &password) {
                            failed_count += 1;
                            warnings.push(format!("{name}: password not saved: {error}"));
                        }
                    }
                    if let Some(passphrase) = item.passphrase {
                        if let Err(error) = self.sessions.store_passphrase(&profile, &passphrase) {
                            failed_count += 1;
                            warnings.push(format!("{name}: passphrase not saved: {error}"));
                        }
                    }
                    imported_count += 1;
                }
                Err(error) => {
                    failed_count += 1;
                    warnings.push(format!("{name}: {error}"));
                }
            }
        }
        self.sync(cx);
        let mut status =
            format!("{source}: imported {imported_count} connection(s), {failed_count} failed");
        if !warnings.is_empty() {
            status.push_str(" — ");
            status.push_str(&warnings.join("; "));
        }
        self.transfer_status = Some(status);
        self.set_notice(
            if failed_count == 0 {
                NoticeLevel::Success
            } else {
                NoticeLevel::Warning
            },
            self.tr_args(
                "Import finished: {count} profile(s)",
                &[("count", imported_count.to_string())],
            ),
        );
        cx.notify();
    }

    fn export_yaml_to(&mut self, directory: &Path, cx: &mut Context<Self>) {
        let profiles = self
            .sessions
            .list()
            .iter()
            .map(|profile| self.portable_profile(profile))
            .collect::<Vec<_>>();
        let yaml = match transfer::export_yaml(&profiles) {
            Ok(yaml) => yaml,
            Err(error) => {
                self.transfer_status = Some(format!("YAML export failed: {error}"));
                cx.notify();
                return;
            }
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let path = directory.join(format!("xcord-sessions-{stamp}.yaml"));
        match std::fs::write(&path, yaml) {
            Ok(()) => {
                self.transfer_status = Some(format!(
                    "Exported {} connection(s) to {}",
                    profiles.len(),
                    path.display()
                ));
            }
            Err(error) => self.transfer_status = Some(format!("YAML export failed: {error}")),
        }
        cx.notify();
    }

    fn import_yaml_from(&mut self, path: &Path, cx: &mut Context<Self>) {
        match transfer::read_text_file(path).and_then(|text| transfer::import_yaml(&text)) {
            Ok(profiles) => self.apply_imported_profiles(profiles, Vec::new(), "YAML", cx),
            Err(error) => {
                self.transfer_status = Some(format!("YAML import failed: {error}"));
                cx.notify();
            }
        }
    }

    fn import_xshell_from(&mut self, path: &Path, cx: &mut Context<Self>) {
        match transfer::import_xshell(path) {
            Ok(report) => {
                self.apply_imported_profiles(report.profiles, report.warnings, "Xshell", cx)
            }
            Err(error) => {
                self.transfer_status = Some(format!("Xshell import failed: {error}"));
                cx.notify();
            }
        }
    }

    fn export_xshell_to(&mut self, directory: &Path, cx: &mut Context<Self>) {
        let profiles = self
            .sessions
            .list()
            .iter()
            .map(|profile| self.portable_profile(profile))
            .collect::<Vec<_>>();
        match transfer::export_xshell(directory, &profiles) {
            Ok(report) => {
                let mut status = format!(
                    "Exported {} Xshell session(s) to {}",
                    report.count,
                    directory.display()
                );
                if !report.warnings.is_empty() {
                    status.push_str(" — ");
                    status.push_str(&report.warnings.join("; "));
                }
                self.transfer_status = Some(status);
            }
            Err(error) => self.transfer_status = Some(format!("Xshell export failed: {error}")),
        }
        cx.notify();
    }

    fn pick_export_yaml(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select a folder for the YAML export".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.export_yaml_to(&path, cx));
        })
        .detach();
    }

    fn pick_import_yaml(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select a YAML connection file".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.import_yaml_from(&path, cx));
        })
        .detach();
    }

    fn pick_import_xshell(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select an Xshell session folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.import_xshell_from(&path, cx));
        })
        .detach();
    }

    fn pick_export_xshell(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select a folder for Xshell .xsh files".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.export_xshell_to(&path, cx));
        })
        .detach();
    }

    fn render_transfer_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let status = self
            .transfer_status
            .clone()
            .unwrap_or_else(|| self.tr("Choose an import or export mode.").to_string());
        div()
            .w(px(620.))
            .p(px(22.))
            .flex()
            .flex_col()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Import / Export Connections")),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("transfer-close")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.transfer_open = false;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("YAML contains plaintext passwords; keep the exported file safe. Xshell 5/6 SID+RC4 passwords are supported; Xshell 7+ master-password passwords may not decrypt.")),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(primary_button(self.tr("Export YAML"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.pick_export_yaml(cx)),
                    ))
                    .child(secondary_button(self.tr("Import YAML"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.pick_import_yaml(cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(secondary_button(self.tr("Import Xshell"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.pick_import_xshell(cx)),
                    ))
                    .child(secondary_button(self.tr("Export Xshell"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.pick_export_xshell(cx)),
                    )),
            )
            .child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.foreground))
                    .child(status),
            )
    }

    fn snippet_matches_run(&self, snippet: &Snippet, run: &ScriptRunSnapshot) -> bool {
        if !snippet.script_id.is_empty() && run.script_id == snippet.script_id {
            return true;
        }
        if !snippet.script_file.is_empty() {
            let snippet_path = Path::new(&snippet.script_file);
            return run.script_id == snippet.script_file
                || Path::new(&run.script_id) == snippet_path
                || snippet_path.file_stem().and_then(|stem| stem.to_str())
                    == Some(run.script_name.as_str());
        }
        false
    }

    fn render_quick_command_bar(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let snippets = self.sessions.snippets();
        let scripts = self.automation.scripts();
        let running_run = self
            .automation_run
            .as_ref()
            .filter(|run| run.status == RunStatus::Running)
            .cloned();
        let mut running_shown = false;
        let mut buttons = div()
            .id("quick-command-buttons")
            .flex()
            .items_center()
            .gap_1()
            .flex_1()
            .min_w(px(0.))
            .overflow_x_scroll();
        if snippets.is_empty() {
            buttons = buttons.child(
                div()
                    .text_size(px(9.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("No quick buttons yet.")),
            );
        }
        for snippet in snippets {
            let is_script = snippet.action == SnippetAction::Script;
            let label = self.snippet_label(&snippet.name);
            let script_name = if is_script {
                if !snippet.script_file.trim().is_empty() {
                    let path = Path::new(&snippet.script_file);
                    if path.is_file() {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| self.tr("Script file"))
                    } else {
                        self.tr("Script file missing")
                    }
                } else {
                    scripts
                        .iter()
                        .find(|script| script.id == snippet.script_id)
                        .map(|script| script.name.clone())
                        .unwrap_or_else(|| self.tr("Missing script"))
                }
            } else {
                String::new()
            };
            let running_here = running_run
                .as_ref()
                .is_some_and(|run| self.snippet_matches_run(&snippet, run));
            if running_here {
                running_shown = true;
            }
            let label = if running_here {
                format!("\u{25a0} {} \u{b7} {script_name}", self.tr("Stop"))
            } else if is_script {
                format!("\u{25b6} {label} \u{b7} {script_name}")
            } else {
                format!("$ {label}")
            };
            let color = if running_here {
                theme.danger
            } else if is_script {
                theme.success
            } else {
                theme.accent
            };
            let click_snippet = snippet.clone();
            let edit_snippet = snippet.clone();
            let id = SharedString::from(format!("quick-button-{}", snippet.id));
            buttons = buttons.child(
                div()
                    .id(id)
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgbc(if running_here || is_script {
                        color
                    } else {
                        theme.border
                    }))
                    .bg(if running_here {
                        rgba(color, 0.14)
                    } else if is_script {
                        rgba(color, 0.10)
                    } else {
                        rgba(theme.panel_alt, 0.0)
                    })
                    .text_size(px(9.5))
                    .text_color(rgbc(if running_here || is_script {
                        color
                    } else {
                        theme.foreground
                    }))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgbc(theme.panel_alt)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if running_here {
                                this.stop_automation(cx);
                            } else {
                                this.execute_quick_command(click_snippet.clone(), cx);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            this.quick_commands_open = true;
                            this.load_quick_command(edit_snippet.clone(), cx);
                        }),
                    )
                    .child(label),
            );
        }
        if let Some(run) = running_run.as_ref().filter(|_| !running_shown) {
            buttons = buttons.child(
                div()
                    .id("quick-stop-running")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(rgbc(theme.danger))
                    .bg(rgba(theme.danger, 0.14))
                    .text_size(px(9.5))
                    .text_color(rgbc(theme.danger))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme.danger, 0.22)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.stop_automation(cx)),
                    )
                    .child(format!(
                        "\u{25a0} {} \u{b7} {}",
                        self.tr("Stop"),
                        run.script_name
                    )),
            );
        }
        buttons = buttons.child(
            div()
                .id("quick-new-button")
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.accent))
                .text_size(px(9.5))
                .text_color(rgbc(theme.accent))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel_alt)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.new_quick_button(cx)),
                )
                .child(format!("+ {}", self.tr("New"))),
        );
        div()
            .h(px(self.settings.quick_bar_height.clamp(28.0, 180.0)))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgbc(theme.panel_alt))
            .border_t_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .text_size(px(9.5))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.muted))
                    .flex_shrink_0()
                    .child(self.tr("Quick bar")),
            )
            .child(buttons)
            .child(div().flex().items_center().gap_1().flex_shrink_0().child(
                self.tiny_text_button(self.tr("Manage"), cx, |this, cx| {
                    this.open_quick_commands(cx)
                }),
            ))
    }

    fn new_quick_button(&mut self, cx: &mut Context<Self>) {
        self.open_quick_commands(cx);
        self.new_quick_command(cx);
    }

    fn quick_action_button(
        &self,
        label: impl Into<SharedString>,
        action: SnippetAction,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme();
        let selected = self.quick_action == action;
        div()
            .id(SharedString::from(format!("quick-action-{action:?}")))
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if selected {
                rgbc(theme.accent)
            } else {
                rgbc(theme.border)
            })
            .bg(if selected {
                rgba(theme.accent, 0.12)
            } else {
                rgba(theme.panel_alt, 0.0)
            })
            .text_size(px(10.))
            .text_color(if selected {
                rgbc(theme.accent)
            } else {
                rgbc(theme.muted)
            })
            .cursor_pointer()
            .hover(|style| style.bg(rgbc(theme.panel_alt)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.quick_action = action;
                    if action == SnippetAction::Command && this.quick_script.is_some() {
                        this.quick_command.update(cx, |input, cx| input.clear(cx));
                    }
                    cx.notify();
                }),
            )
            .child(label.into())
    }

    fn render_quick_commands(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let query = self.quick_search.read(cx).value().to_lowercase();
        let scripts = self.automation.scripts();
        let snippets = self
            .sessions
            .snippets()
            .into_iter()
            .filter(|snippet| {
                query.is_empty()
                    || snippet.name.to_lowercase().contains(&query)
                    || snippet.command.to_lowercase().contains(&query)
                    || snippet.script_id.to_lowercase().contains(&query)
            })
            .collect::<Vec<_>>();
        let mut list = div()
            .id("quick-command-list")
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll();
        if snippets.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("No quick commands yet.")),
            );
        }
        for snippet in snippets {
            let selected = self.quick_editing.as_deref() == Some(snippet.id.as_str());
            let is_script = snippet.action == SnippetAction::Script;
            let detail = if is_script {
                if !snippet.script_file.trim().is_empty() {
                    let path = Path::new(&snippet.script_file);
                    if path.is_file() {
                        format!(
                            "▶ {}",
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .map(str::to_string)
                                .unwrap_or_else(|| self.tr("Script file"))
                        )
                    } else {
                        format!("▶ {}", self.tr("Script file missing"))
                    }
                } else {
                    let name = scripts
                        .iter()
                        .find(|script| script.id == snippet.script_id)
                        .map(|script| script.name.clone())
                        .unwrap_or_else(|| self.tr("Missing script"));
                    format!("▶ {name}")
                }
            } else {
                snippet.command.clone()
            };
            let row_snippet = snippet.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("quick-command-{}", snippet.id)))
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if selected {
                        rgbc(theme.accent)
                    } else {
                        rgba(theme.border, 0.0)
                    })
                    .bg(if selected {
                        rgba(theme.accent, 0.12)
                    } else {
                        rgba(theme.panel_alt, 0.0)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(rgbc(theme.panel_alt)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                            this.load_quick_command(row_snippet.clone(), cx);
                            if event.click_count >= 2 {
                                this.execute_quick_command(row_snippet.clone(), cx);
                            }
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgbc(theme.foreground))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(self.snippet_label(&snippet.name)),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgbc(if is_script {
                                theme.success
                            } else {
                                theme.muted
                            }))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(detail),
                    ),
            );
        }
        let editing = self.quick_editing.is_some();
        let mut actions = div()
            .id("quick-actions")
            .h(px(32.))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0();
        if self.quick_action == SnippetAction::Command {
            actions = actions.child(primary_button(self.tr("Insert"), theme).on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let command = this.quick_command.read(cx).value().to_string();
                    this.insert_quick_command(&command, cx);
                }),
            ));
        }
        actions = actions.child(secondary_button(self.tr("Save"), theme).on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.save_quick_command(cx)),
        ));
        if editing {
            actions = actions.child(small_button(self.tr("Delete"), theme).on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.delete_quick_command(cx)),
            ));
        }
        div()
            .w(px(940.))
            .h(px(620.))
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel))
            .child(
                div()
                    .h(px(48.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgbc(theme.border))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Quick commands")),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("quick-commands-close")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.quick_commands_open = false;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .p_3()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .w(px(300.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .h(px(30.))
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .rounded_md()
                                    .bg(rgbc(theme.panel_alt))
                                    .border_1()
                                    .border_color(rgbc(theme.border))
                                    .child(self.quick_search.clone()),
                            )
                            .child(primary_button(self.tr("New"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.new_quick_command(cx)),
                            ))
                            .child(actions)
                            .child(list),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_2()
                            .child(self.tr("Name"))
                            .child(
                                div()
                                    .h(px(32.))
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .rounded_md()
                                    .bg(rgbc(theme.panel_alt))
                                    .border_1()
                                    .border_color(rgbc(theme.border))
                                    .child(self.quick_name.clone()),
                            )
                            .child(self.tr("Action"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(self.quick_action_button(
                                        self.tr("Command"),
                                        SnippetAction::Command,
                                        cx,
                                    ))
                                    .child(self.quick_action_button(
                                        self.tr("Automation script"),
                                        SnippetAction::Script,
                                        cx,
                                    )),
                            )
                            .when(self.quick_action == SnippetAction::Command, |panel| {
                                panel
                                    .child(self.tr("Command"))
                                    .child(
                                        div()
                                            .h(px(32.))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .rounded_md()
                                            .bg(rgbc(theme.panel_alt))
                                            .border_1()
                                            .border_color(rgbc(theme.border))
                                            .child(self.quick_command.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(rgbc(theme.muted))
                                            .child(self.tr(
                                                "Escapes: \\n newline, \\t tab, \\e ESC, \\xNN byte, \\\\ backslash",
                                            )),
                                    )
                            })
                            .when(self.quick_action == SnippetAction::Script, |panel| {
                                let file_label = self
                                    .quick_script_file
                                    .clone()
                                    .unwrap_or_else(|| self.tr("No external script file selected."));
                                panel
                                    .child(self.tr("Automation script"))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.))
                                                    .text_size(px(10.))
                                                    .text_color(if self.quick_script_file.is_some() {
                                                        rgbc(theme.accent)
                                                    } else {
                                                        rgbc(theme.muted)
                                                    })
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .child(file_label),
                                            )
                                            .child(small_button(self.tr("Choose file"), theme).on_mouse_up(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.pick_quick_script_file(cx)
                                                }),
                                            ))
                                            .when(self.quick_script_file.is_some(), |row| {
                                                row.child(small_button(self.tr("Clear"), theme).on_mouse_up(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.quick_script_file = None;
                                                        cx.notify();
                                                    }),
                                                ))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(9.5))
                                            .text_color(rgbc(theme.muted))
                                            .child(self.tr("Or choose a managed script.")),
                                    )
                                    .child(
                                        div()
                                            .id("quick-script-list")
                                            .max_h(px(180.))
                                            .overflow_y_scroll()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(if scripts.is_empty() {
                                                div()
                                                    .text_size(px(10.))
                                                    .text_color(rgbc(theme.muted))
                                                    .child(self.tr("No automation scripts yet."))
                                            } else {
                                                let mut list = div().flex().flex_col().gap_1();
                                                for script in &scripts {
                                                    let id = script.id.clone();
                                                    let selected =
                                                        self.quick_script.as_deref() == Some(id.as_str());
                                                    list = list.child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "quick-script-{}", script.id
                                                            )))
                                                            .px_2()
                                                            .py_1()
                                                            .rounded_md()
                                                            .border_1()
                                                            .border_color(if selected {
                                                                rgbc(theme.success)
                                                            } else {
                                                                rgba(theme.border, 0.0)
                                                            })
                                                            .bg(if selected {
                                                                rgba(theme.success, 0.12)
                                                            } else {
                                                                rgba(theme.panel_alt, 0.0)
                                                            })
                                                            .cursor_pointer()
                                                            .hover(|style| {
                                                                style.bg(rgbc(theme.panel_alt))
                                                            })
                                                            .on_mouse_up(
                                                                MouseButton::Left,
                                                                cx.listener(move |this, _, _, cx| {
                                                                    this.quick_script = Some(id.clone());
                                                                    this.quick_script_file = None;
                                                                    cx.notify();
                                                                }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(11.))
                                                                    .text_color(rgbc(
                                                                        theme.foreground,
                                                                    ))
                                                                    .child(script.name.clone()),
                                                            ),
                                                    );
                                                }
                                                list
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_size(px(10.))
                                                    .text_color(rgbc(theme.muted))
                                                    .child(self.tr("Click a script, then Save.")),
                                            )
                                            .child(div().flex_1())
                                            .child(small_button(self.tr("Open automation"), theme).on_mouse_up(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.quick_commands_open = false;
                                                    this.automation_open = true;
                                                    this.automation_fullscreen = false;
                                                    this.refresh_automation_scripts(cx);
                                                    this.ensure_automation_editor(cx);
                                                    cx.notify();
                                                }),
                                            )),
                                    )
                            })
                            .when_some(self.quick_error.clone(), |panel, error| {
                                panel.child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(rgbc(theme.danger))
                                        .child(error),
                                )
                            }),
                    ),
            )
    }

    fn render_compose(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let mut chips = div().flex().items_center().gap_1().flex_shrink_0();
        let base64_armed = self.base64_target.is_some() && self.base64_target == self.active;
        chips = chips.child(
            div()
                .id("base64-send")
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.accent))
                .text_size(px(9.5))
                .text_color(rgbc(theme.accent))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel_alt)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.open_b64_upload(cx)),
                )
                .child(self.tr("Base64 send")),
        );
        chips = chips.child(
            div()
                .id("base64-capture")
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(if base64_armed {
                    rgbc(theme.success)
                } else {
                    rgbc(theme.border)
                })
                .text_size(px(9.5))
                .text_color(if base64_armed {
                    rgbc(theme.success)
                } else {
                    rgbc(theme.muted)
                })
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel_alt)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.toggle_base64_capture(cx)),
                )
                .child(if base64_armed {
                    self.tr("Base64 armed")
                } else {
                    self.tr("Base64 file")
                }),
        );
        chips = chips.child(
            div()
                .id("quick-commands-open")
                .px_2()
                .py_1()
                .rounded_sm()
                .border_1()
                .border_color(rgbc(theme.accent))
                .text_size(px(9.5))
                .text_color(rgbc(theme.accent))
                .cursor_pointer()
                .hover(|style| style.bg(rgbc(theme.panel_alt)))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.open_quick_commands(cx)),
                )
                .child(self.tr("Quick commands")),
        );

        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .bg(rgbc(theme.panel))
            .border_t_1()
            .border_color(rgbc(theme.border))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" {
                    this.send_compose(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex_1()
                    .h(px(34.))
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .rounded_md()
                    .child(self.compose.clone()),
            )
            .child(primary_button(self.tr("Send"), theme).on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.send_compose(window, cx)),
            ))
            .child(chips)
    }

    fn render_status(&self, _cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let action = |this: &Self| {
            if let Some(tab) = this
                .active
                .and_then(|id| this.tabs.iter().find(|tab| tab.id == id))
            {
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(match &tab.status {
                        TabStatus::Connected => self.status_label("connected"),
                        TabStatus::Connecting => self.status_label("connecting"),
                        TabStatus::Closed => self.status_label("closed"),
                        TabStatus::Failed(_) => self.status_label("failed"),
                    })
                    .child(format!("{}@{}", tab.user, tab.host))
                    .child(
                        this.workspace
                            .dimensions(tab.id)
                            .map(|(cols, rows)| format!("{cols}×{rows}"))
                            .unwrap_or_default(),
                    )
                    .child(
                        tab.host_key
                            .as_ref()
                            .map(|key| {
                                let fingerprint = key.fingerprint.clone();
                                let short =
                                    fingerprint.strip_prefix("SHA256:").unwrap_or(&fingerprint);
                                format!("SHA256:{}", &short[..short.len().min(22)])
                            })
                            .unwrap_or_else(|| self.tr("no host key")),
                    )
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("ready"))
                    .child(self.tr_args(
                        "{count} plugins active",
                        &[("count", this.kernel.active_plugins().len().to_string())],
                    ))
            }
        };

        div()
            .h(px(24.))
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .bg(rgbc(theme.panel))
            .border_t_1()
            .border_color(rgbc(theme.border))
            .child(action(self))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child("UTF-8")
                    .child("xterm-256color")
                    .child(self.tr("Ctrl+Shift+P palette")),
            )
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let recent = self.sessions.list().into_iter().take(4).collect::<Vec<_>>();
        let mut recent_list = div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .max_w(px(420.))
            .min_w(px(0.));
        for profile in recent {
            let id = profile.id.clone();
            recent_list = recent_list.child(
                div()
                    .id(SharedString::from(format!("recent-{}", profile.id)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .cursor_pointer()
                    .hover(|style| style.border_color(rgbc(theme.accent)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.connect_profile(id.clone(), window, cx, false);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgbc(theme.foreground))
                                    .overflow_hidden()
                                    .child(profile.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgbc(theme.muted))
                                    .overflow_hidden()
                                    .child(profile.endpoint()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.accent))
                            .child(self.tr("connect")),
                    ),
            );
        }

        div()
            .flex_1()
            .w_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .px_4()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_5()
            .bg(rgbc(theme.background))
            .child(
                div()
                    .text_size(px(46.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgbc(theme.accent))
                    .child("XCORD"),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("An SSH workspace where everything is a plugin.")),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_3()
                    .child(primary_button(self.tr("New session"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.open_session_dialog(None, cx)),
                    ))
                    .child(
                        secondary_button(self.tr("Command palette"), theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.open_palette(cx)),
                        ),
                    )
                    .child(
                        secondary_button(self.tr("Manage plugins"), theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.plugins_panel = true;
                                this.refresh_plugins();
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(rgbc(theme.muted))
                    .child(
                        self.tr(
                            "SSH • terminal • compose • snippets • highlight • logging • themes",
                        ),
                    ),
            )
            .child(recent_list)
    }

    fn render_main(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let active = self.active;
        let mut main = div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgbc(theme.background))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let mut changed = this.ai_selected_message.take().is_some();
                    changed |= this.ai_selection_owner.replace(None).is_some();
                    if changed {
                        cx.notify();
                    }
                }),
            );
        main = main.child(self.render_tab_bar(cx));
        if let Some(group) = self.tab_group_menu.clone() {
            main = main.child(self.render_tab_group_menu(&group, cx));
        } else if let Some(tab_id) = self.tab_menu {
            main = main.child(self.render_tab_menu(tab_id, cx));
        }
        if active.is_some() {
            main = main.child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .child(self.terminal.clone()),
            );
            main = main.child(self.render_resize_handle(ResizeKind::QuickBar, cx));
            main = main.child(self.render_quick_command_bar(cx));
            if self.settings.compose_bar {
                main = main.child(self.render_compose(cx));
            }
            main = main.child(self.render_status(cx));
        } else {
            main = main.child(self.render_welcome(cx));
            main = main.child(self.render_status(cx));
        }
        main
    }

    fn render_ftp_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(snapshot) = self.ftp_snapshot.clone() else {
            return div()
                .p_6()
                .text_color(rgbc(theme.muted))
                .child(self.tr("Select a terminal tab first."));
        };
        let profile_id = snapshot.profile_id.clone();
        let local_pane = self.render_ftp_pane(
            self.tr("Local"),
            self.ftp_local_input.clone(),
            &snapshot.local_entries,
            &self.ftp_local_selected,
            false,
            &profile_id,
            cx,
        );
        let remote_pane = self.render_ftp_pane(
            self.tr("Remote"),
            self.ftp_remote_input.clone(),
            &snapshot.remote_entries,
            &self.ftp_remote_selected,
            true,
            &profile_id,
            cx,
        );
        let upload_id = profile_id.clone();
        let download_id = profile_id.clone();
        let delete_id = profile_id.clone();
        let upload_label = if self.ftp_local_selected.is_empty() {
            self.tr("Upload")
        } else {
            format!("{} ({})", self.tr("Upload"), self.ftp_local_selected.len())
        };
        let download_label = if self.ftp_remote_selected.is_empty() {
            self.tr("Download")
        } else {
            format!(
                "{} ({})",
                self.tr("Download"),
                self.ftp_remote_selected.len()
            )
        };
        let delete_label = if self.ftp_remote_selected.is_empty() {
            self.tr("Delete")
        } else {
            format!("{} ({})", self.tr("Delete"), self.ftp_remote_selected.len())
        };
        div()
            .w(px(1060.))
            .h(px(680.))
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(rgbc(theme.border))
            .bg(rgbc(theme.panel))
            .child(
                div()
                    .h(px(48.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgbc(theme.border))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("File transfer")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgbc(theme.muted))
                            .child(format!("{} · {}", snapshot.profile_name, snapshot.host)),
                    )
                    .child(div().flex_1())
                    .when(snapshot.loading, |header| {
                        header.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgbc(theme.accent))
                                .child(self.tr("Connecting…")),
                        )
                    })
                    .when_some(snapshot.error.clone(), |header, error| {
                        header.child(
                            div()
                                .max_w(px(360.))
                                .text_size(px(10.5))
                                .text_color(rgbc(theme.danger))
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .id("ftp-close")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.ftp_open = false;
                                    this.ftp_snapshot = None;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .p_3()
                    .flex()
                    .gap_3()
                    .overflow_hidden()
                    .child(local_pane)
                    .child(remote_pane),
            )
            .child(
                div()
                    .h(px(52.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgbc(theme.border))
                    .child(primary_button(upload_label, theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let paths = this.ftp_local_selected.iter().cloned().collect::<Vec<_>>();
                            if paths.is_empty() {
                                return;
                            }
                            if let Err(error) = this.ftp.upload(&upload_id, paths) {
                                this.set_notice(NoticeLevel::Error, error);
                            }
                            cx.notify();
                        }),
                    ))
                    .child(primary_button(download_label, theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let paths =
                                this.ftp_remote_selected.iter().cloned().collect::<Vec<_>>();
                            if paths.is_empty() {
                                return;
                            }
                            if let Err(error) = this.ftp.download(&download_id, paths) {
                                this.set_notice(NoticeLevel::Error, error);
                            }
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .id("ftp-upload-picker")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgbc(theme.border))
                            .text_size(px(10.5))
                            .text_color(rgbc(theme.foreground))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgbc(theme.panel_alt)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.pick_ftp_uploads(cx)),
                            )
                            .child(self.tr("Upload files…")),
                    )
                    .child(small_button(delete_label, theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let paths =
                                this.ftp_remote_selected.iter().cloned().collect::<Vec<_>>();
                            if paths.is_empty() {
                                return;
                            }
                            if let Err(error) = this.ftp.delete_remote(&delete_id, paths) {
                                this.set_notice(NoticeLevel::Error, error);
                            }
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .child(self.tr("Ctrl+click to select multiple")),
                    )
                    .child(div().flex_1())
                    .when_some(snapshot.busy.clone(), |footer, busy| {
                        footer.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgbc(theme.accent))
                                .child(busy),
                        )
                    }),
            )
    }

    fn pick_ftp_local_folder(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(self.tr("Choose local folder").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path = path.to_string_lossy().to_string();
            let _ = this.update(cx, |this, cx| {
                this.ftp.navigate_local(&path);
                this.ftp_local_input
                    .update(cx, |input, cx| input.set_value(path, cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn render_ftp_pane(
        &self,
        title: String,
        path_input: Entity<TextInput>,
        entries: &[FtpEntry],
        selected: &HashSet<String>,
        remote: bool,
        profile_id: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme();
        let path = if remote {
            self.ftp_snapshot
                .as_ref()
                .map(|snapshot| snapshot.remote_path.clone())
                .unwrap_or_default()
        } else {
            self.ftp_snapshot
                .as_ref()
                .map(|snapshot| snapshot.local_path.clone())
                .unwrap_or_default()
        };
        let up_path = if remote {
            remote_parent(&path)
        } else {
            local_parent(&path)
        };
        let up_profile = profile_id.to_string();
        let refresh_profile = profile_id.to_string();
        let refresh_path = path.clone();
        let enter_profile = profile_id.to_string();
        let all_paths = entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        let mut toolbar = div()
            .h(px(32.))
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id(if remote {
                        "ftp-up-remote"
                    } else {
                        "ftp-up-local"
                    })
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.muted))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgbc(theme.accent)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if remote {
                                this.ftp.navigate_remote(&up_profile, &up_path);
                            } else {
                                this.ftp.navigate_local(&up_path);
                            }
                            cx.notify();
                        }),
                    )
                    .child("↑"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(28.))
                    .px_1()
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .bg(rgbc(theme.panel_alt))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" {
                            let value = if remote {
                                this.ftp_remote_input.read(cx).value()
                            } else {
                                this.ftp_local_input.read(cx).value()
                            };
                            if remote {
                                this.ftp.navigate_remote(&enter_profile, &value);
                            } else {
                                this.ftp.navigate_local(&value);
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .child(path_input.clone()),
            )
            .child(
                div()
                    .id(if remote {
                        "ftp-refresh-remote"
                    } else {
                        "ftp-refresh-local"
                    })
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.muted))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgbc(theme.accent)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if remote {
                                this.ftp.refresh(&refresh_profile);
                            } else {
                                this.ftp.navigate_local(&refresh_path);
                            }
                            cx.notify();
                        }),
                    )
                    .child("⟳"),
            );
        if remote {
            let create_profile = profile_id.to_string();
            toolbar = toolbar
                .child(
                    div()
                        .w(px(118.))
                        .h(px(28.))
                        .px_1()
                        .flex()
                        .items_center()
                        .rounded_sm()
                        .bg(rgbc(theme.panel_alt))
                        .border_1()
                        .border_color(rgbc(theme.border))
                        .child(self.ftp_new_dir.clone()),
                )
                .child(
                    div()
                        .id("ftp-create-dir")
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_size(px(10.))
                        .text_color(rgbc(theme.muted))
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgbc(theme.accent)))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let name = this.ftp_new_dir.read(cx).value();
                                if let Err(error) = this.ftp.create_dir(&create_profile, &name) {
                                    this.set_notice(NoticeLevel::Error, error);
                                }
                                cx.notify();
                            }),
                        )
                        .child(self.tr("New folder")),
                );
        }
        if !remote {
            toolbar = toolbar.child(
                div()
                    .id("ftp-pick-local")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_size(px(10.))
                    .text_color(rgbc(theme.muted))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgbc(theme.accent)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.pick_ftp_local_folder(cx)),
                    )
                    .child("\u{9009}\u{62e9}"),
            );
        }
        let mut rows = div()
            .id(if remote {
                "ftp-rows-remote"
            } else {
                "ftp-rows-local"
            })
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .pt_2();
        if entries.is_empty() {
            rows = rows.child(
                div()
                    .p_2()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Empty folder")),
            );
        }
        for (index, entry) in entries.iter().enumerate() {
            let path = entry.path.clone();
            let is_dir = entry.is_dir;
            let name = entry.name.clone();
            let size = if is_dir {
                String::new()
            } else {
                format_size(entry.size)
            };
            let is_selected = selected.contains(&path);
            let entry_profile = profile_id.to_string();
            rows = rows.child(
                div()
                    .id(SharedString::from(format!(
                        "ftp-{}-{index}",
                        if remote { "remote" } else { "local" }
                    )))
                    .h(px(26.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .bg(if is_selected {
                        rgba(theme.accent, 0.16)
                    } else {
                        rgba(theme.panel_alt, 0.0)
                    })
                    .text_size(px(11.))
                    .text_color(if is_dir {
                        rgbc(theme.accent)
                    } else {
                        rgbc(theme.foreground)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(rgbc(theme.panel_alt)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                            let control = event.modifiers.control || event.modifiers.platform;
                            if remote {
                                if control {
                                    if !this.ftp_remote_selected.insert(path.clone()) {
                                        this.ftp_remote_selected.remove(&path);
                                    }
                                } else {
                                    this.ftp_remote_selected.clear();
                                    this.ftp_remote_selected.insert(path.clone());
                                }
                            } else if control {
                                if !this.ftp_local_selected.insert(path.clone()) {
                                    this.ftp_local_selected.remove(&path);
                                }
                            } else {
                                this.ftp_local_selected.clear();
                                this.ftp_local_selected.insert(path.clone());
                            }
                            if event.click_count >= 2 && is_dir {
                                if remote {
                                    this.ftp.navigate_remote(&entry_profile, &path);
                                } else {
                                    this.ftp.navigate_local(&path);
                                }
                            }
                            cx.notify();
                        }),
                    )
                    .child(if is_dir { "▸" } else { "·" })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(name),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .child(size),
                    ),
            );
        }
        div()
            .w(px(500.))
            .h(px(550.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(rgbc(theme.border))
            .child(
                div()
                    .px_2()
                    .pt_2()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(10.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.muted))
                            .child(title),
                    )
                    .child(
                        div()
                            .id(if remote {
                                "ftp-select-all-remote"
                            } else {
                                "ftp-select-all-local"
                            })
                            .px_1()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.accent)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if remote {
                                        this.ftp_remote_selected.extend(all_paths.clone());
                                    } else {
                                        this.ftp_local_selected.extend(all_paths.clone());
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(self.tr("All")),
                    )
                    .child(
                        div()
                            .id(if remote {
                                "ftp-select-none-remote"
                            } else {
                                "ftp-select-none-local"
                            })
                            .px_1()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.accent)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if remote {
                                        this.ftp_remote_selected.clear();
                                    } else {
                                        this.ftp_local_selected.clear();
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(self.tr("Clear")),
                    ),
            )
            .child(div().px_2().pb_1().child(toolbar))
            .child(
                div()
                    .px_2()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(rows),
            )
    }

    fn pick_ftp_uploads(&mut self, cx: &mut Context<Self>) {
        let Some(profile_id) = self.ftp_profile.clone() else {
            return;
        };
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(self.tr("Select files to upload").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let paths = paths
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = this.ftp.upload(&profile_id, paths) {
                    this.set_notice(NoticeLevel::Error, error);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_session_dialog(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(form) = self.session_form.as_ref() else {
            return div();
        };
        let editing = form.editing.is_some();
        let auth = form.auth;
        let save_secret = form.save_secret;
        let logging = form.logging;
        let error = form.error.clone();
        let (status_text, status_color) = if let Some(error) = error {
            (error, theme.danger)
        } else if self.test_pending {
            (self.tr("Testing connection…"), theme.accent)
        } else if let Some(test) = self.test_result.as_ref() {
            (
                test.message.clone(),
                if test.ok { theme.success } else { theme.danger },
            )
        } else {
            (
                self.tr("Host keys are verified with trust-on-first-use."),
                theme.muted,
            )
        };

        let mut card = div()
            .w(px(640.))
            .bg(rgbc(theme.panel_alt))
            .border_1()
            .border_color(rgbc(theme.border))
            .rounded_lg()
            .shadow_lg()
            .p(px(22.))
            .flex()
            .flex_col()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    this.focus_session_next(event.keystroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape" {
                    this.close_session_dialog(cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "enter" {
                    if event.keystroke.modifiers.control {
                        this.test_session(cx);
                    } else {
                        this.submit_session(window, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(if editing {
                                self.tr("Edit session")
                            } else {
                                self.tr("New session")
                            }),
                    )
                    .child(
                        div()
                            .id("dialog-close")
                            .px_2()
                            .text_size(px(18.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.close_session_dialog(cx)),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(
                        self.tr("Credentials are stored in the OS keychain, never in config.toml."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(field(self.tr("Name"), form.name.clone(), theme).flex_1())
                    .child(field(self.tr("Group"), form.group.clone(), theme).flex_1()),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(field(self.tr("Host"), form.host.clone(), theme).flex_1())
                    .child(field(self.tr("Port"), form.port.clone(), theme).w(px(100.)))
                    .child(field(self.tr("User"), form.user.clone(), theme).w(px(170.))),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        auth_chip(self.tr("Password"), auth == AuthMode::Password, theme)
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.session_form {
                                        form.auth = AuthMode::Password;
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        auth_chip(self.tr("Private key"), auth == AuthMode::PublicKey, theme)
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.session_form {
                                        form.auth = AuthMode::PublicKey;
                                    }
                                    cx.notify();
                                }),
                            ),
                    ),
            );

        if auth == AuthMode::Password {
            card = card.child(field(self.tr("Password"), form.secret.clone(), theme));
        } else {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .child(self.tr("Private key file")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .bg(rgbc(theme.background))
                                    .border_1()
                                    .border_color(rgbc(theme.border))
                                    .rounded_md()
                                    .child(form.key_path.clone()),
                            )
                            .child(secondary_button(self.tr("Browse…"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.pick_private_key(window, cx)
                                }),
                            )),
                    ),
            );
            card = card.child(field(
                self.tr("Key passphrase (optional)"),
                form.secret.clone(),
                theme,
            ));
        }

        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgbc(theme.muted))
                        .child(self.tr("Login script (runs after connect)")),
                )
                .child(
                    div()
                        .h(px(104.))
                        .w_full()
                        .overflow_hidden()
                        .rounded_md()
                        .border_1()
                        .border_color(rgbc(theme.border))
                        .child(form.login_script.clone()),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(rgbc(theme.muted))
                        .child(self.tr(
                            "Commands: expect <text> [timeout_ms], send <text>, wait <ms>; other lines are sent as commands.",
                        )),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(rgbc(theme.muted))
                        .child(self.tr(
                            "The script is stored in config.toml in plain text; avoid embedding secrets.",
                        )),
                ),
        );

        card = card
            .child(
                div()
                    .flex()
                    .gap_5()
                    .child(
                        checkbox(
                            self.tr(if auth == AuthMode::Password {
                                "Save password in keychain"
                            } else {
                                "Save passphrase in keychain"
                            }),
                            save_secret,
                            theme,
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.session_form {
                                    form.save_secret = !form.save_secret;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        checkbox(self.tr("Log this session"), logging, theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.session_form {
                                    form.logging = !form.logging;
                                }
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_size(px(10.5))
                            .text_color(rgbc(status_color))
                            .text_ellipsis()
                            .child(status_text),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                secondary_button(self.tr("Test connection"), theme).on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.test_session(cx)),
                                ),
                            )
                            .child(secondary_button(self.tr("Cancel"), theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.close_session_dialog(cx)),
                            ))
                            .child(
                                primary_button(self.tr("Save & connect"), theme).on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.submit_session(window, cx)
                                    }),
                                ),
                            ),
                    ),
            );

        card
    }

    fn render_plugins_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let mut rows = div()
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(380.))
            .id("plugin-rows")
            .overflow_y_scroll();
        for plugin in &self.plugin_infos {
            let color = match plugin.state {
                PluginState::Active => rgbc(theme.success),
                PluginState::Pending | PluginState::Loading => rgbc(theme.accent),
                PluginState::Failed => rgbc(theme.danger),
                _ => rgbc(theme.muted),
            };
            let is_highlighter = plugin.id.to_string() == "highlights";
            rows =
                rows.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgbc(theme.background))
                        .border_1()
                        .border_color(rgbc(theme.border))
                        .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(color))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgbc(theme.foreground))
                                                .child(self.plugin_name(
                                                    &plugin.id.to_string(),
                                                    &plugin.name,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(9.5))
                                                .text_color(rgbc(theme.muted))
                                                .child(self.tr_args(
                                                    "v{version} · {state}",
                                                    &[
                                                        ("version", plugin.version.to_string()),
                                                        (
                                                            "state",
                                                            self.status_label(plugin.state.label()),
                                                        ),
                                                    ],
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(rgbc(theme.muted))
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(if let Some(error) = &plugin.error {
                                            error.clone()
                                        } else if plugin.description.is_empty() {
                                            plugin.id.to_string()
                                        } else {
                                            self.plugin_description(
                                                &plugin.id.to_string(),
                                                &plugin.description,
                                            )
                                        }),
                                ),
                        )
                        .child(if is_highlighter {
                            secondary_button(self.tr("Reload"), theme)
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.reload_highlighter(cx)),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .text_size(px(9.5))
                                .text_color(rgbc(theme.muted))
                                .child(self.tr("core"))
                                .into_any_element()
                        }),
                );
        }

        let diagnostics = self.kernel.diagnostics();
        let mut log = div()
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(150.))
            .id("diagnostic-log")
            .overflow_y_scroll();
        for diagnostic in diagnostics.iter().rev().take(12) {
            let color = match diagnostic.level {
                xcord_cordis::DiagnosticLevel::Error => rgbc(theme.danger),
                xcord_cordis::DiagnosticLevel::Warn => rgbc(theme.accent),
                xcord_cordis::DiagnosticLevel::Info => rgbc(theme.muted),
            };
            log = log.child(
                div()
                    .text_size(px(10.))
                    .text_color(color)
                    .child(format!("[{}] {}", diagnostic.level, diagnostic.message)),
            );
        }

        let active = self
            .plugin_infos
            .iter()
            .filter(|p| p.state == PluginState::Active)
            .count();
        div()
            .w(px(760.))
            .max_h(px(620.))
            .bg(rgbc(theme.panel_alt))
            .border_1()
            .border_color(rgbc(theme.border))
            .rounded_lg()
            .shadow_lg()
            .p(px(22.))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Plugins")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr_args(
                                        "{active} active / {total} registered",
                                        &[
                                            ("active", active.to_string()),
                                            ("total", self.plugin_infos.len().to_string()),
                                        ],
                                    )),
                            )
                            .child(
                                div()
                                    .id("plugins-close")
                                    .text_size(px(18.))
                                    .text_color(rgbc(theme.muted))
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(rgbc(theme.danger)))
                                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.plugins_panel = false;
                                        cx.notify();
                                    }))
                                    .child("×"),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Everything is a plugin. Unloading a service cascades to its dependents; effects run in reverse order.")),
            )
            .child(rows)
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Kernel diagnostics")),
            )
            .child(log)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .child(self.tr("Highlighter reload is live. Core plugins restart with the app.")),
                    )
                    .child(
                        secondary_button(self.tr("Reinitialize highlighter"), theme).on_mouse_up(MouseButton::Left, 
                            cx.listener(|this, _, _, cx| this.reload_highlighter(cx)),
                        ),
                    ),
            )
    }

    fn render_settings_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(form) = self.settings_form.as_ref() else {
            return div();
        };
        let settings_hint =
            self.tr("Changes apply live. Some plugin options need a plugin reload.");
        let themes = self.themes.themes();
        let mut cards = div().flex().gap_2();
        for candidate in &themes {
            let selected = candidate.id == form.theme_id;
            let id = candidate.id.to_string();
            cards = cards.child(
                div()
                    .id(SharedString::from(format!("theme-{}", candidate.id)))
                    .flex_1()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(rgb_u32(candidate.background)))
                    .border_2()
                    .border_color(if selected {
                        rgbc(theme.accent)
                    } else {
                        rgbc(theme.border)
                    })
                    .cursor_pointer()
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.apply_theme(id.clone(), cx);
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(rgb_u32(candidate.foreground)))
                            .child(candidate.name),
                    ),
            );
        }

        let error = form.error.clone();
        div()
            .w(px(620.))
            .bg(rgbc(theme.panel_alt))
            .border_1()
            .border_color(rgbc(theme.border))
            .rounded_lg()
            .shadow_lg()
            .p(px(22.))
            .flex()
            .flex_col()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.settings_form = None;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Settings")),
                    )
                    .child(
                        div()
                            .id("settings-close")
                            .text_size(px(18.))
                            .text_color(rgbc(theme.muted))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgbc(theme.danger)))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_form = None;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Language")),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        auth_chip("中文（简体）", form.language == "zh-CN", theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.settings_form {
                                    form.language = "zh-CN".into();
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        auth_chip("English", form.language == "en-US", theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.settings_form {
                                    form.language = "en-US".into();
                                }
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Theme")),
            )
            .child(cards)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgbc(theme.foreground))
                            .child(self.tr("Font size")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(small_button("−", theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.settings_form {
                                        form.font_size = (form.font_size - 1.0).clamp(9.0, 28.0);
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .w(px(44.))
                                    .text_size(px(12.))
                                    .text_color(rgbc(theme.foreground))
                                    .child(format!("{:.0}", form.font_size)),
                            )
                            .child(small_button("+", theme).on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.settings_form {
                                        form.font_size = (form.font_size + 1.0).clamp(9.0, 28.0);
                                    }
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        checkbox(self.tr("Copy on select"), form.copy_on_select, theme)
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.settings_form {
                                        form.copy_on_select = !form.copy_on_select;
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        checkbox(self.tr("Compose bar"), form.compose_bar, theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.settings_form {
                                    form.compose_bar = !form.compose_bar;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        checkbox(self.tr("Strict host keys"), form.strict_host_keys, theme)
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.settings_form {
                                        form.strict_host_keys = !form.strict_host_keys;
                                    }
                                    cx.notify();
                                }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        checkbox(self.tr("Session logging"), form.logging, theme).on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.settings_form {
                                    form.logging = !form.logging;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        checkbox(self.tr("Output highlighting"), form.highlight, theme)
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.settings_form {
                                        form.highlight = !form.highlight;
                                    }
                                    cx.notify();
                                }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgbc(theme.foreground))
                                    .child(self.tr("Command history limit")),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr("Maximum saved commands per terminal.")),
                            ),
                    )
                    .child(
                        div()
                            .w(px(86.))
                            .h(px(26.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_sm()
                            .bg(rgbc(theme.background))
                            .border_1()
                            .border_color(rgbc(theme.border))
                            .child(form.command_history_limit_input.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgbc(theme.foreground))
                                    .child(self.tr("Log retention (days)")),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgbc(theme.muted))
                                    .child(self.tr("Daily and 5 MB rotation; older files are deleted.")),
                            ),
                    )
                    .child(
                        div()
                            .w(px(86.))
                            .h(px(26.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_sm()
                            .bg(rgbc(theme.background))
                            .border_1()
                            .border_color(rgbc(theme.border))
                            .child(form.log_retention_input.clone()),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("Download folder")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .h(px(32.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .bg(rgbc(theme.panel))
                            .border_1()
                            .border_color(rgbc(theme.border))
                            .child(form.download_dir.clone()),
                    )
                    .child(small_button(self.tr("Browse…"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.pick_settings_download_dir(cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        checkbox(
                            self.tr("Choose another folder after saving"),
                            form.download_ask,
                            theme,
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.settings_form {
                                    form.download_ask = !form.download_ask;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgbc(theme.muted))
                            .child(self.tr(
                                "When enabled, the file is saved first and then moved to the folder you pick.",
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        checkbox(
                            self.tr("Reveal completed downloads in the file manager"),
                            form.download_reveal,
                            theme,
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.settings_form {
                                    form.download_reveal = !form.download_reveal;
                                }
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(if error.is_some() {
                        rgbc(theme.danger)
                    } else {
                        rgbc(theme.muted)
                    })
                    .child(error.unwrap_or(settings_hint)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(secondary_button(self.tr("Cancel"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.settings_form = None;
                            cx.notify();
                        }),
                    ))
                    .child(primary_button(self.tr("Save"), theme).on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.save_settings(window, cx)),
                    )),
            )
    }

    fn render_palette(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme();
        let Some(palette) = self.palette.as_ref() else {
            return div();
        };
        let commands = self.filtered_commands(cx);
        let selected = palette.selected.min(commands.len().saturating_sub(1));
        let mut rows = div()
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(360.))
            .id("palette-rows")
            .overflow_y_scroll()
            .p_1();
        for (index, command) in commands.iter().enumerate() {
            let id = command.id;
            let is_selected = index == selected;
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("command-{}", command.id)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(if is_selected {
                        rgba(theme.accent, 0.16)
                    } else {
                        rgba(theme.panel_alt, 0.0)
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme.accent, 0.1)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.palette = None;
                            this.commands.run(id, &this.ctx);
                            this.sync(cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgbc(theme.foreground))
                                    .child(self.command_title(command)),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgbc(theme.muted))
                                    .child(self.command_category(command)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgbc(theme.muted))
                            .child(command.shortcut.unwrap_or("").to_string()),
                    ),
            );
        }
        if commands.is_empty() {
            rows = rows.child(
                div()
                    .p_4()
                    .text_size(px(11.))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("No matching commands.")),
            );
        }

        div()
            .w(px(640.))
            .bg(rgbc(theme.panel_alt))
            .border_1()
            .border_color(rgbc(theme.border))
            .rounded_lg()
            .shadow_lg()
            .p(px(12.))
            .flex()
            .flex_col()
            .gap_2()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.palette = None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "up" => {
                        if let Some(palette) = &mut this.palette {
                            palette.selected = palette.selected.saturating_sub(1);
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "down" => {
                        if let Some(palette) = &mut this.palette {
                            palette.selected = palette.selected.saturating_add(1);
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.execute_palette(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .bg(rgbc(theme.background))
                    .border_1()
                    .border_color(rgbc(theme.border))
                    .rounded_md()
                    .child(palette.input.clone()),
            )
            .child(rows)
            .child(
                div()
                    .px_2()
                    .text_size(px(9.5))
                    .text_color(rgbc(theme.muted))
                    .child(self.tr("↑↓ navigate · Enter run · Esc close")),
            )
    }

    fn render_notice(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = self.theme();
        let Some(notice) = self.notice.as_ref() else {
            return div().into_any_element();
        };
        let color = match notice.level {
            NoticeLevel::Info => theme.accent,
            NoticeLevel::Warning => theme.accent,
            NoticeLevel::Error => theme.danger,
            NoticeLevel::Success => theme.success,
        };
        let right = if self.ai_open { px(418.) } else { px(18.) };
        div()
            .absolute()
            .bottom(px(40.))
            .right(right)
            .w(px(380.))
            .p_3()
            .rounded_md()
            .bg(rgbc(theme.panel_alt))
            .border_1()
            .border_color(rgbc(color))
            .id("notice-card")
            .shadow_lg()
            .cursor_pointer()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgbc(theme.foreground))
                    .child(notice.message.clone()),
            )
            .into_any_element()
    }
}

impl Render for XcordApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        self.apply_pending_focus(window, cx);

        if let Some(notice) = &self.notice {
            if notice.at.elapsed() > Duration::from_secs(6) {
                self.notice = None;
            }
        }

        let theme = self.theme().clone();
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .bg(rgbc(theme.background))
            .text_color(rgbc(theme.foreground))
            .font(ui_font())
            .text_size(px(13.))
            .on_key_down(cx.listener(Self::global_key))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| this.dismiss_context_menus(cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.dismiss_context_menus(cx)),
            )
            .capture_any_mouse_up(cx.listener(|this, _, _, cx| this.finish_resize(cx)))
            .child(self.render_header(cx));
        let body = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .child(self.render_sidebar(cx))
            .child(self.render_resize_handle(ResizeKind::Sidebar, cx))
            .child(self.render_main(cx))
            .when(
                self.automation_open && !self.automation_fullscreen,
                |body| {
                    body.child(
                        div()
                            .h_full()
                            .flex()
                            .flex_shrink_0()
                            .child(self.render_resize_handle(ResizeKind::Automation, cx))
                            .child(self.render_automation_panel(cx)),
                    )
                },
            )
            .when(self.ai_open, |body| {
                body.child(
                    div()
                        .h_full()
                        .flex()
                        .flex_shrink_0()
                        .child(self.render_resize_handle(ResizeKind::Ai, cx))
                        .child(self.render_ai_panel(cx)),
                )
            });
        let content = if self.automation_open && self.automation_fullscreen {
            modal_shell(self.render_automation(cx))
        } else if self.b64_upload_open {
            modal_shell(self.render_b64_upload(cx))
        } else if self.base64_error.is_some() {
            modal_shell(self.render_base64_error(cx))
        } else if self.quick_commands_open {
            modal_shell(self.render_quick_commands(cx))
        } else if self.ftp_open {
            modal_shell(self.render_ftp_panel(cx))
        } else if self.tab_rename.is_some() {
            modal_shell(self.render_tab_rename_dialog(cx))
        } else if self.tab_group_form.is_some() {
            modal_shell(self.render_tab_group_dialog(cx))
        } else if self.group_form.is_some() {
            modal_shell(self.render_group_dialog(cx))
        } else if self.session_form.is_some() {
            // Keep dialogs in normal layout flow. Absolute overlays in this
            // GPUI version paint correctly but their children miss mouse
            // hit-testing, which made fields and Test/Save buttons dead.
            modal_shell(self.render_session_dialog(cx))
        } else if self.transfer_open {
            modal_shell(self.render_transfer_panel(cx))
        } else if self.session_group_picker.is_some() && self.session_group_ready {
            modal_shell(self.render_session_group_picker(cx))
        } else if self.settings_form.is_some() {
            modal_shell(self.render_settings_panel(cx))
        } else if self.ai_config.is_some() {
            modal_shell(self.render_ai_config(cx))
        } else if self.plugins_panel {
            modal_shell(self.render_plugins_panel(cx))
        } else if self.palette.is_some() {
            palette_shell(self.render_palette(cx))
        } else {
            body
        };
        root = root.child(content);
        root = root.child(self.render_notice(cx));
        root
    }
}

impl Drop for XcordApp {
    fn drop(&mut self) {
        self.kernel.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Small style helpers

fn modal_shell(content: Div) -> Div {
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .justify_center()
        .items_center()
        .bg(rgba([0, 0, 0], 0.55))
        .child(content)
}

fn palette_shell(content: Div) -> Div {
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .justify_center()
        .items_start()
        .pt(px(90.))
        .bg(rgba([0, 0, 0], 0.35))
        .child(content)
}

fn render_ai_message(
    index: usize,
    message: &AiMessageView,
    theme: &Theme,
    copy_label: &str,
    selected: bool,
    text: Entity<SelectableText>,
    markdown_view: Option<&crate::markdown::MarkdownView>,
    cx: &mut Context<XcordApp>,
) -> Div {
    let is_tool = message.role.starts_with("Tool");
    let mut card = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(if selected {
            rgbc(theme.accent)
        } else {
            rgba([0, 0, 0], 0.0)
        })
        .when(selected, |card| card.bg(rgba(theme.accent, 0.08)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _, _window, cx| {
                this.ai_selected_message.set(Some(index));
                this.ai_menu_open.set(true);
                cx.stop_propagation();
                cx.notify();
            }),
        );
    if is_tool {
        card = card.bg(rgbc(theme.panel_alt)).border_color(if selected {
            rgbc(theme.accent)
        } else {
            rgbc(theme.border)
        });
    }
    let role = match (&message.tool, message.role.as_str()) {
        (Some(tool), _) => format!("{} · {tool}", message.role),
        _ => message.role.clone(),
    };
    let copy_text = message.text.clone();
    card.child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.ai_selected_message.set(Some(index));
                    this.ai_menu_open.set(false);
                    let handle = this.ai_input.read(cx).focus_handle(cx);
                    window.focus(&handle);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(if message.role == "You" {
                        rgbc(theme.accent)
                    } else if message.role == "AI" {
                        rgbc(theme.success)
                    } else {
                        rgbc(theme.muted)
                    })
                    .child(role),
            )
            .child(
                div()
                    .id(SharedString::from(format!("ai-copy-{index}")))
                    .text_size(px(9.5))
                    .text_color(rgbc(theme.muted))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgbc(theme.accent)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        }),
                    )
                    .child(copy_label.to_string()),
            ),
    )
    .child(if let Some(view) = markdown_view {
        div().w_full().min_w(px(0.)).child(view.render())
    } else {
        div().w_full().min_w(px(0.)).child(text)
    })
}

#[derive(Debug)]
enum Base64DecodeError {
    Empty,
    NotFound,
    Invalid(String),
}

enum Base64CaptureOutcome {
    DecodeError(Base64DecodeError),
    SaveError(String),
    Saved {
        path: PathBuf,
        raw_len: usize,
        bytes_len: usize,
    },
}

fn decode_base64_output(raw: &str) -> Result<(String, Vec<u8>), Base64DecodeError> {
    let clean = strip_ansi(raw);
    if clean.trim().is_empty() {
        return Err(Base64DecodeError::Empty);
    }
    let lines = clean.lines().map(str::trim).collect::<Vec<_>>();
    let mut groups: Vec<(usize, String)> = Vec::new();
    let mut current: Option<(usize, String)> = None;
    for (index, line) in lines.iter().enumerate() {
        if line.is_empty() {
            if let Some((start, data)) = current.take() {
                groups.push((start, data));
            }
            continue;
        }
        if let Some(compact) = base64_line(line) {
            if let Some((_, data)) = current.as_mut() {
                data.push_str(&compact);
            } else {
                current = Some((index, compact));
            }
        } else if let Some((start, data)) = current.take() {
            groups.push((start, data));
        }
    }
    if let Some((start, data)) = current.take() {
        groups.push((start, data));
    }
    let Some((start, data)) = groups
        .into_iter()
        .filter(|(_, data)| data.len() >= 8 && data.len() % 4 != 1)
        .last()
    else {
        return Err(Base64DecodeError::NotFound);
    };
    let name = base64_filename(&lines, start);
    let bytes = decode_base64_data(&data).map_err(|error| Base64DecodeError::Invalid(error))?;
    Ok((name, bytes))
}

fn base64_line(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    for command in ["base64", "echo", "printf", "cat", "sudo", "python", "perl"] {
        if lower == command
            || lower.starts_with(&format!("{command} "))
            || lower.starts_with(&format!("{command}\t"))
            || lower.starts_with(&format!("{command}'"))
            || lower.starts_with(&format!("{command}\""))
        {
            return None;
        }
    }
    if let Some(token) = valid_base64_prefix(line) {
        if token.len() == line.len() && token.len() >= 4 {
            return Some(token);
        }
    }
    let suffix_at = line
        .find('@')
        .or_else(|| line.find('=').map(|index| index + 1));
    let Some(cut) = suffix_at else {
        return None;
    };
    let candidate = line[..cut].trim_end_matches(|ch: char| ch == '=');
    // Do not mistake short prompt fragments such as `root@host:$` for
    // Base64 data just because the text before `@` happens to be decodable.
    if candidate.len() < 8 {
        return None;
    }
    let padding = line[..cut].len() - candidate.len();
    let mut token = valid_base64_prefix(candidate)?;
    if padding > 0 {
        token.push_str(&"=".repeat(padding.min(2)));
    }
    if token.len() >= 4 && token.len() % 4 != 1 {
        Some(token)
    } else {
        None
    }
}

fn valid_base64_prefix(line: &str) -> Option<String> {
    let mut token = String::new();
    let mut padding = 0;
    for ch in line.chars() {
        match ch {
            ch if ch.is_ascii_alphanumeric()
                || ch == '+'
                || ch == '/'
                || ch == '-'
                || ch == '_' =>
            {
                if padding > 0 {
                    break;
                }
                token.push(ch);
            }
            '=' => {
                if token.is_empty() || padding >= 2 {
                    break;
                }
                token.push('=');
                padding += 1;
            }
            _ => break,
        }
    }
    if token.is_empty() {
        return None;
    }
    if token.len() % 4 == 1 {
        return None;
    }
    if token.len() < 4 {
        return None;
    }
    Some(token)
}

fn decode_base64_data(data: &str) -> Result<Vec<u8>, String> {
    let normalized = data.replace('-', "+").replace('_', "/");
    if normalized.len() % 4 != 0 {
        return Err(format!(
            "Base64 stream is incomplete ({} characters, not a multiple of 4)",
            normalized.len()
        ));
    }
    let padded = normalized;
    base64::engine::general_purpose::STANDARD
        .decode(padded.as_bytes())
        .map_err(|error| error.to_string())
}

fn base64_filename(lines: &[&str], start: usize) -> String {
    for line in lines[..start].iter().rev().take(8) {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("filename:")
            .or_else(|| lower.strip_prefix("file:"))
        {
            let _ = rest;
            if let Some(colon) = line.find(':') {
                let name = line[colon + 1..].trim();
                if !name.is_empty() {
                    return sanitize_filename(name);
                }
            }
        }
    }
    for line in lines[..start].iter().rev().take(20) {
        if line.contains("base64") {
            if let Some(name) = filename_from_command(line) {
                return sanitize_filename(&name);
            }
        }
    }
    format!("base64-{}.bin", epoch_seconds())
}

fn filename_from_command(line: &str) -> Option<String> {
    let tokens = shell_command_tokens(line);
    if let Some(name) = filename_from_tokens(&tokens) {
        return Some(name);
    }
    // Nested SSH commands are often quoted as one argument:
    //   ssh node "base64 /tmp/abc.txt"
    // The outer tokenizer keeps that entire argument as one token, so parse
    // whitespace-containing tokens once more.
    for token in &tokens {
        if token.chars().any(char::is_whitespace) {
            let nested = shell_command_tokens(token);
            if let Some(name) = filename_from_tokens(&nested) {
                return Some(name);
            }
        }
    }
    None
}

fn filename_from_tokens(tokens: &[String]) -> Option<String> {
    let base_index = tokens
        .iter()
        .rposition(|token| token == "base64" || token.ends_with("/base64"))?;
    let mut index = base_index + 1;
    while index < tokens.len() {
        let token = tokens[index].as_str();
        match token {
            "|" | ";" | "&&" | "||" | "&" | ">" | ">>" | "&>" | "2>" | "2>>" | "1>" | "1>>" => {
                return None
            }
            "<" => {
                return tokens
                    .get(index + 1)
                    .filter(|name| !name.is_empty())
                    .cloned();
            }
            "--" => return tokens.get(index + 1).cloned(),
            "-w" | "--wrap" => {
                index += 2;
                continue;
            }
            value if value.starts_with("--wrap=") => {
                index += 1;
                continue;
            }
            value if value.starts_with('-') => {
                index += 1;
                continue;
            }
            value if value.starts_with('<') && value.len() > 1 => {
                return Some(value[1..].to_string());
            }
            value if !value.is_empty() => return Some(value.to_string()),
            _ => index += 1,
        }
    }
    None
}

/// Lightweight shell word splitting for parsing the command line on the
/// terminal, including multiple spaces, tabs, quotes and backslash escapes.
fn shell_command_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let flush = |tokens: &mut Vec<String>, current: &mut String| {
        if !current.is_empty() {
            tokens.push(std::mem::take(current));
        }
    };
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else if ch == '\\' && active == '"' {
                escaped = true;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            ' ' | '\t' | '\r' | '\n' => flush(&mut tokens, &mut current),
            '"' | '\'' => quote = Some(ch),
            '\\' => escaped = true,
            '|' | ';' | '&' | '>' | '<' => {
                let fd = if ch == '>'
                    && !current.is_empty()
                    && current.chars().all(|c| c.is_ascii_digit())
                {
                    let fd = std::mem::take(&mut current);
                    format!("{fd}>")
                } else {
                    flush(&mut tokens, &mut current);
                    String::new()
                };
                if !fd.is_empty() {
                    if chars.peek() == Some(&'>') {
                        chars.next();
                        tokens.push(format!("{fd}>"));
                    } else {
                        tokens.push(fd);
                    }
                } else if ch == '>' && chars.peek() == Some(&'>') {
                    chars.next();
                    tokens.push(">>".into());
                } else if ch == '&' && chars.peek() == Some(&'>') {
                    chars.next();
                    tokens.push("&>".into());
                } else {
                    tokens.push(ch.to_string());
                }
            }
            _ => current.push(ch),
        }
    }
    flush(&mut tokens, &mut current);
    tokens
}

fn sanitize_filename(name: &str) -> String {
    let name = name.trim().trim_matches('"').trim_matches('\'');
    let base = Path::new(name)
        .file_name()
        .and_then(|part| part.to_str())
        .unwrap_or(name);
    let mut result = String::new();
    for ch in base.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            result.push('_');
        } else {
            result.push(ch);
        }
    }
    let result = result.trim().trim_end_matches(['.', ' ']).to_string();
    if result.is_empty() || result == "." || result == ".." {
        format!("base64-{}.bin", epoch_seconds())
    } else {
        result
    }
}

fn save_base64_file(name: &str, bytes: &[u8], dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let name = sanitize_filename(name);
    let path = unique_file_path(dir, &name);
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    Ok(path)
}

fn reveal_in_file_manager(path: &str) {
    let path = Path::new(path);
    let target = if path.exists() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg(format!("/select,{}", target.display()))
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(target)
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(if target.is_dir() {
                target
            } else {
                target.parent().unwrap_or(target)
            })
            .spawn();
    }
}

fn configured_download_dir(settings: &Settings) -> PathBuf {
    let configured = settings.download_dir.trim();
    if configured.is_empty() {
        default_download_dir()
    } else {
        PathBuf::from(configured)
    }
}

fn default_download_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let downloads = home.join("Downloads");
    if downloads.is_dir() {
        downloads
    } else {
        home
    }
}

fn unique_file_path(dir: &Path, name: &str) -> PathBuf {
    let mut path = dir.join(name);
    if !path.exists() {
        return path;
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("file");
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    let mut index = 1;
    loop {
        let candidate = if extension.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{extension}")
        };
        path = dir.join(candidate);
        if !path.exists() {
            return path;
        }
        index += 1;
    }
}

fn move_saved_file(source: &Path, target_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(target_dir).map_err(|error| error.to_string())?;
    if source
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .zip(target_dir.canonicalize().ok())
        .is_some_and(|(left, right)| left == right)
    {
        return Ok(source.to_path_buf());
    }
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "Invalid file name.".to_string())?;
    let target = unique_file_path(target_dir, name);
    if std::fs::rename(source, &target).is_ok() {
        return Ok(target);
    }
    std::fs::copy(source, &target).map_err(|error| error.to_string())?;
    std::fs::remove_file(source).map_err(|error| error.to_string())?;
    Ok(target)
}

fn epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.next() {
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {}
                None => {}
            },
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                output.push('\n');
            }
            '\x08' => {
                output.pop();
            }
            '\n' | '\t' => output.push(ch),
            ch if ch.is_control() => {}
            ch => output.push(ch),
        }
    }
    output
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn decode_quick_command(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            output.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => output.push('\n'),
            Some('r') => output.push('\r'),
            Some('t') => output.push('\t'),
            Some('e') | Some('E') => output.push('\x1b'),
            Some('0') => output.push('\0'),
            Some('\\') => output.push('\\'),
            Some('"') => output.push('"'),
            Some('\'') => output.push('\''),
            Some('x') => {
                let mut hex = String::new();
                for _ in 0..2 {
                    if let Some(next) = chars.peek().copied() {
                        if next.is_ascii_hexdigit() {
                            hex.push(next);
                            chars.next();
                        }
                    }
                }
                if hex.len() == 2 {
                    if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                        output.push(byte as char);
                    }
                } else {
                    output.push_str("\\x");
                    output.push_str(&hex);
                }
            }
            Some('u') => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    let mut hex = String::new();
                    while let Some(next) = chars.peek().copied() {
                        if next == '}' {
                            chars.next();
                            break;
                        }
                        if next.is_ascii_hexdigit() {
                            hex.push(next);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    if let Ok(value) = u32::from_str_radix(&hex, 16) {
                        if let Some(decoded) = char::from_u32(value) {
                            output.push(decoded);
                            continue;
                        }
                    }
                    output.push_str("\\u{");
                    output.push_str(&hex);
                    output.push('}');
                } else {
                    output.push_str("\\u");
                }
            }
            Some(other) => {
                output.push('\\');
                output.push(other);
            }
            None => output.push('\\'),
        }
    }
    output
}

fn remote_parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => trimmed[..index].to_string(),
    }
}

fn local_parent(path: &str) -> String {
    let path = std::path::Path::new(path);
    path.parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn mask_token(token: &str) -> String {
    if token.len() <= 10 {
        return "…".into();
    }
    format!("{}…{}", &token[..6], &token[token.len() - 4..])
}

fn ui_font() -> Font {
    if cfg!(windows) {
        gpui::font("Segoe UI")
    } else if cfg!(target_os = "macos") {
        gpui::font("SF Pro Text")
    } else {
        gpui::font("Inter")
    }
}

pub(crate) fn rgbc(color: [u8; 3]) -> Rgba {
    rgb(rgb_u32(color))
}

fn rgb_u32(color: [u8; 3]) -> u32 {
    ((color[0] as u32) << 16) | ((color[1] as u32) << 8) | color[2] as u32
}

pub(crate) fn rgba(color: [u8; 3], alpha: f32) -> Rgba {
    gpui::rgba((rgb_u32(color) << 8) | (alpha.clamp(0.0, 1.0) * 255.0) as u32)
}

fn input_colors(theme: &Theme) -> (Hsla, Hsla, Hsla, Hsla) {
    (
        rgbc(theme.foreground).into(),
        rgba(theme.muted, 0.75).into(),
        rgba(theme.accent, 0.28).into(),
        rgbc(theme.cursor).into(),
    )
}

fn primary_button(label: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    let label = label.into();
    let bg = rgbc(theme.accent);
    let fg = rgbc(theme.background);
    div()
        .id(SharedString::from(format!("primary-{label}")))
        .h(px(32.))
        .px_3()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.opacity(0.88))
        .child(label)
}

fn secondary_button(label: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(SharedString::from(format!("secondary-{label}")))
        .h(px(32.))
        .px_3()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(rgbc(theme.panel_alt))
        .border_1()
        .border_color(rgbc(theme.border))
        .text_color(rgbc(theme.foreground))
        .text_size(px(11.5))
        .cursor_pointer()
        .hover(|style| style.bg(rgbc(theme.background)))
        .child(label)
}

fn small_button(label: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(SharedString::from(format!("small-{label}")))
        .h(px(28.))
        .px_2()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(rgbc(theme.panel_alt))
        .border_1()
        .border_color(rgbc(theme.border))
        .text_color(rgbc(theme.muted))
        .text_size(px(10.5))
        .cursor_pointer()
        .hover(|style| style.text_color(rgbc(theme.foreground)))
        .child(label)
}

fn checkbox(label: impl Into<SharedString>, checked: bool, theme: &Theme) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(SharedString::from(format!("check-{label}")))
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .child(
            div()
                .w(px(14.))
                .h(px(14.))
                .rounded_sm()
                .border_1()
                .border_color(if checked {
                    rgbc(theme.accent)
                } else {
                    rgbc(theme.border)
                })
                .bg(if checked {
                    rgbc(theme.accent)
                } else {
                    rgbc(theme.background)
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.))
                .text_color(rgbc(theme.background))
                .child(if checked { "✓" } else { "" }),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgbc(theme.muted))
                .child(label),
        )
}

fn field(label: impl Into<SharedString>, input: Entity<TextInput>, theme: &Theme) -> Div {
    let label = label.into();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w(px(0.))
        .child(
            div()
                .text_size(px(10.))
                .text_color(rgbc(theme.muted))
                .child(label),
        )
        .child(
            div()
                .bg(rgbc(theme.background))
                .border_1()
                .border_color(rgbc(theme.border))
                .rounded_md()
                .child(input),
        )
}

fn auth_chip(label: impl Into<SharedString>, selected: bool, theme: &Theme) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(SharedString::from(format!("auth-{label}")))
        .h(px(28.))
        .px_3()
        .flex()
        .items_center()
        .rounded_md()
        .bg(if selected {
            rgba(theme.accent, 0.18)
        } else {
            rgbc(theme.background)
        })
        .border_1()
        .border_color(if selected {
            rgbc(theme.accent)
        } else {
            rgbc(theme.border)
        })
        .text_color(if selected {
            rgbc(theme.accent)
        } else {
            rgbc(theme.muted)
        })
        .text_size(px(10.5))
        .cursor_pointer()
        .child(label)
}

#[cfg(test)]
mod quick_command_tests {
    use super::decode_quick_command;

    #[test]
    fn decodes_supported_escapes() {
        assert_eq!(decode_quick_command(r"echo a\tb"), "echo a\tb");
        assert_eq!(decode_quick_command(r"echo a\nb"), "echo a\nb");
        assert_eq!(decode_quick_command(r"echo a\rb"), "echo a\rb");
        assert_eq!(
            decode_quick_command(r"echo \e[31mred"),
            "echo \u{1b}[31mred"
        );
        assert_eq!(decode_quick_command(r"echo \x41"), "echo A");
        assert_eq!(decode_quick_command(r"echo \u{41}"), "echo A");
    }

    #[test]
    fn preserves_literal_backslashes_and_unknown_escapes() {
        assert_eq!(decode_quick_command(r"echo a\\nb"), r"echo a\nb");
        assert_eq!(decode_quick_command(r"C:\Users\a_xub"), r"C:\Users\a_xub");
        assert_eq!(decode_quick_command(r"echo \q"), r"echo \q");
    }
}

#[cfg(test)]
mod base64_capture_tests {
    use super::{
        configured_download_dir, decode_base64_output, filename_from_command, move_saved_file,
        save_base64_file, shell_command_tokens, shell_quote, Base64DecodeError,
    };
    use xcord_store::Settings;

    #[test]
    fn decodes_command_output_and_uses_command_filename() {
        let output = "base64 hello.txt\r\naGVsbG8=\r\nxubao@host:~$ ";
        let (name, bytes) = decode_base64_output(output).unwrap();
        assert_eq!(name, "hello.txt");
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn decodes_wrapped_output_and_file_header() {
        let output = "FILE: notes.txt\nSGVs\nbG8g\nd29y\nbGQ=\n";
        let (name, bytes) = decode_base64_output(output).unwrap();
        assert_eq!(name, "notes.txt");
        assert_eq!(bytes, b"Hello world");
    }

    #[test]
    fn ignores_ansi_and_prompt_text() {
        let output = "\u{1b}[32mbase64 data.bin\u{1b}[0m\r\n\u{1b}[1maGVsbG8=\u{1b}[0m\r\n$ ";
        let (name, bytes) = decode_base64_output(output).unwrap();
        assert_eq!(name, "data.bin");
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn decodes_output_without_trailing_newline() {
        let output = "printf 'aGVsbG8='\r\naGVsbG8=xubao@host:~$ ";
        let (_, bytes) = decode_base64_output(output).unwrap();
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn ignores_command_echo_lines() {
        let output = "printf 'aGVsbG8='\r\naGVsbG8=\r\nxubao@host:~$ ";
        let (_, bytes) = decode_base64_output(output).unwrap();
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn saves_and_moves_in_configured_folder() {
        let root = std::env::temp_dir().join(format!("xcord-download-test-{}", std::process::id()));
        let source_dir = root.join("incoming");
        let target_dir = root.join("chosen");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&source_dir).unwrap();
        let mut settings = Settings::default();
        settings.download_dir = source_dir.to_string_lossy().into_owned();
        assert_eq!(configured_download_dir(&settings), source_dir);
        let saved =
            save_base64_file("hello.txt", b"hello", &configured_download_dir(&settings)).unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"hello");
        let moved = move_saved_file(&saved, &target_dir).unwrap();
        assert_eq!(moved.parent().unwrap(), target_dir);
        assert_eq!(std::fs::read(&moved).unwrap(), b"hello");
        assert!(!saved.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_filenames_with_spaces_tabs_and_quotes() {
        assert_eq!(
            filename_from_command("xubao@xbc:~$ base64    abc.txt"),
            Some("abc.txt".into())
        );
        assert_eq!(
            filename_from_command("base64\t\t/path/to/report.txt"),
            Some("/path/to/report.txt".into())
        );
        assert_eq!(
            filename_from_command("base64 --wrap=0 'my report.txt'"),
            Some("my report.txt".into())
        );
        assert_eq!(
            filename_from_command("base64 \"a b.txt\" > out.bin"),
            Some("a b.txt".into())
        );
        assert_eq!(filename_from_command("base64 abc"), Some("abc".into()));
    }

    #[test]
    fn parses_nested_ssh_base64_command() {
        assert_eq!(
            filename_from_command("ssh -i key xubao@node \"base64 /tmp/abc.txt\""),
            Some("/tmp/abc.txt".into())
        );
        assert_eq!(
            filename_from_command("ssh -i key xubao@node 'base64 -w 0 /var/log/report.txt'"),
            Some("/var/log/report.txt".into())
        );
    }

    #[test]
    fn parses_base64_options_and_redirection() {
        assert_eq!(
            filename_from_command("base64 -w 0 abc.txt"),
            Some("abc.txt".into())
        );
        assert_eq!(
            filename_from_command("/usr/bin/base64 --decode < input.log"),
            Some("input.log".into())
        );
        assert_eq!(
            filename_from_command("base64 -w0 abc.txt | ssh other"),
            Some("abc.txt".into())
        );
    }

    #[test]
    fn does_not_treat_prompt_or_redirect_as_filename() {
        assert_eq!(filename_from_command("xubao@host:~$ cd /tmp"), None);
        assert_eq!(filename_from_command("base64 -w 0 2>/dev/null"), None);
        assert_eq!(filename_from_command("base64 > out.txt"), None);
    }

    #[test]
    fn shell_tokens_preserve_quoted_words() {
        assert_eq!(
            shell_command_tokens("base64\t\"a b.txt\" '<input file>'"),
            vec!["base64", "a b.txt", "<input file>"]
        );
    }

    #[test]
    fn missing_suffix_gets_numbered() {
        let dir = std::env::temp_dir().join(format!("xcord-duplicate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = save_base64_file("abc.txt", b"one", &dir).unwrap();
        let second = save_base64_file("abc.txt", b"two", &dir).unwrap();
        assert_eq!(first.file_name().unwrap(), "abc.txt");
        assert_eq!(second.file_name().unwrap(), "abc (1).txt");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_quote_escapes_paths() {
        assert_eq!(shell_quote("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(shell_quote("a'b"), r#"'a'\''b'"#);
    }

    #[test]
    fn reports_missing_base64() {
        assert!(matches!(
            decode_base64_output("just a normal command\r\n"),
            Err(Base64DecodeError::NotFound)
        ));
        assert!(matches!(
            decode_base64_output(""),
            Err(Base64DecodeError::Empty)
        ));
    }
}

#[cfg(windows)]
pub(crate) mod screen_drag {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetClientRect(window: *mut c_void, rect: *mut Rect) -> i32;
        fn ClientToScreen(window: *mut c_void, point: *mut Point) -> i32;
        fn GetCursorPos(point: *mut Point) -> i32;
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetWindowRect(window: *mut c_void, rect: *mut Rect) -> i32;
        fn SetWindowPos(
            window: *mut c_void,
            insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn SetForegroundWindow(window: *mut c_void) -> i32;
        fn PostMessageW(window: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    #[derive(Clone, Copy)]
    pub struct ClientRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    impl ClientRect {
        pub fn contains(&self, x: i32, y: i32) -> bool {
            x >= self.left && x < self.right && y >= self.top && y < self.bottom
        }
    }

    pub fn client_rect() -> Option<ClientRect> {
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null() {
                return None;
            }
            let mut rect = Rect::default();
            if GetClientRect(window, &mut rect) == 0 {
                return None;
            }
            let mut top_left = Point {
                x: rect.left,
                y: rect.top,
            };
            let mut bottom_right = Point {
                x: rect.right,
                y: rect.bottom,
            };
            if ClientToScreen(window, &mut top_left) == 0
                || ClientToScreen(window, &mut bottom_right) == 0
            {
                return None;
            }
            Some(ClientRect {
                left: top_left.x,
                top: top_left.y,
                right: bottom_right.x,
                bottom: bottom_right.y,
            })
        }
    }

    pub fn cursor() -> Option<(i32, i32)> {
        unsafe {
            let mut point = Point::default();
            if GetCursorPos(&mut point) == 0 {
                None
            } else {
                Some((point.x, point.y))
            }
        }
    }

    pub fn left_down() -> bool {
        unsafe { GetAsyncKeyState(0x01) < 0 }
    }

    pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        unsafe {
            let mut rect = Rect::default();
            if GetWindowRect(hwnd as *mut c_void, &mut rect) == 0 {
                None
            } else {
                Some((rect.left, rect.top, rect.right, rect.bottom))
            }
        }
    }

    pub fn move_window(hwnd: isize, x: i32, y: i32) {
        const SWP_NOSIZE: u32 = 0x0001;
        const SWP_NOZORDER: u32 = 0x0004;
        const SWP_NOACTIVATE: u32 = 0x0010;
        unsafe {
            SetWindowPos(
                hwnd as *mut c_void,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn activate_window(hwnd: isize) {
        unsafe {
            SetForegroundWindow(hwnd as *mut c_void);
        }
    }

    pub fn close_window(hwnd: isize) {
        const WM_CLOSE: u32 = 0x0010;
        unsafe {
            PostMessageW(hwnd as *mut c_void, WM_CLOSE, 0, 0);
        }
    }

    pub fn foreground_window() -> Option<isize> {
        unsafe {
            let window = GetForegroundWindow();
            (!window.is_null()).then_some(window as isize)
        }
    }
}

#[cfg(not(windows))]
mod screen_drag {
    #[derive(Clone, Copy)]
    pub struct ClientRect;

    impl ClientRect {
        pub fn contains(&self, _x: i32, _y: i32) -> bool {
            false
        }
    }

    pub fn client_rect() -> Option<ClientRect> {
        None
    }

    pub fn cursor() -> Option<(i32, i32)> {
        None
    }

    pub fn left_down() -> bool {
        false
    }

    pub fn window_rect(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        None
    }

    pub fn move_window(_hwnd: isize, _x: i32, _y: i32) {}

    pub fn activate_window(_hwnd: isize) {}

    pub fn close_window(_hwnd: isize) {}

    pub fn foreground_window() -> Option<isize> {
        None
    }
}

#[cfg(test)]
mod base64_tests {
    use super::*;

    #[test]
    fn decodes_a_large_wrapped_base64_stream() {
        let bytes = (0..1024 * 1024)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let mut raw = String::from("base64 /tmp/payload.bin\n");
        for chunk in encoded.as_bytes().chunks(76) {
            raw.push_str(std::str::from_utf8(chunk).unwrap());
            raw.push('\n');
        }
        raw.push_str("xubao@host:~$ ");
        let (_, decoded) = decode_base64_output(&raw).expect("decode");
        assert_eq!(decoded, bytes);
    }

    #[test]
    fn rejects_a_truncated_base64_stream() {
        assert!(decode_base64_data("QUJDRA").is_err());
    }
}
