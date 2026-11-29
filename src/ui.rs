use std::collections::HashMap;

use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
use ratatui_image::{protocol::StatefulProtocol, FilterType, FontSize, Resize, StatefulImage};

use crate::app::{App, Focus, Operation, PendingOp, Status, View};
use crate::appstream::unescape_xml;
use crate::flatpak::{FileEntry, FlatpakApp, Scope};

const ACCENT: Color = Color::Rgb(206, 100, 58);
const ACCENT2: Color = Color::Rgb(230, 140, 80);
const GREEN: Color = Color::Rgb(72, 199, 142);
const RED: Color = Color::Rgb(220, 80, 60);
const YELLOW: Color = Color::Rgb(220, 180, 60);
const MUTED: Color = Color::Rgb(140, 120, 100);
const BG: Color = Color::Rgb(16, 14, 12);
const SURFACE: Color = Color::Rgb(26, 22, 18);
const SURFACE2: Color = Color::Rgb(40, 34, 26);
const FG: Color = Color::Rgb(228, 218, 205);

const LIST_ITEM_HEIGHT: u16 = 3;

pub fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();

    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let t = tag_buf.trim().to_lowercase();
                if matches!(
                    t.trim_start_matches('/'),
                    "p" | "br"
                        | "br/"
                        | "li"
                        | "ul"
                        | "ol"
                        | "div"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "blockquote"
                ) && !out.ends_with('\n')
                {
                    out.push('\n');
                }
            }
            _ if in_tag => tag_buf.push(ch),
            _ => out.push(ch),
        }
    }

    let out = unescape_xml(&out);
    let mut result = String::with_capacity(out.len());
    let mut newlines = 0u8;
    for ch in out.chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines <= 2 {
                result.push(ch);
            }
        } else {
            newlines = 0;
            result.push(ch);
        }
    }

    strip_control_chars(result.trim())
}

fn strip_control_chars(input: &str) -> String {
    input
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

fn sanitize_line(input: &str) -> String {
    input.chars().filter(|c| !c.is_control()).collect()
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

fn render_image(frame: &mut Frame, area: Rect, proto: &mut StatefulProtocol) {
    let widget = StatefulImage::new().resize(Resize::Fit(Some(FilterType::Triangle)));
    frame.render_stateful_widget(widget, area, proto);
}

fn render_icon_placeholder(frame: &mut Frame, area: Rect, name: &str) {
    if area.width < 3 || area.height < 1 {
        return;
    }
    let letter = name
        .chars()
        .find(|c| !c.is_control())
        .and_then(|c| c.to_uppercase().next())
        .unwrap_or('?');

    let hue = letter as u32 * 37 % 360;
    let (r, g, b) = hsl_to_rgb(hue as f32, 0.65, 0.50);
    let bg_color = Color::Rgb(r, g, b);

    frame.render_widget(
        Block::default().style(Style::default().bg(bg_color)),
        area,
    );

    let row = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
    let placeholder = Paragraph::new(format!(" {letter} "))
        .style(Style::default().fg(Color::White).add_modifier(Modifier::BOLD))
        .alignment(Alignment::Center);

    frame.render_widget(placeholder, row);
}

fn render_icon_slot(
    frame: &mut Frame,
    area: Rect,
    font_size: FontSize,
    icon: Option<&mut StatefulProtocol>,
    name: &str,
) {
    let icon_area = square_area(area, font_size);
    if let Some(proto) = icon {
        render_image(frame, icon_area, proto);
    } else {
        render_icon_placeholder(frame, icon_area, name);
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    (
        ((r1 + m) * 255.0) as u8,
        ((g1 + m) * 255.0) as u8,
        ((b1 + m) * 255.0) as u8,
    )
}

fn square_area(area: Rect, font_size: FontSize) -> Rect {
    if font_size.width == 0 || font_size.height == 0 || area.is_empty() {
        return area;
    }
    let w_px = area.width as u32 * font_size.width as u32;
    let h_px = area.height as u32 * font_size.height as u32;
    let side_px = w_px.min(h_px);
    let cols = (side_px / font_size.width as u32) as u16;
    let rows = (side_px / font_size.height as u32) as u16;
    Rect::new(area.x, area.y, cols.max(1), rows.max(1))
}

fn centered_image_rect(area: Rect, font_size: FontSize, img_w: u32, img_h: u32) -> Rect {
    if font_size.width == 0 || font_size.height == 0 || area.is_empty() || img_w == 0 || img_h == 0
    {
        return area;
    }
    let px_w = area.width as f64 * font_size.width as f64;
    let px_h = area.height as f64 * font_size.height as f64;
    let scale = (px_w / img_w as f64).min(px_h / img_h as f64);
    let fit_px_w = (img_w as f64 * scale).max(1.0);
    let fit_px_h = (img_h as f64 * scale).max(1.0);

    let cols = ((fit_px_w / font_size.width as f64).floor() as u16).clamp(1, area.width);
    let rows = ((fit_px_h / font_size.height as f64).floor() as u16).clamp(1, area.height);

    let x = area.x + (area.width - cols) / 2;
    let y = area.y + (area.height - rows) / 2;
    Rect::new(x, y, cols, rows)
}

fn list_icon_cols(font_size: FontSize) -> u16 {
    if font_size.width == 0 || font_size.height == 0 {
        return 6;
    }
    let cols = LIST_ITEM_HEIGHT as u32 * font_size.height as u32 / font_size.width as u32;
    (cols as u16).clamp(4, 12)
}

struct IconContext<'a> {
    map: &'a mut HashMap<String, StatefulProtocol>,
    font_size: FontSize,
}

fn surface_block<'a>(border_style: Style) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(Style::default().bg(SURFACE))
}

fn meta_line(label: &'static str, value: String, style: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled(label, Style::default().fg(MUTED)),
        Span::styled(value, style),
    ])
}

