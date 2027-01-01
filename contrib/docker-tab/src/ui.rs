//! Drawing. Every clickable thing is recorded in `hits` as it is drawn.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use zellij_tile::prelude::*;

use crate::docker::{self, Container, Row};
use crate::{DockerTab, Message, View};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Pause,
    Unpause,
    Logs,
    Shell,
    Inspect,
    Run,
    Pull,
    Delete,
}

impl Action {
    pub fn key(&self) -> char {
        match self {
            Action::Start => 's',
            Action::Stop => 'x',
            Action::Restart => 'r',
            Action::Pause | Action::Unpause => 'p',
            Action::Logs => 'l',
            Action::Shell => 'e',
            Action::Inspect => 'i',
            Action::Run => 'n',
            Action::Pull => 'a',
            Action::Delete => 'd',
        }
    }
    fn label(&self) -> &'static str {
        match self {
            Action::Start => "Start",
            Action::Stop => "Stop",
            Action::Restart => "Restart",
            Action::Pause => "Pause",
            Action::Unpause => "Resume",
            Action::Logs => "Logs",
            Action::Shell => "Shell",
            Action::Inspect => "Inspect",
            Action::Run => "Run",
            Action::Pull => "Pull an image",
            Action::Delete => "Delete",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    View(View),
    /// The position in the list, scrolled or not
    Row(usize),
    Button(Action),
}

pub fn notice(message: &str, cols: usize) {
    print_text_with_coordinates(
        Text::from(message),
        1,
        1,
        Some(cols.saturating_sub(1)),
        None,
    );
}

/// Exactly `width` columns: cut with an ellipsis, or padded.
pub fn fit(text: &str, width: usize) -> String {
    // A control character in a name would break the layout.
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.width() <= width {
        return format!("{}{}", text, " ".repeat(width - text.width()));
    }
    let mut cut = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        used += w;
        cut.push(c);
    }
    if width > 0 {
        cut.push('…');
        used += 1;
    }
    format!("{}{}", cut, " ".repeat(width.saturating_sub(used)))
}

/// Split `cols` into columns. Each one is (weight, minimum width, priority): when they don't all
/// fit, the ones with the lowest priority are dropped, and get a width of 0.
fn column_widths(columns: &[(usize, usize, usize)], cols: usize) -> Vec<usize> {
    let mut kept: Vec<usize> = (0..columns.len()).collect();
    let needed = |kept: &[usize]| kept.iter().map(|i| columns[*i].1 + 1).sum::<usize>();
    while kept.len() > 1 && needed(&kept) > cols {
        let least = *kept.iter().min_by_key(|i| columns[**i].2).unwrap();
        kept.retain(|i| *i != least);
    }
    let spare = cols.saturating_sub(needed(&kept));
    let weights: usize = kept.iter().map(|i| columns[*i].0).sum::<usize>().max(1);
    (0..columns.len())
        .map(|i| {
            if kept.contains(&i) {
                (columns[i].1 + spare * columns[i].0 / weights).min(cols)
            } else {
                0
            }
        })
        .collect()
}

