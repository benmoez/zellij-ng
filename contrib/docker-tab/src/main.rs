//! A Docker tab for Zellij: containers, images and volumes, in the spirit of Docker Desktop.
//!
//! Everything goes through the host's `docker` command, so it follows the user's Docker context
//! and permissions. Logs, shells and pulls open as regular Zellij panes.

mod docker;
mod ui;

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use zellij_tile::prelude::*;

use docker::{Container, Image, Row, Stats, Volume};
use ui::{Action, Hit};

const POLL_SECS: f64 = 2.0;
/// While Docker is down: each failed command is an error line in Zellij's log.
const RETRY_SECS: f64 = 10.0;
/// The host never times a command out. Ask again after this long if Docker hangs.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum View {
    #[default]
    Containers,
    Images,
    Volumes,
}

impl View {
    pub const ALL: [View; 3] = [View::Containers, View::Images, View::Volumes];
}

/// The text field at the bottom, and what it is for.
enum Input {
    Filter(TextInput),
    Run(TextInput),
    Pull(TextInput),
}

impl Input {
    fn field(&mut self) -> &mut TextInput {
        match self {
            Input::Filter(field) | Input::Run(field) | Input::Pull(field) => field,
        }
    }
}

pub enum Message {
    Info(String),
    Error(String),
}

#[derive(Default)]
struct DockerTab {
    permission: Option<PermissionStatus>,
    visible: bool,
    timer_armed: bool,
    /// The queries that haven't answered yet, and when they started, in milliseconds.
    waiting: HashMap<&'static str, u64>,
    view: View,
    containers: Vec<Container>,
    stats: Vec<Stats>,
    images: Vec<Image>,
    volumes: Vec<Volume>,
    /// The views that have been listed at least once.
    loaded: Vec<View>,
    /// Listing fails: shown instead of the list, which would be out of date.
    engine_error: Option<String>,
    message: Option<Message>,
    filter: String,
    /// The key of the selected row in each view, and its last position, for when it disappears.
    selected: HashMap<View, (String, usize)>,
    scroll: usize,
    input: Option<Input>,
    /// The open question, with the exact command it runs. The list may refresh meanwhile: what
    /// gets deleted is what the question named.
    confirm: Option<(ConfirmDialog, Vec<String>, String)>,
    hits: Vec<(Rect, Hit)>,
}

register_plugin!(DockerTab);

impl ZellijPlugin for DockerTab {
    fn load(&mut self, _configuration: BTreeMap<String, String>) {
        self.visible = true;
        subscribe(&[
            EventType::PermissionRequestResult,
            EventType::RunCommandResult,
            EventType::Timer,
            EventType::Visible,
            EventType::Key,
            EventType::Mouse,
            EventType::PastedText,
        ]);
        request_permission(&[
            PermissionType::RunCommands,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::ChangeApplicationState,
        ]);
    }

    fn update(&mut self, event: Event) -> bool {
        match event {
            Event::PermissionRequestResult(status) => {
                self.permission = Some(status);
                rename_plugin_pane(get_plugin_ids().plugin_id, "Docker");
                self.poll();
                true
            },
            Event::Visible(visible) => {
                self.visible = visible;
                self.poll();
                visible
            },
            Event::Timer(_) => {
                self.timer_armed = false;
                self.poll();
                false
            },
            Event::RunCommandResult(exit_code, stdout, stderr, context) => {
                self.handle_result(exit_code, &stdout, &stderr, &context);
                self.visible
            },
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::PastedText(text) => match &mut self.input {
                Some(input) => {
                    for c in text.chars().filter(|c| !c.is_control()) {
                        input.field().insert_char(c);
                    }
                    self.follow_filter();
                    true
                },
                None => false,
            },
            _ => false,
        }
    }