fn render_list(
    frame: &mut Frame,
    area: Rect,
    items: Vec<ListItem<'_>>,
    selected: Option<usize>,
    block: Block,
) -> usize {
    let mut state = ListState::default();
    state.select(selected);
    frame.render_stateful_widget(List::new(items).block(block), area, &mut state);
    state.offset()
}

fn render_visible_icons(
    frame: &mut Frame,
    inner: Rect,
    offset: usize,
    rows: &[(&str, &str)],
    icons: &mut IconContext,
) {
    let cols = list_icon_cols(icons.font_size).min(inner.width);
    let max_visible = inner.height as usize / LIST_ITEM_HEIGHT as usize;
    for (v, (id, name)) in rows.iter().skip(offset).take(max_visible + 1).enumerate() {
        let y = inner.y + v as u16 * LIST_ITEM_HEIGHT;
        if cols == 0 || y + LIST_ITEM_HEIGHT > inner.bottom() {
            break;
        }
        let rect = Rect::new(inner.x, y, cols, LIST_ITEM_HEIGHT);
        if let Some(proto) = icons.map.get_mut(*id) {
            render_image(frame, rect, proto);
        } else {
            render_icon_placeholder(frame, rect, name);
        }
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let root = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BG)), root);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(root);

    draw_title(frame, rows[0], app);
    draw_body(frame, rows[1], app);
    draw_status(frame, rows[2], app);

    if app.show_permissions {
        draw_permissions(frame, root, app);
    }

    if app.show_links {
        draw_links(frame, root, app);
    }

    if app.show_error {
        if let Status::Error(msg) = &app.status {
            draw_error_modal(frame, root, msg);
        }
    }

    if let Some(pending) = app.confirm.as_ref() {
        draw_confirm(frame, root, app, pending);
    }
}

fn draw_title(frame: &mut Frame, area: Rect, app: &App) {
    let view_label = match app.view {
        View::Search => "Search",
        View::Installed => "Installed",
        View::Updates => "Updates",
        View::Files => "Local Files",
        View::Remotes => "Remotes",
    };

    let scope_color = match app.scope {
        Scope::User => GREEN,
        Scope::System => YELLOW,
    };

    let title = Paragraph::new(Line::from(vec![
        Span::styled(
            "  Flatty",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" — Flathub Terminal Store", Style::default().fg(FG)),
        Span::styled(
            format!("  [{view_label}]"),
            Style::default().fg(ACCENT2).add_modifier(Modifier::ITALIC),
        ),
        Span::styled(
            format!("  [scope: {}]", app.scope.label()),
            Style::default().fg(scope_color),
        ),
    ]))
    .block(surface_block(Style::default().fg(ACCENT)))
    .alignment(Alignment::Left);

    frame.render_widget(title, area);
}

fn draw_body(frame: &mut Frame, area: Rect, app: &mut App) {
    match app.view {
        View::Search => draw_search_view(frame, area, app),
        View::Installed => {
            let title = format!(" Installed Apps ({}) ", app.installed.len());
            let mut icons = IconContext {
                map: &mut app.list_icons,
                font_size: app.font_size,
            };
            draw_app_list(
                frame,
                area,
                &app.installed,
                app.installed_index,
                title,
                "  No flatpak apps installed.",
                &mut icons,
            );
        }
        View::Updates => {
            let title = format!(" Updates ({}) ", app.updates.len());
            let mut icons = IconContext {
                map: &mut app.list_icons,
                font_size: app.font_size,
            };
            draw_app_list(
                frame,
                area,
                &app.updates,
                app.updates_index,
                title,
                "  All apps are up to date.",
                &mut icons,
            );
        }
        View::Files => draw_files_view(frame, area, app),
        View::Remotes => draw_remotes_view(frame, area, app),
    }
}

fn draw_search_view(frame: &mut Frame, area: Rect, app: &mut App) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(area);

    draw_left_panel(frame, cols[0], app);
    draw_detail_panel(frame, cols[1], app);
}

fn draw_left_panel(frame: &mut Frame, area: Rect, app: &mut App) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0)])
        .split(area);

    draw_search_box(frame, rows[0], app);
    draw_result_list(frame, rows[1], app);
}

