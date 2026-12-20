//! The eframe app: renders the `ViewModel` and feeds input to the `AppHandle`.

use egui::{
    Align2, CentralPanel, Color32, Event, FontId, Id, Modifiers, Panel, Rect, RichText, ScrollArea,
    Sense, Stroke, TextStyle, Ui, ViewportCommand, vec2,
};
use sb_core::{
    Action, AppHandle, EntryKind, Input, Level, ListView, Modal, Pane, PickerItem, PlayState,
    ShelfRow, TreeRow, ViewModel,
};

use std::cell::Cell;
use std::rc::Rc;

use crate::Layout;
use crate::format;
use crate::input::{Route, fraction_at, route, wheel_seek};
use crate::waveform;

pub(crate) mod glyph {
    pub const EXPANDED: &str = "⏷";
    pub const COLLAPSED: &str = "⏵";
    pub const LOADING: &str = "…";
    pub const PLAYING: &str = "▶";
    pub const PAUSED: &str = "⏸";
    pub const STOPPED: &str = "⏹";
    pub const SHELF_BADGE: &str = "⏺";
    pub const MISSING: &str = "⚠";
    pub const LAST_USED: &str = "★";
    #[cfg(test)]
    pub const ALL: [&str; 9] = [
        EXPANDED,
        COLLAPSED,
        LOADING,
        PLAYING,
        PAUSED,
        STOPPED,
        SHELF_BADGE,
        MISSING,
        LAST_USED,
    ];
}

const WAVEFORM_MIN_HEIGHT: f32 = 48.0;
const INDENT: f32 = 16.0;
const BADGE_CHARS: usize = 12;

pub(crate) const WAVEFORM_ID: &str = "waveform";

pub(crate) fn row_id(pane: Pane, index: usize) -> Id {
    Id::unique((pane, index))
}

/// Scroll bookkeeping for one list pane, carried across frames.
#[derive(Default)]
pub(crate) struct ListScroll {
    /// The cursor last brought into view; a change triggers scrolling.
    followed: Option<usize>,
    offset: f32,
    viewport: f32,
}

impl ListScroll {
    fn target(&mut self, cursor: Option<usize>, pitch: f32) -> Option<f32> {
        if cursor == self.followed || self.viewport <= 0.0 {
            return None;
        }
        self.followed = cursor;
        keep_in_view(cursor?, pitch, self.offset, self.viewport)
    }

    pub(crate) fn rows_visible(&self, pitch: f32) -> usize {
        ((self.viewport / pitch).floor() as usize).max(1)
    }
}

/// The scroll offset that makes row `cursor` fully visible, or `None` if it already is.
pub(crate) fn keep_in_view(cursor: usize, pitch: f32, offset: f32, viewport: f32) -> Option<f32> {
    let top = cursor as f32 * pitch;
    let bottom = top + pitch;
    // A row taller than the viewport aligns its top.
    let target = if top < offset {
        top
    } else if bottom > offset + viewport {
        (bottom - viewport).min(top)
    } else {
        offset
    };
    (target != offset).then_some(target)
}

pub(crate) struct Frontend {
    pub(crate) app: Box<dyn AppHandle>,
    /// Shared with `run`, which hands the final value to the caller after the window closes.
    pub(crate) layout: Rc<Cell<Layout>>,
    modifiers: Modifiers,
    pub(crate) tree: ListScroll,
    shelves: ListScroll,
    page_size: Option<usize>,
    /// The last fraction sent while the pointer is held on the waveform.
    scrub: Option<f32>,
}

impl Frontend {
    pub(crate) fn new(app: Box<dyn AppHandle>, layout: Rc<Cell<Layout>>) -> Self {
        Self {
            app,
            layout,
            modifiers: Modifiers::NONE,
            tree: ListScroll::default(),
            shelves: ListScroll::default(),
            page_size: None,
            scrub: None,
        }
    }

    /// Removes keyboard events before egui sees them and dispatches their translation. Runs
    /// event by event so that text typed right after `s` already lands in the picker.
    pub(crate) fn take_keyboard(&mut self, events: &mut Vec<Event>) {
        events.retain(|event| {
            match event {
                Event::ModifiersChanged(m) | Event::Key { modifiers: m, .. } => {
                    self.modifiers = *m;
                }
                _ => {}
            }
            let text_mode = matches!(self.app.view().modal, Some(Modal::ShelfPicker { .. }));
            match route(event, self.modifiers, text_mode) {
                Route::Egui => true,
                Route::Core(inputs) => {
                    inputs.into_iter().for_each(|i| self.app.dispatch(i));
                    false
                }
            }
        });
    }

