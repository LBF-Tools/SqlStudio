//! Editing in the grid. Changes are only remembered here and shown in color;
//! sending them is up to the row editor.

use super::*;
use edit::{Changes, Table, Values, check};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Editor, EditorState};

/// Values longer than this get a window of their own.
const LONG: usize = 300;
/// Cells that one command may change.
const MOST: u64 = 100_000;
/// Steps that can be undone.
const STEPS: usize = 200;

pub(super) struct Edits {
    pub table: Arc<Table>,
    pub changes: Rc<Changes>,
    undo: Vec<Rc<Changes>>,
    redo: Vec<Rc<Changes>>,
    pub input: Option<CellInput>,
    /// A single value that was copied here, so that pasting it keeps its lines.
    copied: Option<String>,
}

pub(super) struct CellInput {
    pub at: Place,
    pub input: Entity<InputState>,
    /// What it began with, if that was the value of the cell.
    before: Option<String>,
    pub wrong: Option<String>,
    _events: Subscription,
}

/// What a row in the grid stands for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Line {
    /// A row of the result set.
    Stored(u64),
    /// A new row, not sent yet.
    Added(usize),
    /// The empty row at the end that becomes a new one.
    Blank,
}

/// How a cell looks because of the changes.
pub(super) enum Look {
    /// As it was read.
    Stored,
    Value,
    Null,
    /// What will happen to a cell without a value.
    Hint(&'static str),
}

/// The changes as one frame needs them.
#[derive(Clone)]
pub(super) struct Overlay {
    table: Arc<Table>,
    changes: Rc<Changes>,
}

pub(super) fn line(view: &View, changes: &Changes, shown: u64) -> Line {
    match shown.checked_sub(view.rows()) {
        None => Line::Stored(view.row(shown)),
        Some(n) if (n as usize) < changes.added.len() => Line::Added(n as usize),
        Some(_) => Line::Blank,
    }
}

impl Overlay {
    pub fn line(&self, view: &View, shown: u64) -> Line {
        line(view, &self.changes, shown)
    }

    /// The text for a cell goes to `out`.
    pub fn cell(&self, l: Line, column: usize, out: &mut String) -> Look {
        let values = match l {
            Line::Stored(r) => match self.changes.updated.get(&r) {
                Some(v) => v,
                None => return Look::Stored,
            },
            Line::Added(i) => &self.changes.added[i],
            Line::Blank => return Look::Hint(""),
        };
        match values.get(&column) {
            Some(Some(v)) => {
                out.clear();
                out.push_str(&v[..v.floor_char_boundary(CELL_TEXT)]);
                Look::Value
            }
            Some(None) => Look::Null,
            None if matches!(l, Line::Stored(_)) => Look::Stored,
            None => {
                let f = &self.table.fields[column];
                Look::Hint(match (f.automatic, f.default, f.nullable) {
                    (true, ..) => "(automatic)",
                    (_, true, _) => "(default)",
                    (_, _, true) => "NULL",
                    _ => "(needs a value)",
                })
            }
        }
    }

    pub fn is_deleted(&self, l: Line) -> bool {
        matches!(l, Line::Stored(r) if self.changes.deleted.contains(&r))
    }

    /// Whether this cell of a stored row has a new value.
    pub fn is_changed(&self, l: Line, column: usize) -> bool {
        matches!(l, Line::Stored(r) if self.changes.updated.get(&r).is_some_and(|v| v.contains_key(&column)))
    }

    pub fn is_automatic(&self, column: usize) -> bool {
        self.table.fields[column].automatic
    }
}

impl Grid {
    /// Makes the rows editable. `changes` belong to this result set.
    pub fn edit(&mut self, table: Arc<Table>, changes: Changes, cx: &mut Context<Self>) {
        self.edits = Some(Edits { table, changes: Rc::new(changes), undo: vec![], redo: vec![], input: None, copied: None });
        cx.notify();
    }

    pub fn changes(&self) -> Option<&Changes> {
        self.edits.as_ref().map(|e| &*e.changes)
    }

    pub fn discard(&mut self, cx: &mut Context<Self>) {
        self.change(cx, |c, _| *c = Changes::default());
    }

    pub(super) fn overlay(&self) -> Option<Overlay> {
        self.edits.as_ref().map(|e| Overlay { table: e.table.clone(), changes: e.changes.clone() })
    }