fn draw_search_box(frame: &mut Frame, area: Rect, app: &App) {
    let focused = app.focus == Focus::SearchBox;
    let line = if focused {
        let chars: Vec<char> = app.query.chars().collect();
        let cursor = app.query_cursor.min(chars.len());
        let before: String = chars[..cursor].iter().filter(|c| !c.is_control()).collect();
        let after: String = chars
            .get(cursor + 1..)
            .unwrap_or(&[])
            .iter()
            .filter(|c| !c.is_control())
            .collect();
        let mut spans = vec![Span::styled(before, Style::default().fg(FG))];
        if let Some(&ch) = chars.get(cursor).filter(|c| !c.is_control()) {
            spans.push(Span::styled(
                ch.to_string(),
                Style::default().fg(Color::Black).bg(FG),
            ));
            spans.push(Span::styled(after, Style::default().fg(FG)));
        } else {
            spans.push(Span::styled("█", Style::default().fg(ACCENT)));
        }
        Line::from(spans)
    } else {
        Line::from(Span::styled(
            sanitize_line(&app.query),
            Style::default().fg(FG),
        ))
    };

    let widget = Paragraph::new(line)
        .block(surface_block(focused_border(focused)).title(title_span(" Search ", ACCENT)));

    frame.render_widget(widget, area);
}

fn draw_result_list(frame: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Focus::ResultList;
    let indent = " ".repeat(list_icon_cols(app.font_size) as usize + 1);

    let items: Vec<ListItem> = app
        .search_results
        .iter()
        .enumerate()
        .map(|(i, hit)| {
            let sel = i == app.selected_index;
            let name_s = sel_style(sel, ACCENT);
            let sub_s = Style::default().fg(if sel { Color::Black } else { MUTED });

            let dev = sanitize_line(hit.developer_name.as_deref().unwrap_or("Unknown"));
            let name = sanitize_line(&hit.name);
            let summary = sanitize_line(hit.summary.as_deref().unwrap_or(""));
            let installs = hit
                .installs_last_month
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| format!("  {}/mo", n as u64))
                .unwrap_or_default();

            let mut title_spans = vec![
                Span::raw(indent.as_str()),
                Span::styled(format!(" {name} "), name_s),
            ];
            if hit.verification_verified == Some(true) {
                title_spans.push(Span::styled(
                    " ✓",
                    Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
                ));
            }
            title_spans.push(Span::styled(format!(" {dev}{installs}"), sub_s));

            ListItem::new(vec![
                Line::from(title_spans),
                Line::from(vec![
                    Span::raw(indent.as_str()),
                    Span::styled(format!(" {summary}"), sub_s),
                ]),
                Line::from(""),
            ])
        })
        .collect();

    let count = app.search_results.len();
    let title = if app.showing_feed {
        let label = app.feed.label();
        if count == 0 {
            format!(" {label}  [/] ")
        } else {
            format!(" {label} ({count})  [/] ")
        }
    } else if count == 0 {
        " Results ".to_string()
    } else {
        format!(" Results ({count}) ")
    };

    let block = surface_block(focused_border(focused)).title(title_span(title, ACCENT2));
    let inner = block.inner(area);
    let offset = render_list(
        frame,
        area,
        items,
        (!app.search_results.is_empty()).then_some(app.selected_index),
        block,
    );

    let rows: Vec<(&str, &str)> = app
        .search_results
        .iter()
        .map(|h| (h.app_id.as_str(), h.name.as_str()))
        .collect();
    let mut icons = IconContext {
        map: &mut app.list_icons,
        font_size: app.font_size,
    };
    render_visible_icons(frame, inner, offset, &rows, &mut icons);
}

fn draw_detail_panel(frame: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Focus::DetailPanel;
    let block = surface_block(focused_border(focused)).title(title_span(" App Details ", ACCENT));

    if app.selected_detail.is_none() {
        let hint = match app.status {
            Status::Loading => " Loading...",
            _ => " Select an app and press Enter",
        };
        frame.render_widget(
            Paragraph::new(hint)
                .block(block)
                .style(Style::default().fg(MUTED))
                .alignment(Alignment::Center),
            area,
        );
        return;
    }

    let inner = block.inner(area);
    frame.render_widget(block, area);
    draw_detail_content(frame, inner, app);
}

