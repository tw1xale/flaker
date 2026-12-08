// Visual coordinates, selection counts and scroll offsets clamp to their representable bounds.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::Style,
    widgets::{Clear, Paragraph},
};
use std::path::PathBuf;
use tui_input::Input;
use tui_input::backend::crossterm::EventHandler;

use crate::actions::{detect_flake_context, git, nix};
use crate::config::{Config, load_config};
use crate::theme::{self, Theme};
use crate::ui::{
    confirm::{ConfirmParams, render_confirm},
    header::{centered_rect, render_header},
    input_modal::render_input_modal,
    menu::{MenuParams, render_menu},
    pager::render_pager,
    result::render_result,
    selective::render_selective,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubMenuKind {
    Updates,
    SelectiveUpdate,
    Maintenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectiveMode {
    Include,
    Exclude,
}

#[derive(Debug, Clone)]
pub struct SelectiveUpdateState {
    pub mode: SelectiveMode,
    pub inputs: Vec<crate::actions::nix::FlakeInput>,
    pub selected: Vec<bool>,
    pub cursor: usize,
    pub return_screen: Box<Screen>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputFlow {
    Rebuild,
    Lockfile,
    FullCycle,
    SelectiveFullCycle(Vec<String>),
}

#[derive(Debug, Clone)]
pub enum PendingAction {
    CleanStore,
    SelectiveUpdateLockfile(Vec<String>),
    SelectiveFullCycle(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct ConfirmState {
    pub title: String,
    pub lines: Vec<String>,
    pub affirmative_label: String,
    pub negative_label: String,
    pub selected_button: usize, // 0: aff, 1: neg
    pub is_danger: bool,
    pub on_confirm: PendingAction,
    pub on_secondary: Option<PendingAction>,
    pub return_screen: Box<Screen>,
    pub on_cancel_screen: Option<Box<Screen>>,
}

#[derive(Debug, Clone)]
pub struct InputModalState {
    pub action_name: String,
    pub default_text: String,
    pub input: Input,
    pub flow: InputFlow,
    pub return_screen: Box<Screen>,
}

#[derive(Debug, Clone)]
pub struct PagerState {
    pub title: String,
    pub lines: Vec<String>,
    pub scroll_offset: usize,
    pub return_screen: Box<Screen>,
}

#[derive(Debug, Clone)]
pub struct ClosureDiffState {
    pub items: Vec<crate::actions::nix::ClosureDiffItem>,
    pub filtered_indices: Vec<usize>,
    pub search_input: Input,
    pub scroll_offset: usize,
    pub is_identical_closure: bool,
    pub on_confirm_task: Option<Box<ExternalTask>>,
    pub return_screen: Box<Screen>,
    pub title_suffix: String,
}

#[derive(Debug, Clone)]
pub struct ResultState {
    pub is_success: bool,
    pub title: String,
    pub message: String,
    pub return_screen: Box<Screen>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenTag {
    TopMenu,
    SubMenu(SubMenuKind),
    Confirm,
    InputModal,
    Pager,
    Result,
    SelectiveUpdate,
    ClosureDiff,
}

#[derive(Debug, Clone)]
pub enum Screen {
    TopMenu,
    SubMenu(SubMenuKind),
    Confirm(ConfirmState),
    InputModal(InputModalState),
    Pager(PagerState),
    Result(ResultState),
    SelectiveUpdate(SelectiveUpdateState),
    ClosureDiff(ClosureDiffState),
}

impl Screen {
    pub fn tag(&self) -> ScreenTag {
        match self {
            Screen::TopMenu => ScreenTag::TopMenu,
            Screen::SubMenu(kind) => ScreenTag::SubMenu(*kind),
            Screen::Confirm(_) => ScreenTag::Confirm,
            Screen::InputModal(_) => ScreenTag::InputModal,
            Screen::Pager(_) => ScreenTag::Pager,
            Screen::Result(_) => ScreenTag::Result,
            Screen::SelectiveUpdate(_) => ScreenTag::SelectiveUpdate,
            Screen::ClosureDiff(_) => ScreenTag::ClosureDiff,
        }
    }
}

/// Request to run a command outside the raw alternate screen.
#[derive(Debug, Clone)]
pub enum ExternalTask {
    None,
    RebuildSwitchOnly,
    RebuildCommitAndSwitch(String),
    UpdateFlakeOnly,
    UpdateFlakeAndPush(String),
    FullCycleCommitAndSwitch(String),
    FullCycleSwitchOnly,
    SelectiveUpdateFlakeOnly(Vec<String>),
    SelectiveFullCycleCommitAndSwitch(Vec<String>, String),
    SelectiveFullCycleSwitchOnly(Vec<String>),
    TestBuild,
    CleanStore,
    /// History, diffs and rollbacks are delegated to an external Git client.
    OpenGitClient,
}

impl ExternalTask {
    pub fn return_screen(&self) -> Screen {
        match self {
            Self::SelectiveUpdateFlakeOnly(_)
            | Self::SelectiveFullCycleSwitchOnly(_)
            | Self::SelectiveFullCycleCommitAndSwitch(_, _) => {
                Screen::SubMenu(SubMenuKind::SelectiveUpdate)
            }
            Self::CleanStore => Screen::SubMenu(SubMenuKind::Maintenance),
            Self::OpenGitClient => Screen::TopMenu,
            _ => Screen::SubMenu(SubMenuKind::Updates),
        }
    }
}

pub struct App {
    pub should_quit: bool,
    pub screen: Screen,
    pub top_menu_index: usize,
    pub submenu_index: usize,
    pub host: String,
    pub user: String,
    pub generation: String,
    pub flake_dir: PathBuf,
    pub flake_target: String,
    pub is_git: bool,
    pub needs_sudo: bool,
    pub config: Config,
    pub theme: Theme,
    pub pending_external_task: ExternalTask,
}

impl App {
    pub fn new() -> anyhow::Result<Self> {
        let host = whoami::fallible::hostname().unwrap_or_else(|_| "nixos".to_string());
        let user = whoami::fallible::username().unwrap_or_else(|_| "user".to_string());
        let generation = nix::get_system_generation();
        let config = load_config();
        let theme = Theme::from_config(&config);
        let ctx = detect_flake_context(&config)?;
        if !crate::actions::is_remote_target(&ctx.flake_target)
            && !ctx.flake_dir.join("flake.nix").is_file()
        {
            anyhow::bail!(
                "No flake.nix in {}. Set FLAKER_DIR or FLAKER_TARGET to select a configuration.",
                ctx.flake_dir.display()
            );
        }

        Ok(Self {
            should_quit: false,
            screen: Screen::TopMenu,
            top_menu_index: 0,
            submenu_index: 0,
            host,
            user,
            generation,
            flake_dir: ctx.flake_dir,
            flake_target: ctx.flake_target,
            is_git: ctx.is_git,
            needs_sudo: ctx.needs_sudo,
            config,
            theme,
            pending_external_task: ExternalTask::None,
        })
    }

    pub fn refresh_metadata(&mut self) {
        self.generation = nix::get_system_generation();
        // Keep the selected target stable even after restoring flake.nix from history.
        if !crate::actions::is_remote_target(&self.flake_target) {
            self.is_git = crate::actions::is_git_repo(&self.flake_dir);
            self.needs_sudo = crate::actions::check_needs_sudo(&self.flake_dir);
        }
    }

    pub fn render(&self, frame: &mut Frame) {
        let area = frame.area();
        frame.render_widget(Clear, area);

        match &self.screen {
            Screen::TopMenu => {
                let [header_area, _, menu_area, _, hint_area] = Layout::vertical([
                    Constraint::Length(7), // Header box
                    Constraint::Length(1), // Spacer
                    Constraint::Length(6), // Menu items box (4 items + 2 borders)
                    Constraint::Length(1), // Spacer
                    Constraint::Length(1), // Centered navigation hint below
                ])
                .areas(centered_rect(64, 16, area));

                render_header(
                    frame,
                    header_area,
                    &self.host,
                    &self.user,
                    &self.generation,
                    &self.flake_target,
                    &self.theme,
                );

                let item0 = format!("{}  Updates", theme::ICON_REBUILD);
                let item1 = format!("{}  Maintenance", theme::ICON_CLEANUP);
                let item2 = if self.is_git {
                    format!(
                        "{}  Git ({})",
                        theme::ICON_GIT,
                        self.config.general.git_client_name()
                    )
                } else {
                    format!("{}  Git (No Git)", theme::ICON_GIT)
                };
                let item3 = format!("{}  Exit", theme::ICON_EXIT);
                let items = [
                    item0.as_str(),
                    item1.as_str(),
                    item2.as_str(),
                    item3.as_str(),
                ];

                let menu_params = MenuParams {
                    header_title: "Select an action",
                    items: &items,
                    selected_index: self.top_menu_index,
                    show_numbers: self.config.keybindings.enable_quick_digits,
                    back_item_key: &self.config.keybindings.back_item_key,
                };
                render_menu(frame, menu_area, &menu_params, &self.theme);

                let hint = self.config.keybindings.menu_hint(items.len());
                let hint_area = Rect {
                    x: area.x,
                    y: hint_area.y,
                    width: area.width,
                    height: hint_area.height,
                };
                let hint_p = Paragraph::new(hint)
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(self.theme.faint_hint));
                frame.render_widget(hint_p, hint_area);
            }

            Screen::SubMenu(kind) => {
                let (title, items) = match kind {
                    SubMenuKind::Updates => (
                        "Updates",
                        vec![
                            format!("{}  Rebuild System (Rebuild & Switch)", theme::ICON_REBUILD),
                            format!("{}  Update Lockfile (Flake Update)", theme::ICON_PACKAGE),
                            format!("{}  Full Cycle (Update + Switch)", theme::ICON_FULL_CYCLE),
                            format!(
                                "{}  Selective Update (Pick / Exclude Inputs)",
                                theme::ICON_PATCH
                            ),
                            format!("{}  Test Build (Dry Run / Build)", theme::ICON_TEST_BUILD),
                            format!("{}  Back", theme::ICON_BACK),
                        ],
                    ),
                    SubMenuKind::SelectiveUpdate => (
                        "Selective Flake Update",
                        vec![
                            format!("{}  Update Selected Inputs (Include)", theme::ICON_PACKAGE),
                            format!("{}  Update All Except... (Exclude)", theme::ICON_CLEANUP),
                            format!("{}  Back", theme::ICON_BACK),
                        ],
                    ),
                    SubMenuKind::Maintenance => (
                        "Maintenance",
                        vec![
                            format!("{}  Clean Garbage & Optimize Store", theme::ICON_CLEANUP),
                            format!("{}  System Generations History", theme::ICON_HISTORY),
                            format!("{}  Back", theme::ICON_BACK),
                        ],
                    ),
                };

                let item_refs: Vec<&str> = items.iter().map(String::as_str).collect();
                let menu_box_height = u16::try_from(items.len())
                    .unwrap_or(u16::MAX)
                    .saturating_add(2);
                let total_height = menu_box_height.saturating_add(2);
                let centered = centered_rect(64, total_height, area);

                let [menu_area, _, hint_area] = Layout::vertical([
                    Constraint::Length(menu_box_height), // Menu box with solid rounded borders
                    Constraint::Length(1),               // Spacer
                    Constraint::Length(1),               // Centered navigation hint below
                ])
                .areas(centered);

                let menu_params = MenuParams {
                    header_title: title,
                    items: &item_refs,
                    selected_index: self.submenu_index,
                    show_numbers: self.config.keybindings.enable_quick_digits,
                    back_item_key: &self.config.keybindings.back_item_key,
                };
                render_menu(frame, menu_area, &menu_params, &self.theme);

                let hint = self.config.keybindings.menu_hint(items.len());
                let hint_area = Rect {
                    x: area.x,
                    y: hint_area.y,
                    width: area.width,
                    height: hint_area.height,
                };
                let hint_p = Paragraph::new(hint)
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(self.theme.faint_hint));
                frame.render_widget(hint_p, hint_area);
            }

            Screen::Confirm(state) => {
                let lines_ref: Vec<&str> = state.lines.iter().map(String::as_str).collect();
                let hint = self.config.keybindings.confirm_hint();
                let params = ConfirmParams {
                    title: &state.title,
                    lines: &lines_ref,
                    affirmative_label: &state.affirmative_label,
                    negative_label: &state.negative_label,
                    selected_button: state.selected_button,
                    is_danger: state.is_danger,
                    hint: &hint,
                };
                render_confirm(frame, area, &params, &self.theme);
            }

            Screen::InputModal(state) => {
                let hint = self.config.keybindings.input_modal_hint();
                render_input_modal(
                    frame,
                    area,
                    &state.action_name,
                    &state.input,
                    &state.default_text,
                    &hint,
                    &self.theme,
                );
            }

            Screen::Pager(state) => {
                let hint = self
                    .config
                    .keybindings
                    .pager_hint(state.scroll_offset.saturating_add(1), state.lines.len());
                render_pager(
                    frame,
                    area,
                    &state.title,
                    &state.lines,
                    state.scroll_offset,
                    &hint,
                    &self.theme,
                );
            }

            Screen::Result(state) => {
                let hint = self.config.keybindings.result_hint();
                render_result(
                    frame,
                    area,
                    state.is_success,
                    &state.title,
                    &state.message,
                    &hint,
                    &self.theme,
                );
            }

            Screen::SelectiveUpdate(state) => {
                render_selective(frame, area, state, &self.theme);
            }

            Screen::ClosureDiff(state) => {
                crate::ui::closure_diff::render_closure_diff(frame, area, state, &self.theme);
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        match self.screen.tag() {
            ScreenTag::TopMenu => self.handle_top_menu_key(key),
            ScreenTag::SubMenu(kind) => self.handle_sub_menu_key(kind, key),
            ScreenTag::Confirm => self.handle_confirm_key(key),
            ScreenTag::InputModal => self.handle_input_modal_key(key),
            ScreenTag::Pager => self.handle_pager_key(key),
            ScreenTag::Result => self.handle_result_key(key),
            ScreenTag::SelectiveUpdate => self.handle_selective_update_key(key),
            ScreenTag::ClosureDiff => self.handle_closure_diff_key(key),
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollUp => match self.screen.tag() {
                ScreenTag::Pager => {
                    if let Screen::Pager(ref mut state) = self.screen {
                        state.scroll_offset = state.scroll_offset.saturating_sub(1);
                    }
                }
                ScreenTag::SelectiveUpdate => {
                    if let Screen::SelectiveUpdate(ref mut state) = self.screen {
                        state.cursor = state.cursor.saturating_sub(1);
                    }
                }
                ScreenTag::ClosureDiff => {
                    if let Screen::ClosureDiff(ref mut state) = self.screen {
                        state.scroll_offset = state.scroll_offset.saturating_sub(1);
                    }
                }
                ScreenTag::TopMenu if self.top_menu_index > 0 => {
                    self.top_menu_index = self.top_menu_index.saturating_sub(1);
                }
                ScreenTag::SubMenu(_) if self.submenu_index > 0 => {
                    self.submenu_index = self.submenu_index.saturating_sub(1);
                }
                _ => {}
            },
            MouseEventKind::ScrollDown => match self.screen.tag() {
                ScreenTag::Pager => {
                    if let Screen::Pager(ref mut state) = self.screen {
                        let total = state.lines.len();
                        state.scroll_offset =
                            (state.scroll_offset.saturating_add(1)).min(total.saturating_sub(1));
                    }
                }
                ScreenTag::SelectiveUpdate => {
                    if let Screen::SelectiveUpdate(ref mut state) = self.screen
                        && state.cursor.saturating_add(1) < state.inputs.len()
                    {
                        state.cursor = state.cursor.saturating_add(1);
                    }
                }
                ScreenTag::ClosureDiff => {
                    if let Screen::ClosureDiff(ref mut state) = self.screen {
                        let max_scroll = state.filtered_indices.len().saturating_sub(1);
                        if state.scroll_offset < max_scroll {
                            state.scroll_offset = state.scroll_offset.saturating_add(1);
                        }
                    }
                }
                ScreenTag::TopMenu if self.top_menu_index.saturating_add(1) < 4 => {
                    self.top_menu_index = self.top_menu_index.saturating_add(1);
                }
                ScreenTag::SubMenu(kind)
                    if self.submenu_index.saturating_add(1) < self.submenu_item_count(kind) =>
                {
                    self.submenu_index = self.submenu_index.saturating_add(1);
                }
                _ => {}
            },
            _ => {}
        }
    }

    pub const fn submenu_item_count(&self, kind: SubMenuKind) -> usize {
        match kind {
            SubMenuKind::Updates => 6,
            SubMenuKind::SelectiveUpdate => 3,
            SubMenuKind::Maintenance => 3,
        }
    }

    fn handle_top_menu_key(&mut self, key: KeyEvent) {
        // Direct key shortcut for the Back / Exit item (e.g. 'q')
        if self.config.keybindings.is_back_item_key(&key) {
            self.should_quit = true;
            return;
        }

        // Quick digit selection for actions (items 0, 1, 2)
        if let Some(digit_idx) = self.config.keybindings.get_digit_index(&key)
            && digit_idx < 3
        {
            self.top_menu_index = digit_idx;
            self.trigger_top_menu_item(digit_idx);
            return;
        }

        if self.config.keybindings.is_up(&key) {
            if self.top_menu_index > 0 {
                self.top_menu_index = self.top_menu_index.saturating_sub(1);
            } else {
                self.top_menu_index = 3;
            }
        } else if self.config.keybindings.is_down(&key) {
            if self.top_menu_index < 3 {
                self.top_menu_index = self.top_menu_index.saturating_add(1);
            } else {
                self.top_menu_index = 0;
            }
        } else if self.config.keybindings.is_select(&key) {
            self.trigger_top_menu_item(self.top_menu_index);
        } else if self.config.keybindings.is_back(&key) || self.config.keybindings.is_quit(&key) {
            self.should_quit = true;
        }
    }

    fn trigger_top_menu_item(&mut self, index: usize) {
        match index {
            0 => {
                self.submenu_index = 0;
                self.screen = Screen::SubMenu(SubMenuKind::Updates);
            }
            1 => {
                self.submenu_index = 0;
                self.screen = Screen::SubMenu(SubMenuKind::Maintenance);
            }
            2 => {
                if !self.is_git {
                    self.screen = Screen::Result(ResultState {
                        is_success: false,
                        title: "GIT NOT DETECTED".to_string(),
                        message: format!(
                            "No Git repository found in {}.\nGit history and rollback operations are unavailable.",
                            self.flake_dir.display()
                        ),
                        return_screen: Box::new(Screen::TopMenu),
                    });
                } else {
                    self.pending_external_task = ExternalTask::OpenGitClient;
                }
            }
            _ => {
                self.should_quit = true;
            }
        }
    }

    fn handle_sub_menu_key(&mut self, kind: SubMenuKind, key: KeyEvent) {
        let count: usize = self.submenu_item_count(kind);

        // Direct key shortcut for the Back item (e.g. 'q')
        if self.config.keybindings.is_back_item_key(&key) {
            if kind == SubMenuKind::SelectiveUpdate {
                self.submenu_index = 3;
                self.screen = Screen::SubMenu(SubMenuKind::Updates);
            } else {
                self.screen = Screen::TopMenu;
            }
            return;
        }

        // Quick digit selection for actions (excluding the last Back item)
        let action_count = count.saturating_sub(1);
        if let Some(digit_idx) = self.config.keybindings.get_digit_index(&key)
            && digit_idx < action_count
        {
            self.submenu_index = digit_idx;
            self.trigger_sub_menu_item(kind, digit_idx);
            return;
        }

        if self.config.keybindings.is_up(&key) {
            if self.submenu_index > 0 {
                self.submenu_index = self.submenu_index.saturating_sub(1);
            } else {
                self.submenu_index = count.saturating_sub(1);
            }
        } else if self.config.keybindings.is_down(&key) {
            if self.submenu_index.saturating_add(1) < count {
                self.submenu_index = self.submenu_index.saturating_add(1);
            } else {
                self.submenu_index = 0;
            }
        } else if self.config.keybindings.is_back(&key) {
            if kind == SubMenuKind::SelectiveUpdate {
                self.submenu_index = 3;
                self.screen = Screen::SubMenu(SubMenuKind::Updates);
            } else {
                self.screen = Screen::TopMenu;
            }
        } else if self.config.keybindings.is_quit(&key) {
            self.should_quit = true;
        } else if self.config.keybindings.is_select(&key) {
            self.trigger_sub_menu_item(kind, self.submenu_index);
        }
    }

    fn trigger_sub_menu_item(&mut self, kind: SubMenuKind, index: usize) {
        match kind {
            SubMenuKind::Updates => match index {
                0 => self.start_rebuild_system(),
                1 => self.start_update_lockfile(),
                2 => self.start_full_cycle(),
                3 => {
                    self.submenu_index = 0;
                    self.screen = Screen::SubMenu(SubMenuKind::SelectiveUpdate);
                }
                4 => self.start_test_build(),
                _ => self.screen = Screen::TopMenu,
            },
            SubMenuKind::SelectiveUpdate => match index {
                0 => self.start_selective_update(SelectiveMode::Include),
                1 => self.start_selective_update(SelectiveMode::Exclude),
                _ => {
                    self.submenu_index = 3;
                    self.screen = Screen::SubMenu(SubMenuKind::Updates);
                }
            },
            SubMenuKind::Maintenance => match index {
                0 => self.start_clean_store(),
                1 => self.start_generations_history(),
                _ => self.screen = Screen::TopMenu,
            },
        }
    }

    fn start_rebuild_system(&mut self) {
        if self.is_git {
            let has_changes = match git::has_uncommitted_changes(&self.flake_dir) {
                Ok(changes) => changes,
                Err(error) => {
                    self.screen = Screen::Result(ResultState {
                        is_success: false,
                        title: "GIT STATUS FAILED".to_string(),
                        message: format!("{error:#}"),
                        return_screen: Box::new(Screen::SubMenu(SubMenuKind::Updates)),
                    });
                    return;
                }
            };

            if has_changes {
                let default_text = self.config.commit_templates.rebuild.clone();
                self.screen = Screen::InputModal(InputModalState {
                    action_name: "Rebuilding configuration".to_string(),
                    default_text,
                    input: Input::default(),
                    flow: InputFlow::Rebuild,
                    return_screen: Box::new(Screen::SubMenu(SubMenuKind::Updates)),
                });
            } else {
                self.pending_external_task = ExternalTask::RebuildSwitchOnly;
            }
        } else {
            self.pending_external_task = ExternalTask::RebuildSwitchOnly;
        }
    }

    fn start_update_lockfile(&mut self) {
        if self.is_git {
            let default_text = self.config.commit_templates.flake_update.clone();
            self.screen = Screen::InputModal(InputModalState {
                action_name: "Updating flake lockfile".to_string(),
                default_text,
                input: Input::default(),
                flow: InputFlow::Lockfile,
                return_screen: Box::new(Screen::SubMenu(SubMenuKind::Updates)),
            });
        } else {
            self.pending_external_task = ExternalTask::UpdateFlakeOnly;
        }
    }

    fn start_full_cycle(&mut self) {
        if self.is_git {
            let default_text = self.config.commit_templates.full_cycle.clone();
            self.screen = Screen::InputModal(InputModalState {
                action_name: "Full update cycle".to_string(),
                default_text,
                input: Input::default(),
                flow: InputFlow::FullCycle,
                return_screen: Box::new(Screen::SubMenu(SubMenuKind::Updates)),
            });
        } else {
            self.pending_external_task = ExternalTask::FullCycleSwitchOnly;
        }
    }

    fn start_test_build(&mut self) {
        self.pending_external_task = ExternalTask::TestBuild;
    }

    fn handle_closure_diff_key(&mut self, key: KeyEvent) {
        let Screen::ClosureDiff(ref mut state) = self.screen else {
            return;
        };

        if self.config.keybindings.is_clear_input(&key)
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && (key.code == KeyCode::Char('c') || key.code == KeyCode::Char('u')))
        {
            if !state.search_input.value().is_empty() {
                state.search_input = Input::default();
                state.filtered_indices = (0..state.items.len()).collect();
                state.scroll_offset = 0;
            } else {
                self.screen = *state.return_screen.clone();
            }
            return;
        }

        if key.code == KeyCode::Esc {
            if !state.search_input.value().is_empty() {
                state.search_input = Input::default();
                state.filtered_indices = (0..state.items.len()).collect();
                state.scroll_offset = 0;
                return;
            }
            self.screen = *state.return_screen.clone();
            return;
        }

        if key.code == KeyCode::Enter {
            if let Some(task) = state.on_confirm_task.take() {
                self.pending_external_task = *task;
            } else {
                self.screen = *state.return_screen.clone();
            }
            return;
        }

        let is_up = key.code == KeyCode::Up
            || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('p'));
        if is_up {
            state.scroll_offset = state.scroll_offset.saturating_sub(1);
            return;
        }

        let is_down = key.code == KeyCode::Down
            || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('n'));
        if is_down {
            let max_scroll = state.filtered_indices.len().saturating_sub(1);
            if state.scroll_offset < max_scroll {
                state.scroll_offset = state.scroll_offset.saturating_add(1);
            }
            return;
        }

        if key.code == KeyCode::PageUp {
            state.scroll_offset = state.scroll_offset.saturating_sub(10);
            return;
        }

        if key.code == KeyCode::PageDown {
            let max_scroll = state.filtered_indices.len().saturating_sub(1);
            state.scroll_offset = (state.scroll_offset.saturating_add(10)).min(max_scroll);
            return;
        }

        if key.code == KeyCode::Home {
            state.scroll_offset = 0;
            return;
        }

        if key.code == KeyCode::End {
            state.scroll_offset = state.filtered_indices.len().saturating_sub(1);
            return;
        }

        let prev_val = state.search_input.value().to_string();
        let req =
            tui_input::backend::crossterm::to_input_request(&crossterm::event::Event::Key(key));
        if let Some(req) = req
            && state.search_input.handle(req).is_some()
            && state.search_input.value() != prev_val
        {
            let query = state.search_input.value().to_lowercase();
            state.filtered_indices = state
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.package.to_lowercase().contains(&query)
                        || item.raw.to_lowercase().contains(&query)
                })
                .map(|(idx, _)| idx)
                .collect();
            state.scroll_offset = 0;
        }
    }

    fn start_clean_store(&mut self) {
        self.screen = Screen::Confirm(ConfirmState {
            title: format!(
                "{}  GARBAGE COLLECTION & STORE OPTIMIZATION",
                theme::ICON_CLEANUP
            ),
            lines: vec![
                match self.config.general.gc_retention() {
                    Some(age) => format!("System generations older than {age} will be deleted,"),
                    None => {
                        "All old system generations except current will be deleted,".to_string()
                    }
                },
                "and duplicate files in /nix/store will be hardlinked.".to_string(),
            ],
            affirmative_label: "Start Cleanup".to_string(),
            negative_label: "Cancel".to_string(),
            selected_button: 1,
            is_danger: true,
            on_confirm: PendingAction::CleanStore,
            on_secondary: None,
            return_screen: Box::new(Screen::SubMenu(SubMenuKind::Maintenance)),
            on_cancel_screen: None,
        });
    }

    fn start_generations_history(&mut self) {
        match nix::nixos_list_generations(&self.flake_dir) {
            Ok(output) => {
                let lines: Vec<String> = output.lines().map(String::from).collect();
                self.screen = Screen::Pager(PagerState {
                    title: format!("{}  NIXOS GENERATION HISTORY", theme::ICON_HISTORY),
                    lines,
                    scroll_offset: 0,
                    return_screen: Box::new(Screen::SubMenu(SubMenuKind::Maintenance)),
                });
            }
            Err(err) => {
                self.screen = Screen::Result(ResultState {
                    is_success: false,
                    title: "FAILED TO RETRIEVE GENERATIONS".to_string(),
                    message: err.to_string(),
                    return_screen: Box::new(Screen::SubMenu(SubMenuKind::Maintenance)),
                });
            }
        }
    }

    fn handle_confirm_key(&mut self, key: KeyEvent) {
        let chosen_action = if let Screen::Confirm(ref mut state) = self.screen {
            if key.code == KeyCode::Left
                || key.code == KeyCode::Right
                || key.code == KeyCode::Tab
                || key.code == KeyCode::Char('h')
                || key.code == KeyCode::Char('l')
            {
                state.selected_button = usize::from(state.selected_button == 0);
                return;
            } else if self.config.keybindings.is_back(&key) {
                if let Some(cancel_screen) = state.on_cancel_screen.take() {
                    self.screen = *cancel_screen;
                } else {
                    self.screen = *state.return_screen.clone();
                }
                return;
            } else if self.config.keybindings.is_select(&key) {
                if state.selected_button == 1 {
                    if let Some(sec) = state.on_secondary.take() {
                        sec
                    } else if let Some(cancel_screen) = state.on_cancel_screen.take() {
                        self.screen = *cancel_screen;
                        return;
                    } else {
                        self.screen = *state.return_screen.clone();
                        return;
                    }
                } else {
                    state.on_confirm.clone()
                }
            } else {
                return;
            }
        } else {
            return;
        };

        match chosen_action {
            PendingAction::CleanStore => {
                self.pending_external_task = ExternalTask::CleanStore;
            }
            PendingAction::SelectiveUpdateLockfile(inputs) => {
                self.pending_external_task = ExternalTask::SelectiveUpdateFlakeOnly(inputs);
            }
            PendingAction::SelectiveFullCycle(inputs) => {
                if self.is_git {
                    let default_text = format!("chore(flake): update {}", inputs.join(", "));
                    self.screen = Screen::InputModal(InputModalState {
                        action_name: "Selective full update cycle".to_string(),
                        default_text,
                        input: Input::default(),
                        flow: InputFlow::SelectiveFullCycle(inputs),
                        return_screen: Box::new(Screen::SubMenu(SubMenuKind::SelectiveUpdate)),
                    });
                } else {
                    self.pending_external_task = ExternalTask::SelectiveFullCycleSwitchOnly(inputs);
                }
            }
        }
    }

    fn handle_input_modal_key(&mut self, key: KeyEvent) {
        if let Screen::InputModal(ref mut state) = self.screen {
            if self.config.keybindings.is_clear_input(&key) {
                state.input.reset();
                return;
            }

            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                let ret = *state.return_screen.clone();
                self.screen = ret;
                return;
            }

            if self.config.keybindings.is_back(&key) {
                let ret = *state.return_screen.clone();
                self.screen = ret;
            } else if self.config.keybindings.is_select(&key) {
                let msg = if state.input.value().trim().is_empty() {
                    state.default_text.clone()
                } else {
                    state.input.value().trim().to_string()
                };
                let flow = state.flow.clone();
                self.submit_input(flow, msg);
            } else {
                state.input.handle_event(&Event::Key(key));
            }
        }
    }

    fn submit_input(&mut self, flow: InputFlow, msg: String) {
        match flow {
            InputFlow::Rebuild => {
                self.pending_external_task = ExternalTask::RebuildCommitAndSwitch(msg);
            }
            InputFlow::Lockfile => {
                self.pending_external_task = ExternalTask::UpdateFlakeAndPush(msg);
            }
            InputFlow::FullCycle => {
                self.pending_external_task = ExternalTask::FullCycleCommitAndSwitch(msg);
            }
            InputFlow::SelectiveFullCycle(inputs) => {
                self.pending_external_task =
                    ExternalTask::SelectiveFullCycleCommitAndSwitch(inputs, msg);
            }
        }
    }

    pub fn start_selective_update(&mut self, mode: SelectiveMode) {
        match nix::get_flake_inputs(&self.flake_dir) {
            Ok(inputs) if !inputs.is_empty() => {
                let len = inputs.len();
                self.screen = Screen::SelectiveUpdate(SelectiveUpdateState {
                    mode,
                    inputs,
                    selected: vec![false; len],
                    cursor: 0,
                    return_screen: Box::new(Screen::SubMenu(SubMenuKind::SelectiveUpdate)),
                });
            }
            Ok(_) | Err(_) => {
                self.screen = Screen::Result(ResultState {
                    is_success: false,
                    title: "NO FLAKE INPUTS FOUND".to_string(),
                    message: format!(
                        "Could not locate inputs in flake.lock or flake.nix within {}.",
                        self.flake_dir.display()
                    ),
                    return_screen: Box::new(Screen::SubMenu(SubMenuKind::SelectiveUpdate)),
                });
            }
        }
    }

    fn handle_selective_update_key(&mut self, key: KeyEvent) {
        let (mode, _inputs_len, _cursor, selected_inputs, cancel_screen) =
            if let Screen::SelectiveUpdate(ref mut state) = self.screen {
                if self.config.keybindings.is_back(&key) || self.config.keybindings.is_quit(&key) {
                    self.screen = *state.return_screen.clone();
                    return;
                }

                if state.inputs.is_empty() {
                    return;
                }

                if self.config.keybindings.is_up(&key) {
                    if state.cursor > 0 {
                        state.cursor = state.cursor.saturating_sub(1);
                    } else {
                        state.cursor = state.inputs.len().saturating_sub(1);
                    }
                    return;
                } else if self.config.keybindings.is_down(&key) {
                    if state.cursor.saturating_add(1) < state.inputs.len() {
                        state.cursor = state.cursor.saturating_add(1);
                    } else {
                        state.cursor = 0;
                    }
                    return;
                } else if key.code == KeyCode::Char(' ') {
                    if let Some(val) = state.selected.get_mut(state.cursor) {
                        *val = !*val;
                    }
                    if state.cursor.saturating_add(1) < state.inputs.len() {
                        state.cursor = state.cursor.saturating_add(1);
                    }
                    return;
                } else if key.code == KeyCode::Char('a') {
                    state.selected.fill(true);
                    return;
                } else if key.code == KeyCode::Char('n') {
                    state.selected.fill(false);
                    return;
                } else if key.code == KeyCode::Char('i') {
                    for s in &mut state.selected {
                        *s = !*s;
                    }
                    return;
                } else if self.config.keybindings.is_select(&key) {
                    let target: Vec<String> = match state.mode {
                        SelectiveMode::Include => state
                            .inputs
                            .iter()
                            .enumerate()
                            .filter(|(idx, _)| state.selected.get(*idx).copied().unwrap_or(false))
                            .map(|(_, inp)| inp.name.clone())
                            .collect(),
                        SelectiveMode::Exclude => state
                            .inputs
                            .iter()
                            .enumerate()
                            .filter(|(idx, _)| !state.selected.get(*idx).copied().unwrap_or(false))
                            .map(|(_, inp)| inp.name.clone())
                            .collect(),
                    };

                    (
                        state.mode,
                        state.inputs.len(),
                        state.cursor,
                        target,
                        Box::new(Screen::SelectiveUpdate(state.clone())),
                    )
                } else {
                    return;
                }
            } else {
                return;
            };

        if selected_inputs.is_empty() {
            let msg = match mode {
                SelectiveMode::Include => {
                    "No inputs were selected. Press Space to select at least one input to update."
                }
                SelectiveMode::Exclude => {
                    "All inputs were excluded. Uncheck at least one input to update."
                }
            };
            self.screen = Screen::Result(ResultState {
                is_success: false,
                title: "EMPTY SELECTION".to_string(),
                message: msg.to_string(),
                return_screen: cancel_screen,
            });
            return;
        }

        let count = selected_inputs.len();
        let title = format!("{}  UPDATE {} INPUT(S)", theme::ICON_PACKAGE, count);
        let list_preview = if count <= 4 {
            selected_inputs.join(", ")
        } else {
            format!(
                "{}, and {} more",
                selected_inputs
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
                count.saturating_sub(3)
            )
        };

        let mode_desc = match mode {
            SelectiveMode::Include => format!("Target inputs: {list_preview}"),
            SelectiveMode::Exclude => {
                format!("Target inputs (excluding unchecked): {list_preview}")
            }
        };

        self.screen = Screen::Confirm(ConfirmState {
            title,
            lines: vec![mode_desc, "Choose how to proceed:".to_string()],
            affirmative_label: "Lockfile Only".to_string(),
            negative_label: "Full Cycle (Update & Switch)".to_string(),
            selected_button: 0,
            is_danger: false,
            on_confirm: PendingAction::SelectiveUpdateLockfile(selected_inputs.clone()),
            on_secondary: Some(PendingAction::SelectiveFullCycle(selected_inputs)),
            return_screen: Box::new(Screen::SubMenu(SubMenuKind::SelectiveUpdate)),
            on_cancel_screen: Some(cancel_screen),
        });
    }

    fn handle_pager_key(&mut self, key: KeyEvent) {
        if let Screen::Pager(ref mut state) = self.screen {
            let total = state.lines.len();
            if self.config.keybindings.is_up(&key) {
                if state.scroll_offset > 0 {
                    state.scroll_offset = state.scroll_offset.saturating_sub(1);
                }
            } else if self.config.keybindings.is_down(&key) {
                if state.scroll_offset.saturating_add(1) < total {
                    state.scroll_offset = state.scroll_offset.saturating_add(1);
                }
            } else if self.config.keybindings.is_page_up(&key) {
                state.scroll_offset = state.scroll_offset.saturating_sub(10);
            } else if self.config.keybindings.is_page_down(&key) {
                state.scroll_offset =
                    (state.scroll_offset.saturating_add(10)).min(total.saturating_sub(1));
            } else if self.config.keybindings.is_home(&key) {
                state.scroll_offset = 0;
            } else if self.config.keybindings.is_end(&key) {
                // Scroll to show the last lines; exact visible_height is
                // computed at render time, so use a reasonable estimate.
                state.scroll_offset = total.saturating_sub(1);
            } else if self.config.keybindings.is_back(&key)
                || self.config.keybindings.is_quit(&key)
                || self.config.keybindings.is_select(&key)
            {
                let ret = *state.return_screen.clone();
                self.screen = ret;
            }
        }
    }

    fn handle_result_key(&mut self, key: KeyEvent) {
        let return_screen = if let Screen::Result(ref state) = self.screen {
            if self.config.keybindings.is_select(&key)
                || self.config.keybindings.is_back(&key)
                || self.config.keybindings.is_quit(&key)
                || key.code == KeyCode::Char(' ')
            {
                Some(*state.return_screen.clone())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(screen) = return_screen {
            self.refresh_metadata();
            self.screen = screen;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_initial_state() {
        let app = App::new().unwrap();
        assert_eq!(app.top_menu_index, 0);
        assert_eq!(app.submenu_index, 0);
        assert!(!app.should_quit);
        assert!(matches!(app.screen, Screen::TopMenu));
    }

    #[test]
    fn test_input_modal_esc_cancels() {
        let mut app = App::new().unwrap();
        app.screen = Screen::InputModal(InputModalState {
            action_name: "Test action".to_string(),
            default_text: "default msg".to_string(),
            input: Input::default(),
            flow: InputFlow::Rebuild,
            return_screen: Box::new(Screen::TopMenu),
        });

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::TopMenu));
        assert!(matches!(app.pending_external_task, ExternalTask::None));
    }

    #[test]
    fn test_app_keybindings_custom() {
        let mut app = App::new().unwrap();
        app.config.keybindings.enable_quick_digits = false;
        app.config.keybindings.down = vec!["s".to_string()];
        app.config.keybindings.up = vec!["w".to_string()];

        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert_eq!(app.top_menu_index, 1);

        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert_eq!(app.top_menu_index, 0);
    }

    #[test]
    fn test_app_digit_quick_selection() {
        let mut app = App::new().unwrap();
        app.config.keybindings.enable_quick_digits = true;
        app.config.keybindings.back_item_key = "q".to_string();

        // Press '1' on top menu -> opens Updates submenu
        app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::SubMenu(SubMenuKind::Updates)));

        // Press 'q' on Updates submenu -> Back to top menu
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::TopMenu));

        // Press '2' on top menu -> opens Maintenance submenu
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        assert!(matches!(
            app.screen,
            Screen::SubMenu(SubMenuKind::Maintenance)
        ));

        // Press 'q' on Maintenance submenu -> Back to top menu
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::TopMenu));

        // Press 'q' on Top menu -> should_quit
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(app.should_quit);
    }

    #[test]
    fn test_selective_update_include_flow() {
        let mut app = App::new().unwrap();
        let inputs = vec![
            crate::actions::nix::FlakeInput {
                name: "nixpkgs".to_string(),
                details: "NixOS/nixpkgs@abcdef1".to_string(),
            },
            crate::actions::nix::FlakeInput {
                name: "home-manager".to_string(),
                details: "nix-community/home-manager@1234567".to_string(),
            },
            crate::actions::nix::FlakeInput {
                name: "hyprland".to_string(),
                details: "hyprwm/Hyprland".to_string(),
            },
        ];

        app.screen = Screen::SelectiveUpdate(SelectiveUpdateState {
            mode: SelectiveMode::Include,
            inputs,
            selected: vec![false, false, false],
            cursor: 0,
            return_screen: Box::new(Screen::TopMenu),
        });

        // Space toggles index 0 (nixpkgs) and advances cursor down to 1 (yazi-style)
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert!(state.selected[0]);
            assert!(!state.selected[1]);
            assert!(!state.selected[2]);
            assert_eq!(state.cursor, 1);
        }

        // Enter submits selection
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::Confirm(_)));
        if let Screen::Confirm(ref state) = app.screen {
            assert_eq!(state.selected_button, 0);
            assert!(matches!(
                state.on_confirm,
                PendingAction::SelectiveUpdateLockfile(ref inps) if inps == &vec!["nixpkgs".to_string()]
            ));
            assert!(matches!(
                state.on_secondary,
                Some(PendingAction::SelectiveFullCycle(ref inps)) if inps == &vec!["nixpkgs".to_string()]
            ));
        }

        // Select button 0 (Lockfile only)
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.pending_external_task,
            ExternalTask::SelectiveUpdateFlakeOnly(ref inps) if inps == &vec!["nixpkgs".to_string()]
        ));
    }

    #[test]
    fn test_selective_update_exclude_flow() {
        let mut app = App::new().unwrap();
        app.is_git = true;
        let inputs = vec![
            crate::actions::nix::FlakeInput {
                name: "nixpkgs".to_string(),
                details: "NixOS/nixpkgs@abcdef1".to_string(),
            },
            crate::actions::nix::FlakeInput {
                name: "home-manager".to_string(),
                details: "nix-community/home-manager@1234567".to_string(),
            },
        ];

        app.screen = Screen::SelectiveUpdate(SelectiveUpdateState {
            mode: SelectiveMode::Exclude,
            inputs,
            selected: vec![false, false],
            cursor: 0,
            return_screen: Box::new(Screen::TopMenu),
        });

        // In Exclude mode, check nixpkgs (means exclude nixpkgs)
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert!(state.selected[0]);
        }

        // Enter submits: target should be everything NOT selected (home-manager)
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::Confirm(_)));
        if let Screen::Confirm(ref state) = app.screen {
            assert!(matches!(
                state.on_confirm,
                PendingAction::SelectiveUpdateLockfile(ref inps) if inps == &vec!["home-manager".to_string()]
            ));
        }

        // Switch to button 1 (Full Cycle) and press Enter
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        if let Screen::Confirm(ref state) = app.screen {
            assert_eq!(state.selected_button, 1);
        }

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // If is_git is true, it prompts for commit message via InputModal
        assert!(matches!(app.screen, Screen::InputModal(_)));
        // Pressing Enter on InputModal submits the message and triggers SelectiveFullCycleCommitAndSwitch
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.pending_external_task,
            ExternalTask::SelectiveFullCycleCommitAndSwitch(ref inps, _) if inps == &vec!["home-manager".to_string()]
        ));
    }

    #[test]
    fn test_selective_update_non_git_full_cycle() {
        let mut app = App::new().unwrap();
        app.is_git = false;

        app.screen = Screen::Confirm(ConfirmState {
            title: "Test".to_string(),
            lines: vec![],
            affirmative_label: "Lockfile".to_string(),
            negative_label: "Full Cycle".to_string(),
            selected_button: 1,
            is_danger: false,
            on_confirm: PendingAction::SelectiveUpdateLockfile(vec!["nixpkgs".to_string()]),
            on_secondary: Some(PendingAction::SelectiveFullCycle(vec![
                "nixpkgs".to_string(),
            ])),
            return_screen: Box::new(Screen::TopMenu),
            on_cancel_screen: None,
        });

        // When is_git is false, selecting button 1 directly sets SelectiveFullCycleSwitchOnly
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.pending_external_task,
            ExternalTask::SelectiveFullCycleSwitchOnly(ref inps) if inps == &vec!["nixpkgs".to_string()]
        ));
    }

    #[test]
    fn test_selective_update_hotkeys() {
        let mut app = App::new().unwrap();
        let inputs = vec![
            crate::actions::nix::FlakeInput {
                name: "pkg1".to_string(),
                details: String::new(),
            },
            crate::actions::nix::FlakeInput {
                name: "pkg2".to_string(),
                details: String::new(),
            },
        ];

        app.screen = Screen::SelectiveUpdate(SelectiveUpdateState {
            mode: SelectiveMode::Include,
            inputs,
            selected: vec![false, false],
            cursor: 0,
            return_screen: Box::new(Screen::TopMenu),
        });

        // 'a' selects all
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert_eq!(state.selected, vec![true, true]);
        }

        // 'n' deselects all
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert_eq!(state.selected, vec![false, false]);
        }

        // 'i' inverts selection
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert_eq!(state.selected, vec![true, true]);
        }

        // Submitting when empty shows error
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::Result(ref res) if !res.is_success));
    }

    #[test]
    fn test_selective_update_space_advances_cursor() {
        let mut app = App::new().unwrap();
        let inputs = vec![
            crate::actions::nix::FlakeInput {
                name: "pkg1".to_string(),
                details: String::new(),
            },
            crate::actions::nix::FlakeInput {
                name: "pkg2".to_string(),
                details: String::new(),
            },
            crate::actions::nix::FlakeInput {
                name: "pkg3".to_string(),
                details: String::new(),
            },
        ];

        app.screen = Screen::SelectiveUpdate(SelectiveUpdateState {
            mode: SelectiveMode::Include,
            inputs,
            selected: vec![false, false, false],
            cursor: 0,
            return_screen: Box::new(Screen::TopMenu),
        });

        // First space toggles pkg1 and advances cursor to 1
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert_eq!(state.selected, vec![true, false, false]);
            assert_eq!(state.cursor, 1);
        }

        // Second space toggles pkg2 and advances cursor to 2
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert_eq!(state.selected, vec![true, true, false]);
            assert_eq!(state.cursor, 2);
        }

        // Third space toggles pkg3 and stays at cursor 2 (last item)
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Screen::SelectiveUpdate(ref state) = app.screen {
            assert_eq!(state.selected, vec![true, true, true]);
            assert_eq!(state.cursor, 2);
        }
    }

    #[test]
    fn test_closure_diff_navigation_and_cancel() {
        let mut app = App::new().unwrap();
        let items = vec![
            crate::actions::nix::ClosureDiffItem {
                package: "firefox".to_string(),
                before_version: Some("134.0".to_string()),
                after_version: Some("135.0".to_string()),
                size_delta: Some("+10 MiB".to_string()),
                kind: crate::actions::nix::DiffKind::Updated,
                raw: "firefox: 134.0 → 135.0".to_string(),
            },
            crate::actions::nix::ClosureDiffItem {
                package: "neovim".to_string(),
                before_version: None,
                after_version: Some("0.10.4".to_string()),
                size_delta: Some("+50 MiB".to_string()),
                kind: crate::actions::nix::DiffKind::Added,
                raw: "neovim: ∅ → 0.10.4".to_string(),
            },
        ];

        app.screen = Screen::ClosureDiff(ClosureDiffState {
            items,
            filtered_indices: vec![0, 1],
            search_input: Input::default(),
            scroll_offset: 0,
            is_identical_closure: false,
            on_confirm_task: None,
            return_screen: Box::new(Screen::TopMenu),
            title_suffix: "Test Preview".to_string(),
        });

        // Down scrolls to 1
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.scroll_offset, 1);
        }

        // Down at bottom clamps at max_scroll (1)
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.scroll_offset, 1);
        }

        // Up scrolls back to 0
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.scroll_offset, 0);
        }

        // Esc cancels and restores return_screen (Screen::TopMenu)
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::TopMenu));
    }

    #[test]
    fn test_closure_diff_filter_and_clear() {
        let mut app = App::new().unwrap();
        let items = vec![
            crate::actions::nix::ClosureDiffItem {
                package: "firefox".to_string(),
                before_version: Some("134.0".to_string()),
                after_version: Some("135.0".to_string()),
                size_delta: None,
                kind: crate::actions::nix::DiffKind::Updated,
                raw: "firefox: 134.0 → 135.0".to_string(),
            },
            crate::actions::nix::ClosureDiffItem {
                package: "neovim".to_string(),
                before_version: None,
                after_version: Some("0.10.4".to_string()),
                size_delta: None,
                kind: crate::actions::nix::DiffKind::Added,
                raw: "neovim: ∅ → 0.10.4".to_string(),
            },
        ];

        app.screen = Screen::ClosureDiff(ClosureDiffState {
            items,
            filtered_indices: vec![0, 1],
            search_input: Input::default(),
            scroll_offset: 0,
            is_identical_closure: false,
            on_confirm_task: None,
            return_screen: Box::new(Screen::TopMenu),
            title_suffix: "Test".to_string(),
        });

        // Type "neo"
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));

        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.search_input.value(), "neo");
            assert_eq!(state.filtered_indices.len(), 1);
            assert_eq!(state.filtered_indices[0], 1); // neovim index
        }

        // Esc clears search filter first instead of closing
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.search_input.value(), "");
            assert_eq!(state.filtered_indices.len(), 2);
        }

        // Next Esc exits to return_screen
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.screen, Screen::TopMenu));
    }

    #[test]
    fn test_closure_diff_confirm_triggers_task() {
        let mut app = App::new().unwrap();
        let items = vec![crate::actions::nix::ClosureDiffItem {
            package: "curl".to_string(),
            before_version: Some("8.10.0".to_string()),
            after_version: Some("8.11.0".to_string()),
            size_delta: None,
            kind: crate::actions::nix::DiffKind::Updated,
            raw: "curl: 8.10.0 → 8.11.0".to_string(),
        }];

        let task = ExternalTask::RebuildSwitchOnly;

        app.screen = Screen::ClosureDiff(ClosureDiffState {
            items,
            filtered_indices: vec![0],
            search_input: Input::default(),
            scroll_offset: 0,
            is_identical_closure: false,
            on_confirm_task: Some(Box::new(task)),
            return_screen: Box::new(Screen::TopMenu),
            title_suffix: "Switch".to_string(),
        });

        // Enter confirms switch when on_confirm_task is Some
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.pending_external_task,
            ExternalTask::RebuildSwitchOnly
        ));
    }

    #[test]
    fn test_closure_diff_post_activation_exit() {
        let mut app = App::new().unwrap();
        let items = vec![crate::actions::nix::ClosureDiffItem {
            package: "curl".to_string(),
            before_version: Some("8.10.0".to_string()),
            after_version: Some("8.11.0".to_string()),
            size_delta: None,
            kind: crate::actions::nix::DiffKind::Updated,
            raw: "curl: 8.10.0 → 8.11.0".to_string(),
        }];

        // In post-activation mode (on_confirm_task is None), Enter simply exits back to return_screen
        app.screen = Screen::ClosureDiff(ClosureDiffState {
            items,
            filtered_indices: vec![0],
            search_input: Input::default(),
            scroll_offset: 0,
            is_identical_closure: false,
            on_confirm_task: None,
            return_screen: Box::new(Screen::SubMenu(SubMenuKind::Updates)),
            title_suffix: "Rebuild & Switch".to_string(),
        });

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.pending_external_task, ExternalTask::None));
        assert!(matches!(app.screen, Screen::SubMenu(SubMenuKind::Updates)));
    }

    #[test]
    fn test_closure_diff_search_with_j_and_k() {
        let mut app = App::new().unwrap();
        let items = vec![
            crate::actions::nix::ClosureDiffItem {
                package: "jq".to_string(),
                before_version: None,
                after_version: Some("1.7".to_string()),
                size_delta: None,
                kind: crate::actions::nix::DiffKind::Added,
                raw: "jq: ∅ → 1.7".to_string(),
            },
            crate::actions::nix::ClosureDiffItem {
                package: "kakoune".to_string(),
                before_version: None,
                after_version: Some("2024.05.18".to_string()),
                size_delta: None,
                kind: crate::actions::nix::DiffKind::Added,
                raw: "kakoune: ∅ → 2024.05.18".to_string(),
            },
        ];

        app.screen = Screen::ClosureDiff(ClosureDiffState {
            items,
            filtered_indices: vec![0, 1],
            search_input: Input::default(),
            scroll_offset: 0,
            is_identical_closure: false,
            on_confirm_task: None,
            return_screen: Box::new(Screen::TopMenu),
            title_suffix: "Test".to_string(),
        });

        // Typing 'k' should filter to "kakoune", NOT jump cursor up!
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.search_input.value(), "k");
            assert_eq!(state.filtered_indices.len(), 1);
            assert_eq!(state.filtered_indices[0], 1); // kakoune
        }

        // Ctrl+U clears search input
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.search_input.value(), "");
            assert_eq!(state.filtered_indices.len(), 2);
        }

        // Typing 'j' should filter to "jq", NOT jump cursor down!
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        if let Screen::ClosureDiff(ref state) = app.screen {
            assert_eq!(state.search_input.value(), "j");
            assert_eq!(state.filtered_indices.len(), 1);
            assert_eq!(state.filtered_indices[0], 0); // jq
        }
    }

    #[test]
    fn test_git_menu_item_opens_external_client() {
        let mut app = App::new().unwrap();
        app.is_git = true;
        app.config.keybindings.enable_quick_digits = true;
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert!(matches!(
            app.pending_external_task,
            ExternalTask::OpenGitClient
        ));
        assert!(matches!(
            ExternalTask::OpenGitClient.return_screen(),
            Screen::TopMenu
        ));
    }

    #[test]
    fn test_git_menu_item_without_repository_reports_error() {
        let mut app = App::new().unwrap();
        app.is_git = false;
        app.config.keybindings.enable_quick_digits = true;
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert!(matches!(app.pending_external_task, ExternalTask::None));
        assert!(matches!(app.screen, Screen::Result(_)));
    }
}