    pub(super) fn can_edit(&self) -> bool {
        self.edits.as_ref().is_some_and(|e| e.table.read_only().is_none())
    }

    /// Rows on the screen: those that were read, the new ones and an empty one.
    pub(crate) fn shown_rows(&self) -> u64 {
        let more = match &self.edits {
            Some(e) if self.can_edit() && e.table.may_insert => e.changes.added.len() as u64 + 1,
            _ => 0,
        };
        self.view.rows() + more
    }

    fn line(&self, shown: u64) -> Line {
        match &self.edits {
            Some(e) => line(&self.view, &e.changes, shown),
            None => Line::Stored(self.view.row(shown)),
        }
    }

    fn note(text: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(GridEvent::Note(text.into()));
    }

    /// Makes one change that can be undone as a whole.
    fn change(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Changes, &ResultSet)) {
        let set = self.set.clone();
        let Some(e) = &mut self.edits else { return };
        let mut new = (*e.changes).clone();
        f(&mut new, &set);
        if new == *e.changes {
            return;
        }
        e.undo.push(std::mem::replace(&mut e.changes, Rc::new(new)));
        if e.undo.len() > STEPS {
            e.undo.remove(0);
        }
        e.redo.clear();
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        // New rows may be gone, and the selection with them.
        let last = self.shown_rows().saturating_sub(1);
        self.head.0 = self.head.0.min(last);
        if let Some(a) = &mut self.anchor {
            a.0 = a.0.min(last);
        }
        self.selected(cx);
        cx.emit(GridEvent::Edited);
        cx.notify();
    }

    pub(super) fn undo(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(e) = &mut self.edits else { return };
        let (from, to) = if back { (&mut e.undo, &mut e.redo) } else { (&mut e.redo, &mut e.undo) };
        let Some(c) = from.pop() else { return };
        to.push(std::mem::replace(&mut e.changes, c));
        self.changed(cx);
    }

    /// The value of a cell with the changes.
    pub(super) fn now(&self, at: Place) -> std::io::Result<Option<String>> {
        let l = self.line(at.0);
        let Some(e) = &self.edits else { return self.view.full_text(at.0, at.1) };
        let new = match l {
            Line::Stored(r) => e.changes.updated.get(&r).and_then(|v| v.get(&at.1)),
            Line::Added(i) => return Ok(e.changes.added[i].get(&at.1).cloned().flatten()),
            Line::Blank => return Ok(None),
        };
        match new {
            Some(v) => Ok(v.clone()),
            None => self.view.full_text(at.0, at.1),
        }
    }

    /// Why a cell cannot be edited, if that is so.
    fn locked(&self, at: Place) -> Option<String> {
        let e = self.edits.as_ref()?;
        if let Some(why) = e.table.locked(at.1, &self.set.columns()[at.1]) {
            return Some(why.into());
        }
        if let Some(why) = e.table.forbidden(at.1, !matches!(self.line(at.0), Line::Stored(_))) {
            return Some(why.into());
        }
        matches!(self.line(at.0), Line::Stored(r) if e.changes.deleted.contains(&r))
            .then(|| "This row will be deleted. Ctrl+Delete takes that back.".into())
    }

    fn store(&mut self, at: Place, value: Option<String>, cx: &mut Context<Self>) {
        let l = self.line(at.0);
        self.change(cx, |c, set| put(c, set, l, at.1, value));
    }

    // ---- One cell ----------------------------------------------------------------