fn draw_detail_content(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(detail) = app.selected_detail.as_ref() else {
        return;
    };
    let name = sanitize_line(&detail.name);
    let id = sanitize_line(&detail.id);
    let dev = sanitize_line(detail.developer_name.as_deref().unwrap_or("Unknown"));
    let license = sanitize_line(detail.project_license.as_deref().unwrap_or("Unknown"));
    let summary = sanitize_line(detail.summary.as_deref().unwrap_or(""));
    let version = sanitize_line(detail.version.as_deref().unwrap_or("Unknown"));
    let size = sanitize_line(detail.size.as_deref().unwrap_or("Unknown"));
    let is_installed = app.selected_is_installed;
    let update_available = app.selected_update_available;

    let shots_constraint = if app.selected_screenshots.is_empty() {
        Constraint::Length(3)
    } else {
        Constraint::Percentage(60)
    };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(8),
            shots_constraint,
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(area);

    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(12), Constraint::Min(0)])
        .split(rows[0]);

    render_icon_slot(
        frame,
        top_cols[0],
        app.font_size,
        app.selected_icon.as_mut(),
        &name,
    );

    let badge = if is_installed {
        Span::styled(
            " ✓ Installed ",
            Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" ✗ Not installed ", Style::default().fg(RED))
    };

    let mut dev_spans = vec![
        Span::styled("  Dev:     ", Style::default().fg(MUTED)),
        Span::styled(dev, Style::default().fg(FG)),
    ];
    if let Some(verified) = detail.verification.as_ref().and_then(|v| v.label()) {
        dev_spans.push(Span::styled(
            format!("  ✓ {}", sanitize_line(&verified)),
            Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
        ));
    }

    let meta = vec![
        Line::from(vec![
            Span::styled("  Name:    ", Style::default().fg(MUTED)),
            Span::styled(name, Style::default().fg(FG).add_modifier(Modifier::BOLD)),
            Span::raw("  "),
            badge,
        ]),
        meta_line("  ID:      ", id, Style::default().fg(ACCENT)),
        Line::from(dev_spans),
        meta_line("  Version: ", version, Style::default().fg(FG)),
        meta_line("  Size:    ", size, Style::default().fg(GREEN)),
        meta_line("  License: ", license, Style::default().fg(YELLOW)),
        meta_line(
            "  Summary: ",
            summary,
            Style::default().fg(MUTED).add_modifier(Modifier::ITALIC),
        ),
    ];

    frame.render_widget(Paragraph::new(meta), top_cols[1]);

    let shot_count = app.selected_screenshots.len();
    let shot_title = if shot_count > 1 {
        format!(
            " Screenshots {}/{}  ←/→ ",
            app.screenshot_index + 1,
            shot_count
        )
    } else {
        " Screenshots ".to_string()
    };

    let shots_block =
        surface_block(Style::default().fg(SURFACE2)).title(title_span(shot_title, ACCENT2));
    let shots_inner = shots_block.inner(rows[1]);
    frame.render_widget(shots_block, rows[1]);

    if let Some(shot) = app
        .selected_screenshots
        .get_mut(app.screenshot_index)
        .and_then(|slot| slot.as_mut())
    {
        let rect = centered_image_rect(shots_inner, app.font_size, shot.width, shot.height);
        render_image(frame, rect, &mut shot.proto);
    } else {
        let msg = if shot_count == 0 {
            "No screenshots"
        } else {
            "Loading..."
        };
        let row = Rect::new(
            shots_inner.x,
            shots_inner.y + shots_inner.height / 2,
            shots_inner.width,
            1,
        );
        frame.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(MUTED))
                .alignment(Alignment::Center),
            row,
        );
    }

    let paragraph = Paragraph::new(app.selected_about.as_str())
        .style(Style::default().fg(MUTED))
        .wrap(Wrap { trim: true });

    let desc_inner = Block::default().borders(Borders::TOP).inner(rows[2]);
    let max_scroll = wrapped_line_count(&app.selected_about, desc_inner.width as usize)
        .saturating_sub(desc_inner.height as usize)
        .min(u16::MAX as usize);
    app.about_scroll = app.about_scroll.min(max_scroll as u16);

    let desc_title = if max_scroll > 0 {
        " About (↑/↓) "
    } else {
        " About "
    };

    frame.render_widget(
        paragraph
            .block(
                Block::default()
                    .title(title_span(desc_title, MUTED))
                    .borders(Borders::TOP)
                    .border_style(Style::default().fg(SURFACE2)),
            )
            .scroll((app.about_scroll, 0)),
        rows[2],
    );

    let mut actions: Vec<Span> = Vec::new();
    if is_installed {
        actions.push(Span::styled(
            " [o] Open      ",
            Style::default().fg(Color::Black).bg(GREEN),
        ));
        if update_available {
            actions.push(Span::styled(
                " [u] Update    ",
                Style::default().fg(Color::Black).bg(YELLOW),
            ));
        }
        actions.push(Span::raw("  "));
        actions.push(Span::styled(
            " [d] Uninstall ",
            Style::default().fg(Color::Black).bg(RED),
        ));
    } else {
        actions.push(Span::styled(
            " [i] Install ",
            Style::default().fg(Color::Black).bg(ACCENT),
        ));
    }

    let elevated_count = app
        .selected_permissions
        .iter()
        .filter(|p| p.elevated)
        .count();
    actions.push(Span::raw("  "));
    if elevated_count > 0 {
        actions.push(Span::styled(
            format!(" [p] Permissions ({elevated_count}!) "),
            Style::default().fg(Color::Black).bg(YELLOW),
        ));
    } else {
        actions.push(Span::styled(
            " [p] Permissions ",
            Style::default().fg(FG).bg(SURFACE2),
        ));
    }

    let has_links = app
        .selected_detail
        .as_ref()
        .is_some_and(|d| d.urls.has_links());
    if has_links {
        actions.push(Span::raw("  "));
        actions.push(Span::styled(
            " [w] Links ",
            Style::default().fg(FG).bg(SURFACE2),
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(actions))
            .block(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(Style::default().fg(SURFACE2)),
            )
            .alignment(Alignment::Left),
        rows[3],
    );
}