    fn render(&mut self, rows: usize, cols: usize) {
        self.hits.clear();
        match self.permission {
            Some(PermissionStatus::Granted) => self.draw(rows, cols),
            Some(PermissionStatus::Denied) => ui::notice(
                "Permission denied. Close this tab and open it again to be asked again.",
                cols,
            ),
            None => ui::notice(
                "Waiting for permission to run docker. Press y to allow.",
                cols,
            ),
        }
    }
}

// ------------------------------------------------------------------ talking to Docker

impl DockerTab {
    /// Ask for the shown view, and come back in a moment. Hidden, nothing runs.
    fn poll(&mut self) {
        if !self.visible || self.permission != Some(PermissionStatus::Granted) {
            return;
        }
        match self.view {
            View::Containers => {
                self.query(
                    "containers",
                    &[
                        "ps",
                        "--all",
                        "--no-trunc",
                        "--format",
                        docker::CONTAINERS_FORMAT,
                    ],
                );
                if self.containers.iter().any(Container::is_running) {
                    self.query(
                        "stats",
                        &["stats", "--no-stream", "--format", docker::STATS_FORMAT],
                    );
                } else {
                    self.stats.clear();
                }
            },
            View::Images => self.query(
                "images",
                &["image", "ls", "--format", docker::IMAGES_FORMAT],
            ),
            View::Volumes => self.query(
                "volumes",
                &["volume", "ls", "--format", docker::VOLUMES_FORMAT],
            ),
        }
        if !self.timer_armed {
            self.timer_armed = true;
            set_timeout(if self.engine_error.is_some() {
                RETRY_SECS
            } else {
                POLL_SECS
            });
        }
    }

    /// One of each kind at a time: a slow Docker must not pile up processes on a busy host.
    fn query(&mut self, kind: &'static str, args: &[&str]) {
        let now = monotonic_ms();
        if let Some(started) = self.waiting.get(kind) {
            if now.saturating_sub(*started) < ANSWER_TIMEOUT.as_millis() as u64 {
                return;
            }
        }
        self.waiting.insert(kind, now);
        let mut command = vec!["docker"];
        command.extend(args);
        run_command(
            &command,
            BTreeMap::from([("query".to_owned(), kind.to_owned())]),
        );
    }

    /// Change something, then show `done` or the error.
    fn change(&mut self, args: Vec<String>, doing: String, done: String) {
        let mut command = vec!["docker"];
        command.extend(args.iter().map(String::as_str));
        run_command(&command, BTreeMap::from([("done".to_owned(), done)]));
        self.message = Some(Message::Info(doing));
    }

    fn handle_result(
        &mut self,
        exit_code: Option<i32>,
        stdout: &[u8],
        stderr: &[u8],
        context: &BTreeMap<String, String>,
    ) {
        let ok = exit_code == Some(0);
        if let Some(done) = context.get("done") {
            self.message = Some(if ok {
                Message::Info(done.clone())
            } else {
                Message::Error(docker::explain_error(&String::from_utf8_lossy(stderr)))
            });
            // A list asked for before the change finished would show the old state.
            self.waiting.clear();
            self.poll();
            return;
        }
        let Some(kind) = context.get("query") else {
            return;
        };
        self.waiting.remove(kind.as_str());
        let result = if ok {
            match kind.as_str() {
                "containers" => docker::parse_lines(stdout).map(|list| {
                    let first = !self.loaded.contains(&View::Containers);
                    self.containers = list;
                    self.mark_loaded(View::Containers);
                    if first {
                        // Now it's known whether there is anything to measure.
                        self.waiting.insert("containers", monotonic_ms());
                        self.poll();
                        self.waiting.remove("containers");
                    }
                }),
                "images" => docker::parse_lines(stdout).map(|list| {
                    self.images = list;
                    self.mark_loaded(View::Images);
                }),
                "volumes" => docker::parse_lines(stdout).map(|list| {
                    self.volumes = list;
                    self.mark_loaded(View::Volumes);
                }),
                // Measurements are extra: a container that stops meanwhile makes them fail.
                _ => {
                    self.stats = docker::parse_lines(stdout).unwrap_or_default();
                    return;
                },
            }
        } else if kind == "stats" {
            return;
        } else {
            Err(docker::explain_error(&String::from_utf8_lossy(stderr)))
        };
        self.engine_error = result.err();
        self.keep_selection();
    }