    /// Runs once per pass before `show`. A window closed by the platform becomes
    /// `Action::Quit`, so the core saves its settings before the process exits.
    pub(crate) fn logic(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.app.should_quit() {
            self.app.dispatch(Input::Action(Action::Quit));
        }
        self.app.tick();
    }

    pub(crate) fn show(&mut self, ui: &mut Ui) {
        let mut out = Vec::new();
        let view = self.app.view();
        let animating = view.animating;

        Panel::bottom("status").show(ui, |ui| status_line(ui, view));
        // Side panels default to a 2 px vertical margin; the central panel uses 8 px all round.
        let transport_height = Panel::bottom("transport")
            .frame(egui::Frame::central_panel(ui.style()))
            .resizable(true)
            .default_size(self.layout.get().waveform_pane_height)
            .size_range(Layout::WAVEFORM_PANE_HEIGHTS)
            .show(ui, |ui| transport(ui, view, &mut self.scrub, &mut out))
            .response
            .rect
            .height();
        self.layout.set(Layout {
            waveform_pane_height: transport_height.round(),
        });
        Panel::right("shelves")
            .frame(egui::Frame::central_panel(ui.style()))
            .default_size(300.0)
            .show(ui, |ui| shelves_pane(ui, view, &mut self.shelves, &mut out));
        let pitch = CentralPanel::default()
            .show(ui, |ui| tree_pane(ui, view, &mut self.tree, &mut out))
            .inner;
        modals(ui, view);

        let page = self.tree.rows_visible(pitch);
        if self.tree.viewport > 0.0 && self.page_size != Some(page) {
            self.page_size = Some(page);
            out.push(Input::Action(Action::SetPageSize(page)));
        }

        let ctx = ui.ctx().clone();
        if !out.is_empty() {
            out.into_iter().for_each(|i| self.app.dispatch(i));
            ctx.request_repaint();
        }
        if animating {
            ctx.request_repaint();
        }
        if self.app.should_quit() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl eframe::App for Frontend {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.take_keyboard(&mut raw_input.events);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.logic(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

fn pane_frame(ui: &Ui, focused: bool) -> egui::Frame {
    let visuals = ui.visuals();
    let stroke = if focused {
        Stroke::new(1.5, visuals.selection.bg_fill)
    } else {
        Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color)
    };
    egui::Frame::group(ui.style()).stroke(stroke)
}

/// Draws a virtualised list and returns its row pitch. Clicks become `SelectRow`, double-clicks
/// `Activate`.
fn list<T>(
    ui: &mut Ui,
    pane: Pane,
    rows: &ListView<T>,
    focused: bool,
    scroll: &mut ListScroll,
    out: &mut Vec<Input>,
    paint_row: impl Fn(&Ui, Rect, &T, Color32),
) -> f32 {
    let pitch = ui.text_style_height(&TextStyle::Body) + 4.0;
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut area = ScrollArea::vertical().id_salt(pane).auto_shrink(false);
    if let Some(offset) = scroll.target(rows.cursor, pitch) {
        area = area.vertical_scroll_offset(offset);
    }
    let output = area.show_rows(ui, pitch, rows.rows.len(), |ui, range| {
        for index in range {
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), pitch), Sense::hover());
            let response = ui.interact(rect, row_id(pane, index), Sense::click());
            let visuals = ui.visuals();
            let mut color = visuals.text_color();
            if rows.cursor == Some(index) {
                let fill = if focused {
                    color = visuals.selection.stroke.color;
                    visuals.selection.bg_fill
                } else {
                    visuals.widgets.inactive.weak_bg_fill
                };
                ui.painter().rect_filled(rect, 2.0, fill);
            }
            paint_row(ui, rect, &rows.rows[index], color);
            if response.double_clicked() {
                out.push(Input::Action(Action::Activate));
            } else if response.clicked() {
                out.push(Input::Action(Action::SelectRow { pane, index }));
            }
        }
    });
    scroll.offset = output.state.clamped_offset().y;
    scroll.viewport = output.inner_rect.height();
    pitch
}

fn tree_pane(ui: &mut Ui, view: &ViewModel, scroll: &mut ListScroll, out: &mut Vec<Input>) -> f32 {
    let focused = view.focus == Pane::Tree;
    pane_frame(ui, focused)
        .show(ui, |ui| {
            ui.label(RichText::new(format!("root: {}", view.root.display())).strong());
            if view.tree.rows.is_empty() {
                ui.weak("No directories or audio files here.");
            }
            list(
                ui,
                Pane::Tree,
                &view.tree,
                focused,
                scroll,
                out,
                paint_tree_row,
            )
        })
        .inner
}