fn draw_app_list(
    frame: &mut Frame,
    area: Rect,
    apps: &[FlatpakApp],
    selected: usize,
    title: String,
    empty: &str,
    icons: &mut IconContext,
) {
    let indent = " ".repeat(list_icon_cols(icons.font_size) as usize + 1);

    let items: Vec<ListItem> = if apps.is_empty() {
        vec![ListItem::new(Span::styled(empty, Style::default().fg(MUTED)))]
    } else {
        apps.iter()
            .enumerate()
            .map(|(i, a)| {
                let sel = i == selected;
                let name_s = sel_style(sel, ACCENT);
                let id_s = Style::default().fg(if sel { Color::Black } else { MUTED });
                let version = if a.version.is_empty() {
                    String::new()
                } else {
                    format!("v{}", sanitize_line(&a.version))
                };

                let name = sanitize_line(&a.name);
                let app_id = sanitize_line(&a.app_id);

                ListItem::new(vec![
                    Line::from(vec![
                        Span::raw(indent.as_str()),
                        Span::styled(format!(" {name} "), name_s),
                        Span::styled(version, id_s),
                    ]),
                    Line::from(vec![
                        Span::raw(indent.as_str()),
                        Span::styled(format!("  {app_id}"), id_s),
                    ]),
                    Line::from(""),
                ])
            })
            .collect()
    };

    let block = surface_block(Style::default().fg(ACCENT)).title(title_span(title, ACCENT));
    let inner = block.inner(area);
    let offset = render_list(
        frame,
        area,
        items,
        (!apps.is_empty()).then_some(selected),
        block,
    );

    if !apps.is_empty() {
        let rows: Vec<(&str, &str)> = apps
            .iter()
            .map(|a| (a.app_id.as_str(), a.name.as_str()))
            .collect();
        render_visible_icons(frame, inner, offset, &rows, icons);
    }
}

fn draw_files_view(frame: &mut Frame, area: Rect, app: &mut App) {
    let bundle_selected = matches!(
        app.file_entries.get(app.files_index),
        Some(FileEntry::Bundle { .. })
    );

    if bundle_selected {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(area);
        draw_files_list(frame, cols[0], app);
        draw_bundle_preview(frame, cols[1], app);
    } else {
        draw_files_list(frame, area, app);
    }
}

fn draw_files_list(frame: &mut Frame, area: Rect, app: &App) {
    let items: Vec<ListItem> = if app.file_entries.is_empty() {
        vec![ListItem::new(Span::styled(
            "  No .flatpak or .flatpakref files in this folder.",
            Style::default().fg(MUTED),
        ))]
    } else {
        app.file_entries
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let sel = i == app.files_index;
                let (label, detail, highlight) = match entry {
                    FileEntry::Dir { name, .. } => (
                        format!(" ▸ {}/", sanitize_line(name)),
                        String::new(),
                        ACCENT2,
                    ),
                    FileEntry::Bundle { name, size, .. } => (
                        format!(" {}", sanitize_line(name)),
                        format!("{:>10}", format_size(*size)),
                        ACCENT,
                    ),
                };
                let mut spans = vec![Span::styled(label, sel_style(sel, highlight))];
                if !detail.is_empty() {
                    spans.push(Span::styled(
                        detail,
                        Style::default().fg(if sel { Color::Black } else { MUTED }),
                    ));
                }
                ListItem::new(Line::from(spans))
            })
            .collect()
    };

    let path = sanitize_line(&app.files_dir.to_string_lossy());
    let block = surface_block(focused_border(app.focus == Focus::ResultList))
        .title(title_span(format!(" Files — {path} "), ACCENT));

    render_list(
        frame,
        area,
        items,
        (!app.file_entries.is_empty()).then_some(app.files_index),
        block,
    );
}