fn join(cells: &[&str], widths: &[usize]) -> String {
    cells
        .iter()
        .zip(widths)
        .filter(|(_, width)| **width > 0)
        .map(|(cell, width)| fit(cell, *width))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A finished list line, and how to colour its status dot.
struct Line {
    text: String,
    state: Option<String>,
    bold: bool,
}

impl DockerTab {
    pub fn draw(&mut self, rows: usize, cols: usize) {
        if rows < 7 || cols < 20 {
            return notice("Too small", cols);
        }
        self.draw_views(cols);
        // 0 views, 2 header, 3.. list, then a blank line, buttons or a text field, and the footer
        let list_rows = rows - 6;
        if let Some(error) = &self.engine_error {
            let text = Text::from(error).error_color_all();
            print_text_with_coordinates(text, 1, 2, Some(cols - 1), None);
            let text = Text::from("Trying again every 10 seconds…").dim_all();
            print_text_with_coordinates(text, 1, 3, Some(cols - 1), None);
        } else if !self.loaded.contains(&self.view) {
            notice("Loading…", cols);
        } else {
            self.draw_list(list_rows, cols);
        }
        match &mut self.input {
            Some(input) => {
                let label = match input {
                    crate::Input::Filter(_) => "Enter keep   Esc clear",
                    crate::Input::Run(_) => {
                        "Options go before the image: --name web -p 8080:80 -v data:/data   Enter run   Esc cancel"
                    },
                    crate::Input::Pull(_) => "Enter pull   Esc cancel",
                };
                input.field().render(1, rows - 2, cols - 2);
                let text = Text::from(fit(label, cols - 2)).dim_all();
                print_text_with_coordinates(text, 1, rows - 3, Some(cols - 1), None);
            },
            None => self.draw_buttons(rows - 2, cols),
        }
        self.draw_footer(rows - 1, cols);
        if let Some((dialog, _, _)) = &mut self.confirm {
            dialog.render_centered(rows, cols);
        }
    }

    fn draw_views(&mut self, cols: usize) {
        let mut x = 0;
        for view in View::ALL {
            let (name, count) = match view {
                View::Containers => ("Containers", self.containers.len()),
                View::Images => ("Images", self.images.len()),
                View::Volumes => ("Volumes", self.volumes.len()),
            };
            let label = if self.loaded.contains(&view) {
                format!("{} {}", name, count)
            } else {
                name.to_owned()
            };
            // A ribbon adds a border and a space on each side.
            let width = label.width() + 4;
            if x + width > cols {
                break;
            }
            let mut text = Text::from(&label);
            if view == self.view {
                text = text.selected();
            }
            print_ribbon_with_coordinates(text, x, 0, Some(width), None);
            self.hits.push((Rect::new(x, 0, width, 1), Hit::View(view)));
            x += width;
        }
        let running = self.containers.iter().filter(|c| c.is_running()).count();
        let summary = format!("{} running", running);
        let known = self.loaded.contains(&View::Containers) && self.engine_error.is_none();
        if known && x + summary.width() + 2 < cols {
            let text = Text::from(&summary).success_color_all();
            print_text_with_coordinates(text, cols - summary.width() - 1, 0, None, None);
        }
    }

    fn draw_list(&mut self, list_rows: usize, cols: usize) {
        let (header, lines) = match self.view {
            View::Containers => self.container_lines(cols - 2),
            View::Images => self.image_lines(cols - 2),
            View::Volumes => self.volume_lines(cols - 2),
        };
        let header = Text::from(format!(" {}", header)).dim_all();
        print_text_with_coordinates(header, 0, 2, Some(cols), None);
        if lines.is_empty() {
            let empty = match (self.filter.is_empty(), self.view) {
                (false, _) => "Nothing matches the filter. Esc clears it.",
                (_, View::Containers) => "No containers yet. Run one from the Images view.",
                (_, View::Images) => "No images yet. Press a to pull one.",
                (_, View::Volumes) => "No volumes.",
            };
            print_text_with_coordinates(Text::from(empty), 1, 3, Some(cols - 1), None);
            return;
        }
        let cursor = self.cursor();
        if let Some(cursor) = cursor {
            self.scroll = self
                .scroll
                .clamp((cursor + 1).saturating_sub(list_rows), cursor);
        }
        self.scroll = self.scroll.min(lines.len().saturating_sub(list_rows));
        let visible = lines.iter().enumerate().skip(self.scroll).take(list_rows);
        for (y, (index, line)) in visible.enumerate() {
            let mut text = Text::from(format!(" {} ", line.text));
            if !line.bold {
                text = text.unbold_all();
            }
            let dot = line.text.chars().position(|c| c == '●').map(|at| at + 1);
            if let (Some(at), Some(state)) = (dot, &line.state) {
                text = match state.as_str() {
                    "running" => text.success_color_range(at..at + 1),
                    "dead" => text.error_color_range(at..at + 1),
                    "paused" | "restarting" => text.color_range(0, at..at + 1),
                    _ => text.dim_range(at..at + 1),
                };
            }
            if Some(index) == cursor {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, 3 + y, Some(cols), None);
            self.hits
                .push((Rect::new(0, 3 + y, cols, 1), Hit::Row(index)));
        }
    }

    fn container_lines(&self, cols: usize) -> (String, Vec<Line>) {
        // name, image, status, cpu, memory, ports
        let widths = column_widths(
            &[
                (3, 16, 9),
                (3, 12, 3),
                (2, 14, 8),
                (0, 7, 5),
                (0, 9, 6),
                (2, 10, 4),
            ],
            cols,
        );
        let header = join(
            &["NAME", "IMAGE", "STATUS", "CPU", "MEMORY", "PORTS"],
            &widths,
        );
        let lines = self
            .rows()
            .iter()
            .map(|row| match row {
                Row::Project { name, ids } => {
                    let running = ids
                        .iter()
                        .filter(|id| self.container(id).map_or(false, |c| c.is_running()))
                        .count();
                    Line {
                        text: fit(
                            &format!("▾ {}   {}/{} running", name, running, ids.len()),
                            cols,
                        ),
                        state: None,
                        bold: true,
                    }
                },
                Row::Container { id, in_project } => match self.container(id) {
                    Some(c) => self.container_line(c, *in_project, &widths),
                    None => Line {
                        text: String::new(),
                        state: None,
                        bold: false,
                    },
                },
            })
            .collect();
        (header, lines)
    }

    fn container(&self, id: &str) -> Option<&Container> {
        self.containers.iter().find(|c| c.id == id)
    }

    fn container_line(&self, c: &Container, in_project: bool, widths: &[usize]) -> Line {
        let name = if in_project && !c.service.is_empty() {
            &c.service
        } else {
            &c.name
        };
        let indent = if in_project { "  " } else { "" };
        // Stats carry a short ID, and may be a few seconds older than the list.
        let stats = self
            .stats
            .iter()
            .find(|s| c.is_running() && !s.id.is_empty() && c.id.starts_with(&s.id));
        let cpu = stats.map_or("-", |s| s.cpu.as_str());
        let memory = stats.map_or("-", |s| s.memory.split(" / ").next().unwrap_or("-"));
        let text = join(
            &[
                &format!("{}● {}", indent, name),
                &c.image,
                &c.status,
                cpu,
                memory,
                &docker::short_ports(&c.ports),
            ],
            widths,
        );
        Line {
            text,
            state: Some(c.state.clone()),
            bold: false,
        }
    }

    fn image_lines(&self, cols: usize) -> (String, Vec<Line>) {
        let widths = column_widths(&[(4, 20, 9), (0, 10, 5), (1, 14, 4), (0, 14, 3)], cols);
        let header = join(&["IMAGE", "SIZE", "CREATED", "ID"], &widths);
        let lines = self
            .shown_images()
            .iter()
            .map(|image| {
                let name = if image.reference() == image.id {
                    "<untagged>".to_owned()
                } else {
                    image.reference()
                };
                Line {
                    text: join(&[&name, &image.size, &image.created, &image.id], &widths),
                    state: None,
                    bold: false,
                }
            })
            .collect();
        (header, lines)
    }

    fn volume_lines(&self, cols: usize) -> (String, Vec<Line>) {
        let widths = column_widths(&[(1, 20, 9), (0, 12, 5)], cols);
        let lines = self
            .shown_volumes()
            .iter()
            .map(|volume| Line {
                text: join(&[&volume.name, &volume.driver], &widths),
                state: None,
                bold: false,
            })
            .collect();
        (join(&["VOLUME", "DRIVER"], &widths), lines)
    }

    fn draw_buttons(&mut self, y: usize, cols: usize) {
        let mut x = 0;
        for action in self.actions() {
            let label = format!("{} {}", action.key(), action.label());
            let width = label.width() + 4;
            if x + width > cols {
                break;
            }
            let text = Text::from(&label).color_range(3, 0..1);
            print_ribbon_with_coordinates(text, x, y, Some(width), None);
            self.hits
                .push((Rect::new(x, y, width, 1), Hit::Button(action)));
            x += width;
        }
    }

    fn draw_footer(&self, y: usize, cols: usize) {
        let text = match &self.message {
            Some(Message::Info(message)) => Text::from(fit(message, cols - 2)),
            Some(Message::Error(message)) => Text::from(fit(message, cols - 2)).error_color_all(),
            None if !self.filter.is_empty() => Text::from(fit(
                &format!("Filter: {}   Esc clear", self.filter),
                cols - 2,
            )),
            None => {
                let help = "↑↓ select   Tab view   / filter   Enter open   or use the mouse";
                Text::from(fit(help, cols - 2)).dim_all()
            },
        };
        print_text_with_coordinates(text, 1, y, Some(cols - 1), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_or_padded_to_the_exact_width() {
        assert_eq!(fit("web", 5), "web  ");
        assert_eq!(fit("webserver", 5), "webs…");
        assert_eq!(fit("日本語", 4), "日… ");
        assert_eq!(fit("a\u{1b}[31mb", 8), "a[31mb  ");
        assert_eq!(fit("web", 0), "");
    }

    #[test]
    fn actions_shown_together_have_different_keys() {
        let containers = [
            Action::Start,
            Action::Stop,
            Action::Restart,
            Action::Pause,
            Action::Logs,
            Action::Shell,
            Action::Inspect,
            Action::Delete,
        ];
        let images = [Action::Run, Action::Delete, Action::Pull];
        for actions in [&containers[..], &images[..]] {
            let mut keys: Vec<char> = actions.iter().map(Action::key).collect();
            // j and k move the cursor
            keys.extend(['j', 'k']);
            let count = keys.len();
            keys.sort();
            keys.dedup();
            assert_eq!(keys.len(), count);
        }
    }

    #[test]
    fn columns_fit_and_the_least_important_ones_go_first() {
        let columns = [(1, 10, 9), (1, 10, 1), (0, 5, 5)];
        for cols in [8, 18, 30, 80, 200] {
            let widths = column_widths(&columns, cols);
            let shown = widths.iter().filter(|w| **w > 0).count();
            assert!(widths.iter().sum::<usize>() + shown.saturating_sub(1) <= cols);
            assert!(widths[0] > 0);
        }
        assert_eq!(column_widths(&columns, 18), [11, 0, 5]);
    }
}