    /// Opens the selected cell. `typed` replaces what is in it.
    pub(super) fn open_cell(&mut self, typed: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.head;
        if self.anchor.is_none() || self.edits.is_none() || at.0 >= self.shown_rows() || !self.commit(cx) {
            return;
        }
        if let Some(why) = self.locked(at) {
            Self::note(why, cx);
            return;
        }
        let before = match self.now(at) {
            Ok(v) => v,
            Err(e) => return cx.emit(GridEvent::Failed(format!("The value could not be read: {e}"))),
        };
        if typed.is_none() && before.as_ref().is_some_and(|b| b.len() > LONG || b.contains(['\n', '\r', '\t'])) {
            return self.open_window(window, cx);
        }
        self.anchor = Some(at);
        self.reveal(at);
        let text = typed.clone().unwrap_or_else(|| before.clone().unwrap_or_default());
        let input = cx.new(|cx| {
            let mut i = InputState::new(window, cx).default_value(text.clone());
            i.set_placeholder(if before.is_none() && typed.is_none() { "NULL" } else { "" }, window, cx);
            i
        });
        input.update(cx, |i, cx| {
            i.focus(window, cx);
            i.set_selected_range(if typed.is_some() { text.len()..text.len() } else { 0..text.len() }, cx);
        });
        let events = cx.subscribe_in(&input, window, |g: &mut Self, _, e: &InputEvent, window, cx| match e {
            InputEvent::PressEnter { .. } => g.commit_and_go(1, 0, window, cx),
            InputEvent::Blur => {
                g.commit(cx);
            }
            InputEvent::Change => {
                if let Some(i) = g.edits.as_mut().and_then(|e| e.input.as_mut()) {
                    i.wrong = None;
                    cx.notify();
                }
            }
            InputEvent::Focus => {}
        });
        if let Some(e) = &mut self.edits {
            e.input = Some(CellInput { at, input, before: if typed.is_none() { before } else { None }, wrong: None, _events: events });
        }
        cx.notify();
    }