    fn mark_loaded(&mut self, view: View) {
        if !self.loaded.contains(&view) {
            self.loaded.push(view);
        }
    }

    fn open_pane(&mut self, args: Vec<String>) {
        let command = CommandToRun::new_with_args("docker", args);
        let size = FloatingPaneCoordinates::new(
            Some("5%".to_owned()),
            Some("10%".to_owned()),
            Some("90%".to_owned()),
            Some("80%".to_owned()),
            None,
            None,
        );
        // The `_near_plugin` variant would leave it hidden.
        if open_command_pane_floating(command, size, BTreeMap::new()).is_none() {
            self.message = Some(Message::Error("Zellij could not open a pane".to_owned()));
        }
    }
}

// ------------------------------------------------------------------------- selection

impl DockerTab {
    fn rows(&self) -> Vec<Row> {
        docker::container_rows(&self.containers, &self.filter)
    }

    fn shown_images(&self) -> Vec<&Image> {
        let filter = self.filter.to_lowercase();
        self.images
            .iter()
            .filter(|image| image.reference().to_lowercase().contains(&filter))
            .collect()
    }

    fn shown_volumes(&self) -> Vec<&Volume> {
        let filter = self.filter.to_lowercase();
        self.volumes
            .iter()
            .filter(|volume| volume.name.to_lowercase().contains(&filter))
            .collect()
    }

    /// The key of every row shown, in order.
    fn keys(&self) -> Vec<String> {
        match self.view {
            View::Containers => self.rows().iter().map(Row::key).collect(),
            // One image can have several names, so its ID alone is not enough.
            View::Images => self
                .shown_images()
                .iter()
                .map(|image| format!("{} {}", image.id, image.reference()))
                .collect(),
            View::Volumes => self
                .shown_volumes()
                .iter()
                .map(|volume| volume.name.clone())
                .collect(),
        }
    }

    fn cursor(&self) -> Option<usize> {
        let (key, _) = self.selected.get(&self.view)?;
        self.keys().iter().position(|k| k == key)
    }

    fn select(&mut self, index: usize) {
        let keys = self.keys();
        match keys.get(index.min(keys.len().saturating_sub(1))) {
            Some(key) => {
                let index = index.min(keys.len() - 1);
                self.selected.insert(self.view, (key.clone(), index));
            },
            None => {
                self.selected.remove(&self.view);
            },
        }
    }

    /// After a refresh: stay on the same row, or on the one that took its place.
    fn keep_selection(&mut self) {
        let position = match self.cursor() {
            Some(index) => index,
            None => self.selected.get(&self.view).map_or(0, |(_, at)| *at),
        };
        self.select(position);
    }

    fn move_cursor(&mut self, by: isize) {
        let at = self.cursor().unwrap_or(0) as isize;
        self.select(at.saturating_add(by).max(0) as usize);
    }

    fn show(&mut self, view: View) {
        if self.view != view {
            self.view = view;
            self.filter.clear();
            self.scroll = 0;
            self.message = None;
            self.keep_selection();
            self.poll();
        }
    }

    /// The selected containers: one, or all those shown of a Compose project. And their name.
    fn targets(&self) -> Option<(Vec<&Container>, String)> {
        let row = self.rows().into_iter().nth(self.cursor()?)?;
        let find = |id: &String| self.containers.iter().find(|c| &c.id == id);
        match row {
            Row::Container { id, .. } => {
                let container = find(&id)?;
                Some((vec![container], container.name.clone()))
            },
            Row::Project { name, ids } => Some((
                ids.iter().filter_map(find).collect(),
                format!("{} ({} containers)", name, ids.len()),
            )),
        }
    }