fn paint_tree_row(ui: &Ui, rect: Rect, row: &TreeRow, color: Color32) {
    let font = TextStyle::Body.resolve(ui.style());
    let left = rect.left() + 4.0 + INDENT * f32::from(row.depth);
    let marker = match (row.kind, row.expanded) {
        (EntryKind::Dir, true) => glyph::EXPANDED,
        (EntryKind::Dir, false) => glyph::COLLAPSED,
        (EntryKind::File, _) => "",
    };
    let painter = ui.painter_at(rect);
    painter.text(
        egui::pos2(left, rect.center().y),
        Align2::LEFT_CENTER,
        marker,
        font.clone(),
        color,
    );
    let name = painter.text(
        egui::pos2(left + INDENT, rect.center().y),
        Align2::LEFT_CENTER,
        &row.name,
        font.clone(),
        color,
    );
    if row.loading {
        painter.text(
            egui::pos2(name.right() + 8.0, rect.center().y),
            Align2::LEFT_CENTER,
            format!("{} loading", glyph::LOADING),
            font.clone(),
            ui.visuals().weak_text_color(),
        );
    }
    if !row.shelves.is_empty() {
        let badges = row
            .shelves
            .iter()
            .map(|s| {
                format!(
                    "{}{}",
                    glyph::SHELF_BADGE,
                    format::abbreviate(s, BADGE_CHARS)
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        painter.text(
            egui::pos2(rect.right() - 6.0, rect.center().y),
            Align2::RIGHT_CENTER,
            badges,
            FontId::proportional(font.size * 0.85),
            ui.visuals().hyperlink_color,
        );
    }
}

fn shelves_pane(ui: &mut Ui, view: &ViewModel, scroll: &mut ListScroll, out: &mut Vec<Input>) {
    let focused = view.focus == Pane::Shelves;
    pane_frame(ui, focused).show(ui, |ui| {
        ui.label(RichText::new("SHELVES").strong());
        if view.shelves.rows.is_empty() {
            ui.weak("No shelves yet. Press s on a file to create one.");
        }
        list(
            ui,
            Pane::Shelves,
            &view.shelves,
            focused,
            scroll,
            out,
            paint_shelf_row,
        );
    });
}

fn paint_shelf_row(ui: &Ui, rect: Rect, row: &ShelfRow, color: Color32) {
    let font = TextStyle::Body.resolve(ui.style());
    let painter = ui.painter_at(rect);
    let y = rect.center().y;
    match row {
        ShelfRow::Shelf {
            name,
            count,
            expanded,
            last_used,
        } => {
            let marker = if *expanded {
                glyph::EXPANDED
            } else {
                glyph::COLLAPSED
            };
            let last = if *last_used {
                format!(" {}", glyph::LAST_USED)
            } else {
                String::new()
            };
            painter.text(
                egui::pos2(rect.left() + 4.0, y),
                Align2::LEFT_CENTER,
                format!("{marker} {name}{last}"),
                font.clone(),
                color,
            );
            painter.text(
                egui::pos2(rect.right() - 6.0, y),
                Align2::RIGHT_CENTER,
                format!("({count})"),
                font,
                color,
            );
        }
        ShelfRow::Member { name, missing } => {
            let (text, color) = if *missing {
                (
                    format!("{} {name} missing", glyph::MISSING),
                    ui.visuals().warn_fg_color,
                )
            } else {
                (name.clone(), color)
            };
            painter.text(
                egui::pos2(rect.left() + 4.0 + 2.0 * INDENT, y),
                Align2::LEFT_CENTER,
                text,
                font,
                color,
            );
        }
    }
}

fn transport(ui: &mut Ui, view: &ViewModel, scrub: &mut Option<f32>, out: &mut Vec<Input>) {
    ui.horizontal(|ui| {
        match &view.now_playing {
            Some(np) => {
                ui.label(RichText::new(&np.name).strong());
                ui.monospace(format::position(np));
                ui.label(match np.state {
                    PlayState::Playing => glyph::PLAYING,
                    PlayState::Paused => glyph::PAUSED,
                    PlayState::Stopped => glyph::STOPPED,
                });
                if let Some(props) = &np.properties {
                    ui.label(format::properties(props));
                }
            }
            None => {
                ui.weak("nothing loaded");
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            flag(ui, "autoplay", view.autoplay);
            flag(ui, "loop", view.looping);
        });
    });

    let height = ui.available_height().max(WAVEFORM_MIN_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let response = ui.interact(rect, Id::unique(WAVEFORM_ID), Sense::click_and_drag());
    let np = view.now_playing.as_ref();

    if response.is_pointer_button_down_on()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let f = fraction_at(pos.x, rect.left(), rect.width());
        if *scrub != Some(f) {
            *scrub = Some(f);
            out.push(Input::Action(Action::SeekToFraction(f)));
        }
    } else {
        *scrub = None;
    }
    if response.contains_pointer() {
        ui.input(|i| {
            out.extend(i.events.iter().filter_map(|e| match e {
                Event::MouseWheel { unit, delta, .. } => {
                    wheel_seek(*unit, *delta, rect.width()).map(Input::Action)
                }
                _ => None,
            }));
        });
    }

    let visuals = ui.visuals();
    let colors = waveform::Colors {
        wave: visuals.selection.bg_fill,
        playhead: visuals.strong_text_color(),
        background: visuals.extreme_bg_color,
        text: visuals.weak_text_color(),
        font: TextStyle::Body.resolve(ui.style()),
    };
    let peaks = np
        .and_then(|np| np.peaks.as_deref())
        .map(|p| &p.buckets[..]);
    let progress = np.and_then(format::progress);
    if np.is_some() {
        waveform::paint(ui.painter(), rect, peaks, progress, &colors);
    } else {
        ui.painter().rect_filled(rect, 2.0, colors.background);
    }
}

fn flag(ui: &mut Ui, name: &str, on: bool) {
    let text = RichText::new(format!("{name} {}", if on { "on" } else { "off" }));
    if on {
        ui.label(text.strong());
    } else {
        ui.label(text.weak());
    }
}

fn status_line(ui: &mut Ui, view: &ViewModel) {
    let Some(status) = &view.status else {
        ui.label("");
        return;
    };
    let visuals = ui.visuals();
    let color = match status.level {
        Level::Info => visuals.text_color(),
        Level::Warn => visuals.warn_fg_color,
        Level::Error => visuals.error_fg_color,
    };
    ui.label(RichText::new(&status.text).color(color));
}

fn modals(ui: &Ui, view: &ViewModel) {
    let ctx = ui.ctx();
    match &view.modal {
        Some(Modal::ShelfPicker {
            filter,
            items,
            selected,
        }) => {
            egui::Modal::new(Id::unique("shelf-picker")).show(ctx, |ui| {
                picker(ui, filter, items, *selected);
            });
        }
        Some(Modal::Confirm { text, yes, no }) => {
            egui::Modal::new(Id::unique("confirm")).show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.label(RichText::new(text).strong());
                ui.horizontal(|ui| {
                    ui.monospace(yes);
                    ui.label("yes");
                    ui.add_space(16.0);
                    ui.monospace(no);
                    ui.label("no");
                });
            });
        }
        None => {}
    }
    if let Some(rows) = &view.help {
        egui::Modal::new(Id::unique("help")).show(ctx, |ui| {
            ui.label(RichText::new("Keys").strong());
            egui::Grid::new("help-grid")
                .num_columns(2)
                .spacing(vec2(16.0, 4.0))
                .show(ui, |ui| {
                    for (keys, description) in rows {
                        ui.monospace(keys);
                        ui.label(description);
                        ui.end_row();
                    }
                });
        });
    }
}

fn picker(ui: &mut Ui, filter: &str, items: &[PickerItem], selected: usize) {
    ui.set_min_width(320.0);
    ui.label(RichText::new("Add to shelf").strong());
    ui.monospace(format!("> {filter}_"));
    ui.separator();
    let visuals = ui.visuals().clone();
    for (index, item) in items.iter().enumerate() {
        let text = match item {
            // Ctrl+N picks from the unfiltered list, which is what is shown while the filter is empty.
            PickerItem::Shelf { name, count } if filter.is_empty() && index < 9 => {
                format!("{}  {name} ({count})", index + 1)
            }
            PickerItem::Shelf { name, count } => format!("{name} ({count})"),
            PickerItem::NewShelf { name } => format!("+ New shelf \"{name}\""),
        };
        let mut text = RichText::new(text);
        if index == selected {
            text = text
                .background_color(visuals.selection.bg_fill)
                .color(visuals.selection.stroke.color);
        }
        ui.add(egui::Label::new(text).selectable(false));
    }
    if items.is_empty() {
        ui.weak("Type a name to create a shelf.");
    }
}

#[cfg(test)]
mod tests;