    /// Takes over what was typed. Returns false if it cannot be stored; then the
    /// cell stays open and says why.
    pub fn commit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(i) = self.edits.as_mut().and_then(|e| e.input.take()) else { return true };
        let (text, at) = (i.input.read(cx).value().to_string(), i.at);
        // Nothing was typed, so an empty text for NULL stays NULL.
        let untouched = !i.input.read(cx).is_dirty_since(i.before.as_deref().unwrap_or(""));
        if untouched && (i.before.is_some() || text.is_empty()) {
            cx.notify();
            return true;
        }
        match check(&self.set.columns()[at.1], &text) {
            Ok(v) => {
                self.store(at, Some(v), cx);
                true
            }
            Err(why) => {
                if let Some(e) = &mut self.edits {
                    e.input = Some(CellInput { wrong: Some(why), ..i });
                }
                cx.notify();
                false
            }
        }
    }

    fn commit_and_go(&mut self, down: i64, right: i64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.commit(cx) {
            return;
        }
        let columns = self.set.columns().len() as i64;
        let (mut r, mut c) = (self.head.0 as i64 + down, self.head.1 as i64 + right);
        if c >= columns {
            (r, c) = (r + 1, 0);
        } else if c < 0 {
            (r, c) = (r - 1, columns - 1);
        }
        let to = (r.clamp(0, self.shown_rows() as i64 - 1) as u64, c.clamp(0, columns - 1) as usize);
        (self.anchor, self.head) = (Some(to), to);
        self.reveal(to);
        self.focus(window, cx);
        self.selected(cx);
        cx.notify();
    }

    fn cancel_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(e) = &mut self.edits {
            e.input = None;
        }
        self.focus(window, cx);
        cx.notify();
    }

    /// The input over the cell that is open.
    pub(super) fn cell_input(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let i = self.edits.as_ref()?.input.as_ref()?;
        let (row, column) = i.at;
        let (w, h) = self.room();
        let y = HEAD + (row as f64 - self.row as f64) as f32 * ROW - self.offset;
        let x = (self.edges[column] - self.x) as f32;
        let wide = ((self.edges[column + 1] - self.edges[column]) as f32).max(140.0).min(w.max(140.0));
        // Scrolled away. It stays open, and comes back with its row.
        if y < HEAD - ROW || y > HEAD + h {
            return None;
        }
        let t = cx.theme();
        let wrong = i.wrong.clone().map(|text| {
            div()
                .px_2()
                .py_1()
                .text_xs()
                .max_w(px(360.0))
                .bg(t.popover)
                .text_color(t.danger)
                .border_1()
                .border_color(t.danger)
                .rounded(t.radius)
                .shadow_md()
                .child(text)
        });
        let input = div()
            .w(px(wide))
            .bg(t.background)
            .border_2()
            .border_color(if i.wrong.is_some() { t.danger } else { t.ring })
            .child(Input::new(&i.input).small().bordered(false));
        let all = div()
            .absolute()
            .left(px((self.gutter() + x).min(self.gutter() + w - wide).max(self.gutter())))
            .top(px(y - 4.0))
            .key_context("GridCell")
            .debug_selector(|| "cell-input".into())
            .on_action(cx.listener(|g, _: &gpui_kit::base::input::Escape, window, cx| g.cancel_cell(window, cx)))
            // Tab belongs to the snippets of the SQL editor. Here it goes on.
            .on_action(cx.listener(|g, _: &crate::commands::ExpandSnippet, window, cx| g.commit_and_go(0, 1, window, cx)))
            .capture_action(cx.listener(|g, _: &gpui_kit::base::input::OutdentInline, window, cx| {
                cx.stop_propagation();
                g.commit_and_go(0, -1, window, cx);
            }))
            // The cells below must not see these clicks.
            .occlude()
            .child(input)
            .children(wrong);
        Some(all.into_any_element())
    }

    /// Edits a long value, or one with several lines, in a window.
    pub(super) fn open_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.head;
        if self.anchor.is_none() || self.edits.is_none() || at.0 >= self.shown_rows() || !self.commit(cx) {
            return;
        }
        if let Some(why) = self.locked(at) {
            Self::note(why, cx);
            return;
        }
        let before = match self.now(at) {
            Ok(v) => v.unwrap_or_default(),
            Err(e) => return cx.emit(GridEvent::Failed(format!("The value could not be read: {e}"))),
        };
        const LARGEST: usize = 5 << 20;
        if before.len() > LARGEST {
            return Self::note("This value is too long to edit here. Use an UPDATE for it.", cx);
        }
        // The editor has only simple line breaks. Others come back afterwards.
        let windows = before.contains("\r\n");
        let shown = before.replace("\r\n", "\n");
        let editor = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true).default_value(shown.clone()));
        editor.update(cx, |e, cx| e.focus(window, cx));
        let column = self.set.columns()[at.1].clone();
        let (me, l) = (cx.entity().downgrade(), self.line(at.0));
        window.open_dialog(cx, move |d, window, _| {
            let height = window.viewport_size().height * 0.6;
            let (me, editor, shown, e2, column) = (me.clone(), editor.clone(), shown.clone(), editor.clone(), column.clone());
            let title = format!("{} ({})", column.name, column.type_name);
            let set = Button::new("cell-set").debug_selector(|| "cell-set".into()).label("Set").primary().on_click(move |_, window, cx| {
                let mut text = e2.read(cx).text().to_string();
                if text == shown {
                    window.close_dialog(cx);
                    return;
                }
                if windows {
                    text = text.replace('\n', "\r\n");
                }
                match check(&column, &text) {
                    Ok(v) => {
                        window.close_dialog(cx);
                        let _ = me.update(cx, |g, cx| {
                            g.change(cx, |c, set| put(c, set, l, at.1, Some(v)));
                            g.focus(window, cx);
                        });
                    }
                    Err(why) => crate::ask::notice(why, true, window, cx),
                }
            });
            let cancel = Button::new("cell-cancel").label("Cancel").ghost().on_click(|_, window, cx| window.close_dialog(cx));
            d.title(title)
                .w(px(800.0))
                .child(div().h(height).child(Editor::new(&editor).h(relative(1.0)).font_family("Consolas").text_size(px(13.0))))
                .footer(div().flex().justify_end().gap_2().child(cancel).child(set))
        });
    }

    // ---- Many cells and rows --------------------------------------------------------

    /// The selected cells, if they are not too many to change.
    fn block(&self, cx: &mut Context<Self>) -> Option<Area> {
        let a = self.selection()?;
        if (a.rows.end() - a.rows.start() + 1) * (a.columns.end() - a.columns.start() + 1) as u64 > MOST {
            Self::note("These are too many cells to change at once. Use an UPDATE for them.", cx);
            return None;
        }
        Some(a)
    }

    pub(super) fn set_null(&mut self, cx: &mut Context<Self>) {
        // While a cell is open, it is about that one.
        if let Some(e) = &mut self.edits {
            e.input = None;
        }
        let Some(a) = self.block(cx).filter(|_| self.can_edit()) else { return };
        let Some(table) = self.edits.as_ref().map(|e| e.table.clone()) else { return };
        for c in a.columns.clone() {
            // Rows that are there come first, new ones last.
            if let Some(why) = self.locked((*a.rows.start(), c)).or_else(|| self.locked((*a.rows.end(), c))) {
                return Self::note(why, cx);
            }
            if !table.fields[c].nullable {
                return Self::note(format!("{} does not allow NULL.", table.fields[c].name), cx);
            }
        }
        let lines: Vec<Line> = a.rows.clone().map(|r| self.line(r)).collect();
        self.change(cx, |ch, set| {
            for l in lines {
                a.columns.clone().for_each(|c| put(ch, set, l, c, None));
            }
        });
    }

    /// Marks the selected rows for deletion, or takes that back.
    pub(super) fn delete_rows(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.selection().filter(|_| self.can_edit()) else { return };
        if a.rows.end() - a.rows.start() >= MOST {
            return Self::note("These are too many rows to delete at once. Use a DELETE for them.", cx);
        }
        if !self.commit(cx) {
            return;
        }
        let lines: Vec<Line> = a.rows.map(|r| self.line(r)).collect();
        if lines.iter().any(|l| matches!(l, Line::Stored(_))) && self.edits.as_ref().is_some_and(|e| !e.table.may_delete) {
            return Self::note("This login may not delete rows of this table.", cx);
        }
        self.change(cx, |c, _| {
            let stored: Vec<u64> = lines.iter().filter_map(|l| if let Line::Stored(r) = l { Some(*r) } else { None }).collect();
            if !stored.is_empty() && stored.iter().all(|r| c.deleted.contains(r)) {
                stored.iter().for_each(|r| {
                    c.deleted.remove(r);
                });
            } else {
                c.deleted.extend(stored);
            }
            // From the end, so that the places before stay right.
            for l in lines.iter().rev() {
                if let Line::Added(i) = l {
                    c.added.remove(*i);
                }
            }
        });
    }

    /// Copies what is on the screen, changes included.
    pub(super) fn copy_edited(&mut self, headers: bool, cx: &mut Context<Self>) {
        let Some(a) = self.block(cx) else { return };
        let single = a.rows.start() == a.rows.end() && a.columns.start() == a.columns.end();
        let mut lines = vec![];
        if headers {
            lines.push(a.columns.clone().map(|c| self.set.columns()[c].name.clone()).collect::<Vec<_>>().join("\t"));
        }
        for r in a.rows.clone().filter(|r| self.line(*r) != Line::Blank) {
            let cell = |c: usize| -> String {
                let text = self.now((r, c)).ok().flatten().unwrap_or_else(|| "NULL".into());
                if single { text } else { text.replace("\r\n", " ").replace(['\t', '\r', '\n'], " ") }
            };
            lines.push(a.columns.clone().map(cell).collect::<Vec<_>>().join("\t"));
        }
        let text = lines.join("\r\n");
        if let Some(e) = &mut self.edits {
            e.copied = (single && !headers).then(|| text.clone());
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Puts a text or a block of cells, as other grids and Excel copy them, in
    /// place of the selection. All of it or nothing.
    pub(super) fn paste(&mut self, cx: &mut Context<Self>) {
        let (Some(a), Some(text)) = (self.block(cx).filter(|_| self.can_edit()), cx.read_from_clipboard().and_then(|c| c.text())) else {
            return;
        };
        let Some(e) = &self.edits else { return };
        let cells = if e.copied.as_ref() == Some(&text) { vec![vec![text]] } else { table_of(&text) };
        let (table, columns) = (e.table.clone(), self.set.columns().len());
        let one = cells.len() == 1 && cells[0].len() == 1;
        // One value fills the selection. A block starts at its corner.
        let (height, width) = if one {
            (a.rows.end() - a.rows.start() + 1, a.columns.end() - a.columns.start() + 1)
        } else {
            (cells.len() as u64, cells.iter().map(Vec::len).max().unwrap_or(0))
        };
        if height * width as u64 > MOST {
            return Self::note("These are too many cells to paste at once.", cx);
        }
        let (mut puts, mut skipped): (Vec<Put>, Vec<String>) = (vec![], vec![]);
        let (stored, added) = (self.view.rows(), e.changes.added.len());
        for i in 0..height {
            let row = a.rows.start() + i;
            // Rows past the end become new ones.
            let l = if row < stored { self.line(row) } else { Line::Added((row - stored) as usize) };
            let from = if one { &cells[0] } else { &cells[i as usize] };
            for j in 0..if one { width } else { from.len() } {
                let c = a.columns.start() + j;
                if c >= columns {
                    return Self::note("The block has more columns than there are to the right of here.", cx);
                }
                let text = if one { &from[0] } else { &from[j] };
                let (f, column) = (&table.fields[c], &self.set.columns()[c]);
                if table.locked(c, column).is_some() {
                    // Copied rows bring their identity along. The server makes a new one.
                    if one {
                        return Self::note(table.locked(c, column).unwrap_or_default(), cx);
                    }
                    if !skipped.contains(&f.name) {
                        skipped.push(f.name.clone());
                    }
                    continue;
                }
                if let Some(why) = table.forbidden(c, !matches!(l, Line::Stored(_))) {
                    return Self::note(format!("Nothing was pasted. {}: {why}", f.name), cx);
                }
                if let Line::Stored(r) = l
                    && e.changes.deleted.contains(&r)
                {
                    return Self::note("One of these rows will be deleted. Nothing was pasted.", cx);
                }
                // The grid copies NULL as this word.
                let value = if text == "NULL" && f.nullable {
                    None
                } else {
                    match check(column, text) {
                        Ok(v) => Some(v),
                        Err(why) => return Self::note(format!("Nothing was pasted. {}, row {}: {why}", f.name, row + 1), cx),
                    }
                };
                puts.push((l, c, value));
            }
        }
        self.change(cx, |ch, set| {
            for (l, c, v) in puts {
                put(ch, set, l, c, v);
            }
        });
        if !skipped.is_empty() {
            Self::note(format!("Left out, because the server fills them in: {}.", skipped.join(", ")), cx);
        }
        let new = self.edits.as_ref().map_or(0, |e| e.changes.added.len());
        if new > added || !one {
            self.anchor = Some((*a.rows.start(), *a.columns.start()));
            self.head = ((a.rows.start() + height - 1).min(self.shown_rows() - 1), (a.columns.start() + width - 1).min(columns - 1));
            self.reveal(self.head);
        }
    }

    pub(super) fn edit_menu(&self, menu: PopupMenu) -> PopupMenu {
        let (arrange, can) = (self.can_arrange(), self.can_edit());
        menu.action_context(self.focus.clone())
            .menu_with_enable("Edit", Box::new(EditCell), can)
            .menu_with_enable("Edit in a window...", Box::new(EditCellWindow), can)
            .menu_with_enable("Set to NULL", Box::new(SetNull), can)
            .menu_with_enable("Delete rows", Box::new(DeleteRows), can)
            .separator()
            .menu("Copy", Box::new(Copy))
            .menu("Copy with headers", Box::new(CopyWithHeaders))
            .menu_with_enable("Paste", Box::new(PasteCells), can)
            .separator()
            .menu_with_enable("Undo", Box::new(UndoChange), self.edits.as_ref().is_some_and(|e| !e.undo.is_empty()))
            .menu_with_enable("Redo", Box::new(RedoChange), self.edits.as_ref().is_some_and(|e| !e.redo.is_empty()))
            .separator()
            .menu_with_enable("Sort ascending", Box::new(SortAscending), arrange)
            .menu_with_enable("Sort descending", Box::new(SortDescending), arrange)
            .menu_with_enable("Clear sorting and filters", Box::new(ShowAllRows), self.view.is_arranged())
    }

    /// The text of the cell that is open, and what is wrong with it.
    #[cfg(test)]
    pub fn open_text(&self, cx: &App) -> Option<(String, Option<String>)> {
        let i = self.edits.as_ref()?.input.as_ref()?;
        Some((i.input.read(cx).value().to_string(), i.wrong.clone()))
    }
    #[cfg(test)]
    pub fn select(&mut self, at: Place, cx: &mut Context<Self>) {
        (self.anchor, self.head) = (Some(at), at);
        cx.notify();
    }
    #[cfg(test)]
    pub fn selected_place(&self) -> Place {
        self.head
    }
}

/// A cell and its new value.
type Put = (Line, usize, Option<String>);

/// Text that comes without a key of its own: from input methods, AltGr, the
/// emoji panel or dictation. The cell opens and takes it from there.
impl EntityInputHandler for Grid {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<std::ops::Range<usize>> {
        None
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}
    fn replace_text_in_range(&mut self, _: Option<std::ops::Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_edit() && !text.is_empty() && !text.chars().any(char::is_control) {
            self.open_cell(Some(text.into()), window, cx);
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        selected: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit() || text.is_empty() {
            return;
        }
        // A word is being put together. The input goes on with it.
        self.open_cell(Some(String::new()), window, cx);
        if let Some(i) = self.edits.as_ref().and_then(|e| e.input.as_ref()).map(|i| i.input.clone()) {
            i.update(cx, |i, cx| i.replace_and_mark_text_in_range(None, text, selected, window, cx));
        }
    }
    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        area: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Where the list of words opens: at the selected cell.
        let (row, column) = self.head;
        let y = HEAD + (row as f64 - self.row as f64) as f32 * ROW - self.offset;
        let x = self.gutter() + (self.edges[column] - self.x) as f32;
        Some(Bounds::new(area.origin + point(px(x), px(y)), size(px(1.0), px(ROW))))
    }
    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

/// Whether an input still has the text it began with.
trait Since {
    fn is_dirty_since(&self, before: &str) -> bool;
}
impl Since for InputState {
    fn is_dirty_since(&self, before: &str) -> bool {
        self.value().as_ref() != before
    }
}

fn put(changes: &mut Changes, set: &ResultSet, l: Line, column: usize, value: Option<String>) {
    match l {
        Line::Stored(r) => {
            // Without its old value it is a change in any case.
            match set.full_text(r, column) {
                Ok(old) => changes.set(r, column, value, &old),
                Err(_) => {
                    changes.updated.entry(r).or_default().insert(column, value);
                }
            }
        }
        Line::Added(i) => {
            while changes.added.len() <= i {
                changes.added.push(Values::new());
            }
            changes.added[i].insert(column, value);
        }
        Line::Blank => changes.added.push(Values::from([(column, value)])),
    }
}

/// Rows and cells of a copied block. A cell with line breaks or tabs in it is
/// in quotes, which is how Excel writes them.
fn table_of(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut rest) = (vec![], vec![], text);
    loop {
        let quoted = rest.strip_prefix('"').and_then(|r| {
            // To the first quote that is not doubled, if a cell ends behind it.
            let mut at = 0;
            loop {
                at += r[at..].find('"')?;
                if r[at + 1..].starts_with('"') {
                    at += 2;
                    continue;
                }
                let inside = r[..at].replace("\"\"", "\"");
                let after = &r[at + 1..];
                let ends = after.is_empty() || after.starts_with(['\t', '\r', '\n']);
                return (ends && inside.contains(['\t', '\n', '"'])).then_some((inside, after));
            }
        });
        let (cell, after) = quoted.unwrap_or_else(|| {
            let end = rest.find(['\t', '\r', '\n']).unwrap_or(rest.len());
            (rest[..end].to_string(), &rest[end..])
        });
        row.push(cell);
        if let Some(r) = after.strip_prefix('\t') {
            rest = r;
            continue;
        }
        rows.push(std::mem::take(&mut row));
        let next = after.strip_prefix("\r\n").or_else(|| after.strip_prefix(['\r', '\n'])).unwrap_or("");
        // The line break after the last row starts no new one.
        if next.is_empty() {
            return rows;
        }
        rest = next;
    }
}

#[cfg(test)]
mod tests {
    use super::table_of;

    #[test]
    fn copied_blocks_become_cells() {
        let t = |s: &str| table_of(s).iter().map(|r| r.join("|")).collect::<Vec<_>>();
        assert_eq!(t("a"), ["a"]);
        assert_eq!(t(""), [""]);
        assert_eq!(t("a\tb\r\nc\td\r\n"), ["a|b", "c|d"]);
        assert_eq!(t("a\t\nb\t"), ["a|", "b|"]);
        assert_eq!(t("\"one\ntwo\"\tx"), ["one\ntwo|x"]);
        assert_eq!(t("\"say \"\"hi\"\"\"\ty"), ["say \"hi\"|y"]);
        // These quotes belong to the text.
        assert_eq!(t("\"a\"\tb"), ["\"a\"|b"]);
        assert_eq!(t("\"a\tb"), ["\"a|b"]);
    }
}