    fn selected_image(&self) -> Option<&Image> {
        self.shown_images().get(self.cursor()?).copied()
    }

    fn selected_volume(&self) -> Option<&Volume> {
        self.shown_volumes().get(self.cursor()?).copied()
    }

    /// What can be done with the selected row, for the buttons and the keys alike.
    fn actions(&self) -> Vec<Action> {
        if self.engine_error.is_some() {
            return vec![];
        }
        let mut actions = vec![];
        match self.view {
            View::Containers => {
                let Some((targets, _)) = self.targets() else {
                    return vec![];
                };
                let single = targets.len() == 1
                    && !matches!(
                        self.rows().get(self.cursor().unwrap_or(0)),
                        Some(Row::Project { .. })
                    );
                if targets.iter().any(|c| !c.is_active()) {
                    actions.push(Action::Start);
                }
                if targets.iter().any(|c| c.is_active()) {
                    actions.extend([Action::Stop, Action::Restart]);
                }
                if targets.iter().any(|c| c.is_paused()) {
                    actions.push(Action::Unpause);
                } else if targets.iter().any(|c| c.is_running()) {
                    actions.push(Action::Pause);
                }
                if single {
                    actions.push(Action::Logs);
                    if targets[0].is_running() {
                        actions.push(Action::Shell);
                    }
                    actions.push(Action::Inspect);
                }
                actions.push(Action::Delete);
            },
            View::Images => {
                if self.selected_image().is_some() {
                    actions.extend([Action::Run, Action::Delete]);
                }
                actions.push(Action::Pull);
            },
            View::Volumes => {
                if self.selected_volume().is_some() {
                    actions.extend([Action::Inspect, Action::Delete]);
                }
            },
        }
        actions
    }
}

// --------------------------------------------------------------------------- actions

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
}

impl DockerTab {
    fn act(&mut self, action: Action) -> bool {
        if !self.actions().contains(&action) {
            return false;
        }
        match action {
            Action::Start => {
                self.change_targets("start", "Starting", "Started", |c| !c.is_active())
            },
            Action::Stop => self.change_targets("stop", "Stopping", "Stopped", |c| c.is_active()),
            Action::Restart => {
                self.change_targets("restart", "Restarting", "Restarted", |c| c.is_active())
            },
            Action::Pause => self.change_targets("pause", "Pausing", "Paused", |c| c.is_running()),
            Action::Unpause => {
                self.change_targets("unpause", "Resuming", "Resumed", |c| c.is_paused())
            },
            Action::Logs => {
                if let Some(name) = self.target_name() {
                    self.open_pane(strings(&["logs", "--follow", "--tail", "500", &name]));
                }
            },
            Action::Shell => {
                if let Some(name) = self.target_name() {
                    let shell = "command -v bash >/dev/null 2>&1 && exec bash; exec sh";
                    self.open_pane(strings(&["exec", "-it", &name, "sh", "-c", shell]));
                }
            },
            Action::Inspect => match self.view {
                View::Volumes => {
                    if let Some(name) = self.selected_volume().map(|v| v.name.clone()) {
                        self.open_pane(strings(&["volume", "inspect", &name]));
                    }
                },
                _ => {
                    if let Some(name) = self.target_name() {
                        self.open_pane(strings(&["inspect", &name]));
                    }
                },
            },
            Action::Run => {
                if let Some(image) = self.selected_image().map(Image::reference) {
                    let mut field = TextInput::new(format!(" {}", image))
                        .label("docker run -d")
                        .focused();
                    field.set_cursor_position(0);
                    self.input = Some(Input::Run(field));
                }
            },
            Action::Pull => {
                let field = TextInput::empty()
                    .label("docker pull")
                    .placeholder("image, for example postgres:17")
                    .focused();
                self.input = Some(Input::Pull(field));
            },
            Action::Delete => self.ask_to_delete(),
        }
        true
    }

