//! Drawing: repositories | tags over the selected tag's details.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListState, Paragraph, Row, Table, TableState, Wrap,
};

use crate::app::{App, Focus, Load, Picker, short_digest};
use crate::registry::Image;

const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;

pub fn draw(frame: &mut Frame, app: &App) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(30), Constraint::Fill(1)]).areas(body);
    let [tags, detail] =
        Layout::vertical([Constraint::Percentage(45), Constraint::Fill(1)]).areas(right);

    frame.render_widget(
        Line::from(vec![
            " docker-registry-tui ".bold().fg(ACCENT),
            app.registry.url().fg(DIM),
        ]),
        header,
    );
    draw_repos(frame, app, left);
    draw_tags(frame, app, tags);
    draw_detail(frame, app, detail);
    draw_footer(frame, app, footer);

    if let Some(tag) = &app.confirm_delete {
        draw_confirm(frame, app, tag);
    }
}

fn block<'a>(app: &App, focus: Focus, title: Line<'a>) -> Block<'a> {
    let color = if app.focus == focus { ACCENT } else { DIM };
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(color))
        .title(title)
}

fn title(app: &App, focus: Focus, name: String, picker: &Picker) -> Line<'static> {
    let mut spans = vec![Span::raw(format!(" {name} ")).bold()];
    let count = picker.visible().len();
    spans.push(if picker.filter.is_empty() {
        Span::raw(format!("({count}) ")).fg(DIM)
    } else {
        Span::raw(format!("({count}/{}) ", picker.items.len())).fg(DIM)
    });
    if !picker.filter.is_empty() || (app.filtering && app.focus == focus) {
        let cursor = if app.filtering && app.focus == focus {
            "▏"
        } else {
            ""
        };
        spans.push(Span::raw(format!("/{}{cursor} ", picker.filter)).fg(Color::Yellow));
    }
    Line::from(spans)
}

fn placeholder(frame: &mut Frame, block: Block, load: &Load, empty: &str, area: Rect) {
    let text = match load {
        Load::Idle => Line::raw(empty).fg(DIM),
        Load::Loading => Line::raw("Loading…").fg(DIM),
        Load::Failed(e) => Line::raw(e.as_str()).fg(Color::Red),
        Load::Ready => Line::raw(empty).fg(DIM),
    };
    frame.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: true }).block(block),
        area,
    );
}

fn draw_repos(frame: &mut Frame, app: &App, area: Rect) {
    let block = block(
        app,
        Focus::Repos,
        title(app, Focus::Repos, "Repositories".into(), &app.repos),
    );
    let visible = app.repos.visible();
    if visible.is_empty() {
        let empty = if app.repos.filter.is_empty() {
            "No repositories"
        } else {
            "No matches"
        };
        return placeholder(frame, block, &app.repos_load, empty, area);
    }
    let items = visible.iter().map(|r| {
        if app.repo.as_ref() == Some(*r) {
            Line::raw(r.as_str()).fg(ACCENT)
        } else {
            Line::raw(r.as_str())
        }
    });
    let list = List::new(items)
        .block(block)
        .highlight_style(highlight(app, Focus::Repos))
        .highlight_symbol("› ");
    frame.render_stateful_widget(
        list,
        area,
        &mut ListState::default().with_selected(Some(app.repos.selected)),
    );
}

fn draw_tags(frame: &mut Frame, app: &App, area: Rect) {
    let name = app.repo.clone().unwrap_or_else(|| "Tags".into());
    let block = block(app, Focus::Tags, title(app, Focus::Tags, name, &app.tags));
    let visible = app.tags.visible();
    if visible.is_empty() {
        let empty = match () {
            _ if app.repo.is_none() => "Select a repository (enter)",
            _ if !app.tags.filter.is_empty() => "No matches",
            _ => "No tags",
        };
        return placeholder(frame, block, &app.tags_load, empty, area);
    }

    let rows = visible.iter().map(|tag| {
        let cells = match app.images.get(*tag) {
            None => vec![
                tag.to_string(),
                "…".into(),
                String::new(),
                String::new(),
                String::new(),
            ],
            Some(Err(_)) => vec![
                tag.to_string(),
                "error".into(),
                String::new(),
                String::new(),
                String::new(),
            ],
            Some(Ok(i)) => vec![
                tag.to_string(),
                human_size(i.size),
                i.created.as_deref().map(short_time).unwrap_or_default(),
                short_digest(&i.digest).to_owned(),
                platforms(i),
            ],
        };
        Row::new(cells)
    });
    let table = Table::new(
        rows,
        [
            Constraint::Fill(2),
            Constraint::Length(9),
            Constraint::Length(16),
            Constraint::Length(12),
            Constraint::Fill(1),
        ],
    )
    .header(Row::new(["TAG", "SIZE", "CREATED", "DIGEST", "PLATFORM"]).fg(DIM))
    .column_spacing(2)
    .block(block)
    .row_highlight_style(highlight(app, Focus::Tags))
    .highlight_symbol("› ");
    frame.render_stateful_widget(
        table,
        area,
        &mut TableState::default().with_selected(Some(app.tags.selected)),
    );
}