fn draw_bundle_preview(frame: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Focus::DetailPanel;
    let block =
        surface_block(focused_border(focused)).title(title_span(" Local Bundle ", ACCENT));

    let Some(preview) = app.bundle_preview.as_ref() else {
        let hint = if app.bundle_preview_path.is_some() {
            "Loading..."
        } else {
            "No details available"
        };
        frame.render_widget(
            Paragraph::new(hint)
                .block(block)
                .style(Style::default().fg(MUTED))
                .alignment(Alignment::Center),
            area,
        );
        return;
    };

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(8),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(inner);

    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(12), Constraint::Min(0)])
        .split(rows[0]);

    let name = sanitize_line(&preview.name);
    let app_id = sanitize_line(&preview.app_id);
    let mut meta = vec![
        meta_line(
            "  Name:    ",
            name.clone(),
            Style::default().fg(FG).add_modifier(Modifier::BOLD),
        ),
        meta_line("  ID:      ", app_id, Style::default().fg(ACCENT)),
    ];

    if let Some(dev) = preview.developer.as_deref() {
        meta.push(meta_line(
            "  Dev:     ",
            sanitize_line(dev),
            Style::default().fg(FG),
        ));
    }
    if let Some(version) = preview.version.as_deref() {
        meta.push(meta_line(
            "  Version: ",
            sanitize_line(version),
            Style::default().fg(FG),
        ));
    }
    if let Some(FileEntry::Bundle { size, .. }) = app.file_entries.get(app.files_index) {
        meta.push(meta_line(
            "  Size:    ",
            format_size(*size),
            Style::default().fg(GREEN),
        ));
    }
    if let Some(license) = preview.license.as_deref() {
        meta.push(meta_line(
            "  License: ",
            sanitize_line(license),
            Style::default().fg(YELLOW),
        ));
    }
    if let Some(summary) = preview.summary.as_deref() {
        meta.push(meta_line(
            "  Summary: ",
            sanitize_line(summary),
            Style::default().fg(MUTED).add_modifier(Modifier::ITALIC),
        ));
    }

    let description = preview
        .description
        .as_deref()
        .unwrap_or("No description available.")
        .to_string();

    render_icon_slot(
        frame,
        top_cols[0],
        app.font_size,
        app.bundle_preview_icon.as_mut(),
        &name,
    );

    frame.render_widget(Paragraph::new(meta), top_cols[1]);

    let desc_inner = Block::default().borders(Borders::TOP).inner(rows[1]);
    let max_scroll = wrapped_line_count(&description, desc_inner.width as usize)
        .saturating_sub(desc_inner.height as usize)
        .min(u16::MAX as usize);
    app.bundle_about_scroll = app.bundle_about_scroll.min(max_scroll as u16);

    let desc_title = if max_scroll > 0 {
        " About (Tab, ↑/↓) "
    } else {
        " About "
    };

    frame.render_widget(
        Paragraph::new(description)
            .style(Style::default().fg(MUTED))
            .wrap(Wrap { trim: true })
            .scroll((app.bundle_about_scroll, 0))
            .block(
                Block::default()
                    .title(title_span(desc_title, MUTED))
                    .borders(Borders::TOP)
                    .border_style(Style::default().fg(SURFACE2)),
            ),
        rows[1],
    );

    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            " [Enter] Install ",
            Style::default().fg(Color::Black).bg(ACCENT),
        )]))
        .block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(SURFACE2)),
        ),
        rows[2],
    );
}

fn draw_remotes_view(frame: &mut Frame, area: Rect, app: &App) {
    let items: Vec<ListItem> = if app.remotes.is_empty() {
        vec![ListItem::new(Span::styled(
            "  No remotes configured. Press f to add Flathub.",
            Style::default().fg(MUTED),
        ))]
    } else {
        app.remotes
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let sel = i == app.remotes_index;
                let name_s = sel_style(sel, ACCENT);
                let sub_s = Style::default().fg(if sel { Color::Black } else { MUTED });
                let scope_color = match r.scope {
                    Scope::User => GREEN,
                    Scope::System => YELLOW,
                };
                let mut first = vec![
                    Span::styled(format!(" {} ", sanitize_line(&r.name)), name_s),
                    Span::styled(
                        format!(" [{}]", r.scope.label()),
                        Style::default().fg(scope_color),
                    ),
                ];
                if r.disabled {
                    first.push(Span::styled(" [disabled]", Style::default().fg(RED)));
                }
                if !r.title.is_empty() && r.title != r.name {
                    first.push(Span::styled(format!("  {}", sanitize_line(&r.title)), sub_s));
                }
                ListItem::new(vec![
                    Line::from(first),
                    Line::from(Span::styled(
                        format!("  {}", sanitize_line(&r.url)),
                        sub_s,
                    )),
                    Line::from(""),
                ])
            })
            .collect()
    };

    let title = format!(" Remotes ({}) ", app.remotes.len());
    let block = surface_block(Style::default().fg(ACCENT)).title(title_span(title, ACCENT));
    render_list(
        frame,
        area,
        items,
        (!app.remotes.is_empty()).then_some(app.remotes_index),
        block,
    );
}

fn draw_permissions(frame: &mut Frame, area: Rect, app: &mut App) {
    let popup = centered_box(66, 70, area);
    frame.render_widget(Clear, popup);

    let title = format!(
        " Sandbox Permissions ({})  ↑/↓  Esc/p: Close ",
        app.selected_permissions.len()
    );
    let block = Block::default()
        .title(title_span(title, ACCENT))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT))
        .style(Style::default().bg(SURFACE));

    let inner = block.inner(popup);
    let lines: Vec<Line> = if app.selected_permissions.is_empty() {
        vec![Line::from(Span::styled(
            "  No sandbox permissions reported.",
            Style::default().fg(MUTED),
        ))]
    } else {
        app.selected_permissions
            .iter()
            .map(|p| {
                let (marker, marker_color, val_color) = if p.elevated {
                    (" ! ", YELLOW, YELLOW)
                } else {
                    (" · ", MUTED, FG)
                };
                Line::from(vec![
                    Span::styled(marker, Style::default().fg(marker_color).add_modifier(Modifier::BOLD)),
                    Span::styled(
                        format!("{:<14} ", sanitize_line(&p.category)),
                        Style::default().fg(MUTED),
                    ),
                    Span::styled(sanitize_line(&p.value), Style::default().fg(val_color)),
                ])
            })
            .collect()
    };

    let max_scroll = lines
        .len()
        .saturating_sub(inner.height as usize)
        .min(u16::MAX as usize) as u16;
    app.permissions_scroll = app.permissions_scroll.min(max_scroll);

    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .scroll((app.permissions_scroll, 0)),
        popup,
    );
}