    /// For panes, whose title shows it. Changes go by ID, which can't be reused.
    fn target_name(&self) -> Option<String> {
        self.targets()?.0.first().map(|c| c.name.clone())
    }

    /// Run `docker <verb>` on the selected containers it makes sense for.
    fn change_targets(
        &mut self,
        verb: &str,
        doing: &str,
        done: &str,
        applies: fn(&Container) -> bool,
    ) {
        let Some((targets, name)) = self.targets() else {
            return;
        };
        let mut args = strings(&[verb]);
        args.extend(targets.iter().filter(|c| applies(c)).map(|c| c.id.clone()));
        self.change(
            args,
            format!("{} {}…", doing, name),
            format!("{} {}", done, name),
        );
    }

    fn ask_to_delete(&mut self) {
        let (args, name, warning) = match self.view {
            View::Containers => {
                let Some((targets, name)) = self.targets() else {
                    return;
                };
                let active = targets.iter().filter(|c| c.is_active()).count();
                let mut args = strings(&["rm"]);
                let mut warning =
                    "Data that is not in a volume is lost. Volumes are kept.".to_owned();
                if active > 0 {
                    args.push("--force".to_owned());
                    warning = format!("It is running and will be killed. {}", warning);
                    if targets.len() > 1 {
                        warning = format!("{} running, will be killed. Data that is not in a volume is lost. Volumes are kept.", active);
                    }
                }
                args.extend(targets.iter().map(|c| c.id.clone()));
                (args, name, warning)
            },
            View::Images => {
                let Some(image) = self.selected_image() else {
                    return;
                };
                let name = image.reference();
                (
                    strings(&["image", "rm", &name]),
                    name,
                    "Docker refuses if a container uses it.".to_owned(),
                )
            },
            View::Volumes => {
                let Some(volume) = self.selected_volume() else {
                    return;
                };
                (
                    strings(&["volume", "rm", &volume.name]),
                    volume.name.clone(),
                    "All data in it is lost for good. Docker refuses if a container uses it."
                        .to_owned(),
                )
            },
        };
        // Cancel comes first, so that Enter pressed by habit deletes nothing.
        let dialog = ConfirmDialog::new("Delete", format!("Delete {}? {}", name, warning).as_str())
            .buttons(vec!["Cancel", "Delete"])
            .selected(0)
            .width(60)
            .centered()
            .opened();
        self.confirm = Some((dialog, args, name));
    }

    fn submit(&mut self, text: String) {
        let input = self.input.take();
        match input {
            Some(Input::Run(mut field)) => match docker::split_args(&text) {
                Ok(args) if !args.is_empty() => {
                    let mut command = strings(&["run", "--detach"]);
                    command.extend(args);
                    self.change(
                        command,
                        "Starting a new container…".to_owned(),
                        "Container started: see the Containers view".to_owned(),
                    );
                },
                Ok(_) => {},
                Err(error) => {
                    self.message = Some(Message::Error(error));
                    field.set_focused(true);
                    self.input = Some(Input::Run(field));
                },
            },
            Some(Input::Pull(_)) => {
                let image = text.trim();
                if image.starts_with('-') || image.contains(char::is_whitespace) {
                    self.message = Some(Message::Error("Type one image name".to_owned()));
                } else if !image.is_empty() {
                    // In a pane, to show the progress
                    self.open_pane(strings(&["pull", image]));
                }
            },
            // The filter stays until it's cleared.
            _ => {},
        }
    }

    fn follow_filter(&mut self) {
        if let Some(Input::Filter(field)) = &self.input {
            self.filter = field.get_text().to_owned();
            self.scroll = 0;
            self.keep_selection();
        }
    }
}

// ----------------------------------------------------------------------------- input