fn draw_detail(frame: &mut Frame, app: &App, area: Rect) {
    let tag = app.tags.current();
    let heading = tag.map_or(" Details ".into(), |t| {
        format!(" {}:{t} ", app.repo.as_deref().unwrap_or_default())
    });
    let block = block(app, Focus::Detail, Line::raw(heading).bold());

    let lines = match (tag, app.current_image()) {
        (None, _) => vec![Line::raw("No tag selected").fg(DIM)],
        (Some(_), None) => vec![Line::raw("Loading…").fg(DIM)],
        (Some(_), Some(Err(e))) => vec![Line::raw(e.as_str()).fg(Color::Red)],
        (Some(_), Some(Ok(image))) => detail_lines(image),
    };
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((app.detail_scroll, 0))
            .block(block),
        area,
    );
}

fn detail_lines(image: &Image) -> Vec<Line<'static>> {
    let field = |name: &str, value: String| {
        Line::from(vec![
            Span::raw(format!("{name:<10}")).fg(DIM),
            Span::raw(value),
        ])
    };
    let mut lines = vec![
        field("Digest", image.digest.clone()),
        field("Type", image.media_type.clone()),
        field("Size", human_size(image.size)),
        field(
            "Created",
            image
                .created
                .as_deref()
                .map(short_time)
                .unwrap_or_else(|| "-".into()),
        ),
    ];
    if !image.platforms.is_empty() {
        lines.push(field("Platforms", image.platforms.join(", ")));
    }
    if let Some(platform) = &image.platform {
        let note = if image.platforms.is_empty() {
            ""
        } else {
            "  (layers below)"
        };
        lines.push(field("Platform", format!("{platform}{note}")));
    }
    for (i, (key, value)) in image.labels.iter().enumerate() {
        lines.push(field(
            if i == 0 { "Labels" } else { "" },
            format!("{key}={value}"),
        ));
    }

    lines.push(Line::raw(""));
    lines.push(
        Line::raw(format!(
            "Layers ({})",
            image.layers.iter().filter(|l| l.size.is_some()).count()
        ))
        .bold(),
    );
    for layer in &image.layers {
        let size = layer.size.map(human_size).unwrap_or_else(|| "-".into());
        lines.push(Line::from(vec![
            Span::raw(format!("{size:>9}  ")).fg(DIM),
            Span::raw(layer.command.clone()),
        ]));
    }
    lines
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let line = match &app.status {
        Some((msg, true)) => Line::raw(format!(" {msg}")).fg(Color::Red),
        Some((msg, false)) => Line::raw(format!(" {msg}")).fg(Color::Green),
        None if app.filtering => Line::raw(" type to filter · enter done · esc clear").fg(DIM),
        None => {
            let keys = match app.focus {
                Focus::Repos => {
                    " ↑↓ move · enter open · / filter · tab switch · r refresh · q quit"
                }
                Focus::Tags => {
                    " ↑↓ move · enter details · / filter · d delete · esc back · r refresh · q quit"
                }
                Focus::Detail => " ↑↓ scroll · d delete · esc back · q quit",
            };
            Line::raw(keys).fg(DIM)
        }
    };
    frame.render_widget(line, area);
}

fn draw_confirm(frame: &mut Frame, app: &App, tag: &str) {
    let repo = app.repo.as_deref().unwrap_or_default();
    let shared = match app.images.get(tag) {
        Some(Ok(image)) => {
            let others: Vec<&str> = app
                .tags
                .items
                .iter()
                .filter(|t| {
                    *t != tag
                        && matches!(app.images.get(*t), Some(Ok(i)) if i.digest == image.digest)
                })
                .map(String::as_str)
                .collect();
            if others.is_empty() {
                None
            } else {
                Some(format!("Also removes: {}", others.join(", ")))
            }
        }
        _ => None,
    };
    let mut lines = vec![
        Line::raw(format!("Delete {repo}:{tag}?")).bold(),
        Line::raw(""),
    ];
    if let Some(shared) = shared {
        lines.push(Line::raw(shared).fg(Color::Yellow));
    }
    lines.push(Line::raw("y to delete, any other key to cancel").fg(DIM));

    let area = frame.area();
    let width = 60.min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = Rect::new(
        (area.width - width) / 2,
        (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::new().fg(Color::Red)),
        ),
        popup,
    );
}

fn highlight(app: &App, focus: Focus) -> Style {
    if app.focus == focus {
        Style::new()
            .bg(ACCENT)
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().add_modifier(Modifier::REVERSED)
    }
}

fn platforms(image: &Image) -> String {
    match image.platforms.as_slice() {
        [] => image.platform.clone().unwrap_or_default(),
        [one] => one.clone(),
        [_, rest @ ..] => format!(
            "{} +{}",
            image.platform.as_deref().unwrap_or_default(),
            rest.len()
        ),
    }
}

/// Decimal units, matching `docker images`.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// `2026-11-02T10:00:00.123Z` → `2026-11-02 10:00`.
fn short_time(ts: &str) -> String {
    ts.get(..16)
        .map_or_else(|| ts.to_owned(), |s| s.replacen('T', " ", 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(62_300_000), "62.3 MB");
        assert_eq!(short_time("2026-11-02T10:00:00.123Z"), "2026-11-02 10:00");
        assert_eq!(short_time("bad"), "bad");
    }
}