fn draw_links(frame: &mut Frame, area: Rect, app: &App) {
    let Some(detail) = app.selected_detail.as_ref() else {
        return;
    };
    let links = detail.urls.links();
    let height = (links.len() as u16 + 4).clamp(6, 12);
    let popup = centered_rect(64, height, area);
    frame.render_widget(Clear, popup);

    let items: Vec<ListItem> = links
        .iter()
        .enumerate()
        .map(|(i, (label, url))| {
            let sel = i == app.links_index;
            ListItem::new(Line::from(vec![
                Span::styled(format!(" {:<12} ", label), sel_style(sel, ACCENT)),
                Span::styled(
                    format!(" {}", sanitize_line(url)),
                    Style::default().fg(if sel { FG } else { MUTED }),
                ),
            ]))
        })
        .collect();

    let block = Block::default()
        .title(title_span(" Project Links  Enter: Open  Esc/w: Close ", ACCENT))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(ACCENT))
        .style(Style::default().bg(SURFACE));

    render_list(
        frame,
        popup,
        items,
        (!links.is_empty()).then_some(app.links_index),
        block,
    );
}

fn draw_error_modal(frame: &mut Frame, area: Rect, msg: &str) {
    let popup = centered_box(70, 50, area);
    frame.render_widget(Clear, popup);

    let clean = strip_control_chars(msg);
    let block = Block::default()
        .title(title_span(" Error Details  Esc/E: Close ", RED))
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(RED))
        .style(Style::default().bg(SURFACE));

    frame.render_widget(
        Paragraph::new(clean)
            .block(block)
            .style(Style::default().fg(FG))
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn format_progress_bar(percent: u8) -> String {
    let filled = (percent.min(100) as usize) / 10;
    let empty = 10 - filled;
    format!("[{}{}] {:>3}%", "█".repeat(filled), "░".repeat(empty), percent.min(100))
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App) {
    let block = surface_block(Style::default().fg(SURFACE2));
    if let Status::Running(op) = &app.status {
        let label = match op {
            Operation::Install => "Installing",
            Operation::InstallLocal => "Installing bundle",
            Operation::Uninstall => "Uninstalling",
            Operation::CleanUnused => "Cleaning unused",
            Operation::Update => "Updating",
            Operation::UpdateAll => "Updating all apps",
            Operation::AddFlathub => "Adding Flathub",
            Operation::RemoveRemote => "Removing remote",
        };
        let mut spans = vec![Span::styled(
            format!(" {label}..."),
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )];
        if let Some(p) = app.op_progress.as_ref() {
            if let Some(pct) = p.percent {
                spans.push(Span::styled(
                    format!("  {}", format_progress_bar(pct)),
                    Style::default().fg(ACCENT2),
                ));
            }
            if !p.line.is_empty() {
                spans.push(Span::styled(
                    format!("  {}", sanitize_line(&p.line)),
                    Style::default().fg(MUTED),
                ));
            }
        }
        if app.op_cancel.is_some() {
            spans.push(Span::styled(
                "  [x] Cancel",
                Style::default().fg(RED).add_modifier(Modifier::BOLD),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
        return;
    }

    let (msg, style) = match &app.status {
        Status::Idle => {
            let msg = match app.view {
                View::Installed => {
                    " o: Open  d: Uninstall  c: Clean unused  r: Refresh  Enter: Detail  Esc: Back  q: Quit"
                }
                View::Updates => {
                    " a: Update all  u: Update selected  r: Refresh  Enter: Detail  Esc: Back  q: Quit"
                }
                View::Files => {
                    " Enter: Install  Tab: Scroll  Backspace: Parent  r: Refresh  s: Scope  Esc: Back  q: Quit"
                }
                View::Remotes => {
                    " f: Add Flathub  e: Enable/Disable  d: Remove  r: Refresh  s: Scope  Esc: Back  q: Quit"
                }
                View::Search => {
                    " /: Search  [/]: Feed  r: Refresh  s: Scope  I: Installed  U: Updates  F: Files  R: Remotes  q: Quit"
                }
            };
            (msg.into(), Style::default().fg(MUTED))
        }
        Status::Loading => (" Loading...".into(), Style::default().fg(YELLOW)),
        Status::Running(_) => unreachable!(),
        Status::Success(msg) => (format!(" ✓  {msg}"), Style::default().fg(GREEN)),
        Status::Error(msg) => {
            let first_line = msg.lines().next().unwrap_or(msg);
            let spans = vec![
                Span::styled(
                    format!(" ✗  {}", sanitize_line(first_line)),
                    Style::default().fg(RED),
                ),
                Span::styled(
                    "  [E] Details",
                    Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
                ),
            ];
            frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
            return;
        }
    };

    frame.render_widget(
        Paragraph::new(sanitize_line(&msg)).block(block).style(style),
        area,
    );
}

fn draw_confirm(frame: &mut Frame, area: Rect, app: &App, pending: &PendingOp) {
    let scope = pending.scope.label();
    let (title, color, question) = match pending.op {
        Operation::Install => ("Install", ACCENT, format!("Install this app ({scope})?")),
        Operation::InstallLocal => {
            let name = app
                .bundle_preview
                .as_ref()
                .map(|p| p.name.clone())
                .or_else(|| {
                    app.pending_bundle
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "this bundle".to_string());
            (
                "Install",
                ACCENT,
                format!("Install {} ({scope})?", sanitize_line(&name)),
            )
        }
        Operation::Uninstall => ("Uninstall", RED, "Uninstall this app?".to_string()),
        Operation::CleanUnused => (
            "Clean unused",
            YELLOW,
            format!("Remove unused runtimes & extensions ({scope})?"),
        ),
        Operation::Update => ("Update", GREEN, "Update this app?".to_string()),
        Operation::UpdateAll => (
            "Update all",
            GREEN,
            format!("Update all {} apps?", app.updates.len()),
        ),
        Operation::AddFlathub => (
            "Add Flathub",
            ACCENT,
            format!("Add Flathub remote ({scope})?"),
        ),
        Operation::RemoveRemote => {
            let name = pending.app_id.as_deref().unwrap_or("remote");
            (
                "Remove remote",
                RED,
                format!("Remove remote {} ({scope})?", sanitize_line(name)),
            )
        }
    };

    let height = if pending.op == Operation::Uninstall { 9 } else { 7 };
    let popup = centered_rect(54, height, area);
    frame.render_widget(Clear, popup);

    let mut lines = vec![Line::from(format!("  Confirm: {question}")), Line::from("")];
    if pending.op == Operation::Uninstall {
        let check = if pending.delete_data { "[x]" } else { "[ ]" };
        let check_color = if pending.delete_data { RED } else { MUTED };
        lines.push(Line::from(vec![
            Span::styled(format!("  {check} Delete app data (~/.var/app)"), Style::default().fg(check_color)),
            Span::styled("  [Space]", Style::default().fg(MUTED)),
        ]));
        lines.push(Line::from(""));
    }
    lines.push(Line::from("  [y] Yes    [n] No"));

    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .title(title_span(format!(" {title} "), color))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .border_style(Style::default().fg(color))
                    .style(Style::default().bg(SURFACE)),
            )
            .style(Style::default().fg(FG))
            .alignment(Alignment::Left),
        popup,
    );
}

fn centered_box(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let w = (area.width * percent_x / 100).max(20).min(area.width);
    let h = (area.height * percent_y / 100).max(8).min(area.height);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

fn focused_border(focused: bool) -> Style {
    if focused {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(MUTED)
    }
}

fn sel_style(selected: bool, highlight: Color) -> Style {
    if selected {
        Style::default()
            .fg(Color::Black)
            .bg(highlight)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(FG)
    }
}

fn title_span<'a>(text: impl Into<String>, color: Color) -> Line<'a> {
    Line::from(Span::styled(
        text.into(),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    ))
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let w = area.width * percent_x / 100;
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    Rect::new(x, y, w.min(area.width), height.min(area.height))
}

fn wrapped_line_count(text: &str, width: usize) -> usize {
    if width == 0 {
        return 0;
    }
    let mut count = 0;
    for logical in text.split('\n') {
        let mut current = 0usize;
        for word in logical.split(' ') {
            let word_len = word.chars().count();
            if current == 0 {
                current = word_len;
            } else if current + 1 + word_len <= width {
                current += 1 + word_len;
            } else {
                count += 1;
                current = word_len;
            }
            while current > width {
                count += 1;
                current -= width;
            }
        }
        count += 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_avoids_double_unescaping_and_strips_controls() {
        assert_eq!(strip_html("<p>A &amp;lt; B\x1b[31m</p>"), "A &lt; B[31m");
        assert_eq!(strip_html("<p>One</p><p>Two</p>"), "One\nTwo");
    }

    #[test]
    fn wrapped_line_count_matches_word_wrapping() {
        assert_eq!(wrapped_line_count("hello world", 5), 2);
        assert_eq!(wrapped_line_count("hello", 5), 1);
        assert_eq!(wrapped_line_count("hello", 3), 2);
        assert_eq!(wrapped_line_count("a\n\nb", 10), 3);
        assert_eq!(wrapped_line_count("", 10), 1);
        assert_eq!(wrapped_line_count("", 0), 0);
    }

    #[test]
    fn format_size_uses_readable_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GB");
    }

    #[test]
    fn centered_image_rect_centers_within_area() {
        let font = FontSize::new(8, 16);
        let area = Rect::new(0, 0, 40, 10);
        let rect = centered_image_rect(area, font, 1920, 1080);
        assert_eq!(rect.width, 35);
        assert_eq!(rect.height, 10);
        assert_eq!(rect.x, (40 - 35) / 2);
        assert_eq!(rect.y, 0);
    }
}