impl DockerTab {
    fn answer(&mut self, response: UiResponse) {
        match response {
            UiResponse::Submitted(UiValue::Choice { index: 1, .. }) => {
                if let Some((_, args, name)) = self.confirm.take() {
                    self.change(
                        args,
                        format!("Deleting {}…", name),
                        format!("Deleted {}", name),
                    );
                }
            },
            UiResponse::Submitted(_) | UiResponse::Cancelled => self.confirm = None,
            _ => {},
        }
    }

    fn handle_key(&mut self, key: KeyWithModifier) -> bool {
        if let Some((dialog, _, _)) = &mut self.confirm {
            let response = dialog.handle_key(&key);
            self.answer(response);
            return true;
        }
        if let Some(input) = &mut self.input {
            match input.field().handle_key(&key) {
                UiResponse::Submitted(UiValue::Text(text)) => self.submit(text),
                UiResponse::Cancelled => {
                    if let Some(Input::Filter(_)) = self.input.take() {
                        self.filter.clear();
                        self.keep_selection();
                    }
                },
                _ => self.follow_filter(),
            }
            return true;
        }
        if key.is_key_with_shift_modifier(BareKey::Tab) {
            return self.cycle_view(View::ALL.len() - 1);
        }
        if !key.has_no_modifiers() {
            return false;
        }
        match key.bare_key {
            BareKey::Down | BareKey::Char('j') => self.move_cursor(1),
            BareKey::Up | BareKey::Char('k') => self.move_cursor(-1),
            BareKey::PageDown => self.move_cursor(10),
            BareKey::PageUp => self.move_cursor(-10),
            BareKey::Home => self.select(0),
            BareKey::End => self.select(usize::MAX),
            BareKey::Tab | BareKey::Right => return self.cycle_view(1),
            BareKey::Left => return self.cycle_view(View::ALL.len() - 1),
            BareKey::Char(digit @ '1'..='3') => {
                self.show(View::ALL[digit as usize - '1' as usize]);
            },
            BareKey::Char('/') => {
                let field = TextInput::new(self.filter.clone())
                    .label("Filter")
                    .focused();
                self.input = Some(Input::Filter(field));
            },
            BareKey::Esc => {
                self.filter.clear();
                self.message = None;
                self.keep_selection();
            },
            BareKey::Enter => {
                let default = match self.view {
                    View::Containers => Action::Logs,
                    View::Images => Action::Run,
                    View::Volumes => Action::Inspect,
                };
                return self.act(default);
            },
            BareKey::Delete => return self.act(Action::Delete),
            BareKey::Char(c) => {
                let action = self.actions().into_iter().find(|a| a.key() == c);
                return action.map_or(false, |action| self.act(action));
            },
            _ => return false,
        }
        true
    }

    fn cycle_view(&mut self, by: usize) -> bool {
        let at = View::ALL.iter().position(|v| *v == self.view).unwrap_or(0);
        self.show(View::ALL[(at + by) % View::ALL.len()]);
        true
    }

    fn handle_mouse(&mut self, mouse: Mouse) -> bool {
        if let Some((dialog, _, _)) = &mut self.confirm {
            let response = dialog.handle_mouse(mouse);
            self.answer(response);
            return true;
        }
        match mouse {
            Mouse::ScrollUp(_) => self.move_cursor(-1),
            Mouse::ScrollDown(_) => self.move_cursor(1),
            Mouse::LeftClick(line, column) => {
                if let Some(input) = &mut self.input {
                    if input.field().handle_mouse(mouse).is_handled() {
                        return true;
                    }
                }
                let hit = self
                    .hits
                    .iter()
                    .find(|(area, _)| area.contains(line, column))
                    .map(|(_, hit)| *hit);
                // A click elsewhere leaves the text field, as the row it was for may change.
                if hit.is_some() {
                    self.input = None;
                }
                match hit {
                    Some(Hit::View(view)) => self.show(view),
                    Some(Hit::Row(index)) => self.select(index),
                    Some(Hit::Button(action)) => return self.act(action),
                    None => return false,
                }
            },
            _ => return false,
        }
        true
    }
}

fn monotonic_ms() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}
