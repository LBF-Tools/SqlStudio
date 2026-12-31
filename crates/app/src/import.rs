//! The dialog that puts a text file with rows into a table.
//!
//! The whole file is read before anything is proposed. Closing the dialog does not
//! stop an import that has begun.

use crate::ask::notice;
use crate::backup::{Place, Running, progress};
use crate::grid::grouped;
use flat::{DateOrder, Encoding, Format, Reading, Scan, Stop};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{Import, ImportColumn, ImportError, TableColumn, Work};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const ROW: f32 = 30.0;

/// A column of the file.
struct Line {
    take: bool,
    /// Its name in the table.
    name: Entity<InputState>,
    /// Its type, for a new table.
    ty: Entity<InputState>,
    /// The type we proposed, which changes until somebody types another.
    proposed: String,
    _events: [Subscription; 2],
}

/// What is known about the table that is written in the field.
enum Goal {
    Looking,
    New,
    Existing(Vec<TableColumn>),
    Unknown(String),
}

pub struct ImportForm {
    place: Place,
    database: String,
    file: PathBuf,
    /// The file is being read.
    scanning: Option<Arc<Work>>,
    scan: Option<Scan>,
    reading: Reading,
    lines: Vec<Line>,
    table: Entity<InputState>,
    goal: Goal,
    /// Counts questions about tables, so that an old answer is not used.
    asked: u64,
    /// Why the file could not be read, or the import failed.
    error: Option<String>,
    work: Option<Arc<Work>>,
    scroll: UniformListScrollHandle,
    _events: Subscription,
}

impl Drop for ImportForm {
    fn drop(&mut self) {
        // Reading the file was only for the dialog. The import goes on.
        if let Some(w) = &self.scanning {
            w.cancel.cancel();
        }
    }
}

/// Asks for a file and opens the dialog for it. `table` is the one it is for, if
/// that was chosen.
pub fn open(place: Place, database: String, table: Option<String>, window: &mut Window, cx: &mut App) {
    let asked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = asked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = cx.update(|window, cx| open_file(place, database, table, path, window, cx));
        })
        .detach();
}

pub fn open_file(place: Place, database: String, table: Option<String>, file: PathBuf, window: &mut Window, cx: &mut App) {
    let title = format!("Import {}", file.file_name().unwrap_or_default().to_string_lossy());
    let table = table.unwrap_or_else(|| {
        // Names with signs in them would need brackets everywhere.
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        let clean: String = stem.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).take(100).collect();
        format!("dbo.{}", if clean.is_empty() { "Import" } else { &clean })
    });
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("dbo.Table").default_value(table));
    let form = cx.new(|cx| {
        let events = cx.subscribe_in(&input, window, |f: &mut ImportForm, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::Change) {
                f.look(window, cx);
            }
        });
        let mut f = ImportForm {
            place,
            database,
            file,
            scanning: None,
            scan: None,
            reading: Reading::default(),
            lines: vec![],
            table: input.clone(),
            goal: Goal::Looking,
            asked: 0,
            error: None,
            work: None,
            scroll: UniformListScrollHandle::new(),
            _events: events,
        };
        f.read(None, window, cx);
        f.look(window, cx);
        f
    });
    #[cfg(test)]
    testing::FORM.set(Some(form.clone()));
    window.open_dialog(cx, move |d, _, _| d.title(title.clone()).w(px(820.0)).on_ok(|_, _, _| false).child(form.clone()));
    // Opening gives the keyboard to the first button, where Enter would change
    // how the file is read. The name is selected, so that typing replaces it.
    window.defer(cx, move |window, cx| {
        input.update(cx, |i, cx| {
            i.focus(window, cx);
            let text = i.value();
            // One that was chosen in the tree is right already.
            let from = if text.contains('[') { text.len() } else { text.find('.').map_or(0, |d| d + 1) };
            i.set_selected_range(from..text.len(), cx);
        });
    });
}

/// `dbo.Orders`, `[my schema].[a.b]` or only a name.
fn split_name(text: &str) -> Option<(String, String)> {
    let (mut parts, mut now, mut rest) = (vec![], String::new(), text.trim().chars().peekable());
    let mut quoted = false;
    while let Some(c) = rest.next() {
        match c {
            '[' if !quoted && now.is_empty() => quoted = true,
            ']' if quoted && rest.peek() == Some(&']') => {
                rest.next();
                now.push(']');
            }
            ']' if quoted => quoted = false,
            '.' if !quoted => parts.push(std::mem::take(&mut now)),
            c => now.push(c),
        }
    }
    parts.push(now);
    let parts: Vec<String> = parts.into_iter().map(|p| p.trim().to_string()).collect();
    match &parts[..] {
        _ if quoted || parts.iter().any(String::is_empty) => None,
        [t] => Some(("dbo".into(), t.clone())),
        [s, t] => Some((s.clone(), t.clone())),
        _ => None,
    }
}

/// Names that people would call the same: `Order ID`, `order_id`.
fn plain(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

impl ImportForm {
    /// Reads the whole file, in a format or in the one it seems to have.
    fn read(&mut self, format: Option<Format>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = &self.scanning {
            old.cancel.cancel();
        }
        let work = Arc::new(Work::default());
        (self.scanning, self.error) = (Some(work.clone()), None);
        let (file, w) = (self.file.clone(), work.clone());
        let job = cx.background_executor().spawn(async move {
            let size = std::fs::metadata(&file).map_err(Stop::File)?.len().max(1);
            let format = format.map_or_else(|| Format::guess(&file), Ok).map_err(Stop::File)?;
            Scan::of(&file, format, |read| {
                w.percent.store((read * 100 / size) as u32, Relaxed);
                !w.cancel.is_cancelled()
            })
        });
        let shown = work.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let more = this.update(cx, |f, cx| {
                    cx.notify();
                    f.scanning.as_ref().is_some_and(|s| Arc::ptr_eq(s, &shown))
                });
                if !more.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let done = job.await;
            let _ = this.update_in(cx, |f, window, cx| {
                if !f.scanning.as_ref().is_some_and(|s| Arc::ptr_eq(s, &work)) {
                    return; // another one has begun
                }
                f.scanning = None;
                match done {
                    Ok(s) => f.fill(s, window, cx),
                    Err(e) => f.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fill(&mut self, scan: Scan, window: &mut Window, cx: &mut Context<Self>) {
        self.reading = scan.reading();
        let line = |c: &flat::Column, window: &mut Window, cx: &mut Context<Self>| {
            let proposed = c.sql_type(self.reading);
            let name = cx.new(|cx| InputState::new(window, cx).default_value(c.name.clone()));
            let ty = cx.new(|cx| InputState::new(window, cx).default_value(proposed.clone()));
            let changed = |_: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            };
            let events = [cx.subscribe(&name, changed), cx.subscribe(&ty, changed)];
            Line { take: !c.is_blank(), name, ty, proposed, _events: events }
        };
        self.lines = scan.columns.iter().map(|c| line(c, window, cx)).collect();
        self.scan = Some(scan);
        self.match_columns(window, cx);
    }

    /// Asks the server whether the table exists, once nobody types any more.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asked += 1;
        self.goal = Goal::Looking;
        cx.notify();
        let number = self.asked;
        let Some((schema, table)) = split_name(&self.table.read(cx).value()) else {
            self.goal = Goal::Unknown("Enter a table as schema.name.".into());
            return;
        };
        let (engine, server, database) = (self.place.engine.clone(), self.place.server.clone(), self.database.clone());
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            if !this.update(cx, |f, _| f.asked == number).unwrap_or(false) {
                return;
            }
            let Ok(done) = engine.spawn(async move { server.import_columns(&database, &schema, &table).await }).await else { return };
            let _ = this.update_in(cx, |f, window, cx| {
                if f.asked != number {
                    return;
                }
                f.goal = match done {
                    Ok(None) => Goal::New,
                    Ok(Some(c)) => Goal::Existing(c),
                    Err(e) => Goal::Unknown(e.to_string()),
                };
                f.match_columns(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Finds the column of the table for each one of the file. By name, or by its
    /// place if the file has no names.
    fn match_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else { return };
        let columns = match &self.goal {
            Goal::Existing(c) => c,
            Goal::New => {
                for (l, c) in self.lines.iter_mut().zip(&scan.columns) {
                    l.take = !c.is_blank();
                    let name = c.name.clone();
                    l.name.update(cx, |i, cx| i.set_value(name, window, cx));
                }
                return;
            }
            _ => return,
        };
        let fillable: Vec<&TableColumn> = columns.iter().filter(|c| !c.identity && !c.encrypted).collect();
        let by_place = if self.lines.len() == columns.len() {
            Some(columns.iter().collect())
        } else if self.lines.len() == fillable.len() {
            Some(fillable)
        } else {
            None
        };
        for (i, (l, c)) in self.lines.iter_mut().zip(&scan.columns).enumerate() {
            let found = if scan.format.header {
                columns.iter().find(|t| t.name == c.name).or_else(|| columns.iter().find(|t| plain(&t.name) == plain(&c.name)))
            } else {
                by_place.as_ref().map(|p| p[i])
            };
            // Numbers of the server's own are only taken when somebody wants that.
            l.take = found.is_some_and(|t| !t.identity && !t.encrypted);
            let name = found.map_or(c.name.clone(), |t| t.name.clone());
            l.name.update(cx, |i, cx| i.set_value(name, window, cx));
        }
    }

    fn set_reading(&mut self, reading: Reading, window: &mut Window, cx: &mut Context<Self>) {
        self.reading = reading;
        let Some(scan) = &self.scan else { return };
        for (l, c) in self.lines.iter_mut().zip(&scan.columns) {
            let ty = c.sql_type(reading);
            if l.ty.read(cx).value() == l.proposed.as_str() {
                l.ty.update(cx, |i, cx| i.set_value(ty.clone(), window, cx));
            }
            l.proposed = ty;
        }
        cx.notify();
    }

    fn set_format(&mut self, change: impl FnOnce(&mut Format), window: &mut Window, cx: &mut Context<Self>) {
        // A file that could not be read has no format yet.
        let fallback = Format { encoding: Encoding::Utf8, separator: b',', header: true };
        let mut format = self.scan.as_ref().map(|s| s.format).or_else(|| Format::guess(&self.file).ok()).unwrap_or(fallback);
        change(&mut format);
        self.read(Some(format), window, cx);
    }

    /// The column of the table that a line goes to.
    fn column_of<'a>(&'a self, l: &Line, cx: &App) -> Option<&'a TableColumn> {
        let Goal::Existing(columns) = &self.goal else { return None };
        let name = l.name.read(cx).value().trim().to_lowercase();
        columns.iter().find(|c| c.name.to_lowercase() == name)
    }

    /// What would be done, or why not.
    fn wanted(&self, cx: &App) -> Result<Import, String> {
        let Some(scan) = self.scan.as_ref().filter(|_| self.scanning.is_none()) else { return Err(String::new()) };
        let (schema, table) = split_name(&self.table.read(cx).value()).ok_or("Enter a table as schema.name.")?;
        if scan.rows == 0 {
            return Err("There are no rows in this file.".into());
        }
        if let Some((count, line, values)) = scan.uneven {
            let more = if count > 1 { format!(", and {} more lines are like that", grouped(count - 1)) } else { String::new() };
            let wanted = scan.columns.len();
            return Err(format!("Line {line} has another number of values: {values} and not {wanted}{more}. Is the separator right?"));
        }
        let create = match &self.goal {
            Goal::Looking => return Err(String::new()),
            Goal::Unknown(e) => return Err(e.clone()),
            Goal::New => true,
            Goal::Existing(_) => false,
        };
        let one = |l: &Line| -> Result<Option<ImportColumn>, String> {
            if !l.take {
                return Ok(None);
            }
            let name = l.name.read(cx).value().trim().to_string();
            if create {
                return Ok(Some(ImportColumn { name, ty: l.ty.read(cx).value().trim().to_string(), nullable: true, identity: false }));
            }
            let c = self
                .column_of(l, cx)
                .ok_or_else(|| format!("{schema}.{table} has no column {name}. Enter another one, or leave it out."))?;
            if c.encrypted {
                return Err(format!("{} is encrypted. Only a program that has its key can fill it, so leave it out.", c.name));
            }
            Ok(Some(ImportColumn { name: c.name.clone(), ty: c.ty.clone(), nullable: c.nullable, identity: c.identity }))
        };
        let columns = self.lines.iter().map(one).collect::<Result<Vec<_>, _>>()?;
        if let Goal::Existing(all) = &self.goal {
            let filled = |c: &TableColumn| columns.iter().flatten().any(|f| f.name == c.name);
            if let Some(c) = all.iter().find(|c| !c.nullable && !c.identity && !c.has_default && !filled(c)) {
                let why = if c.encrypted { "only a program that has its key can give it one" } else { "nothing in the file goes there" };
                return Err(format!("{} needs a value, and {why}.", c.name));
            }
        }
        for (c, f) in columns.iter().zip(&scan.columns) {
            if let Some(c) = c.as_ref().filter(|c| !c.nullable && f.empty > 0) {
                let rows = if f.empty == 1 { "1 row has".to_string() } else { format!("{} rows have", grouped(f.empty)) };
                return Err(format!("{} needs a value in every row, and {rows} none.", c.name));
            }
        }
        let i = Import {
            file: self.file.clone(),
            format: scan.format,
            reading: self.reading,
            database: self.database.clone(),
            schema,
            table,
            create,
            columns,
        };
        i.check()?;
        Ok(i)
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.wanted(cx).ok().filter(|_| self.work.is_none()) else { return };
        let work = Arc::new(Work::default());
        (self.work, self.error) = (Some(work.clone()), None);
        let running = Running::new();
        let name = format!("{}.{}", i.schema, i.table);
        let (server, w) = (self.place.server.clone(), work.clone());
        let job = self.place.engine.spawn(async move { server.import(&i, &w).await });
        let (me, done) = (cx.entity().downgrade(), self.place.done.clone());
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let more = this.update(cx, |f, cx| {
                    cx.notify();
                    f.work.is_some()
                });
                if !more.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        window
            .spawn(cx, async move |cx| {
                let result = job.await;
                drop(running);
                let _ = cx.update(|window, cx| {
                    let failed = match &result {
                        Ok(Err(e @ ImportError::Unsure(_))) => Some(e.to_string()),
                        Ok(Err(_)) if work.cancel.is_cancelled() => Some("It was stopped. Nothing was imported.".to_string()),
                        Ok(Err(e)) => Some(format!("Nothing was imported.\n{e}")),
                        Ok(Ok(_)) => None,
                        Err(_) => Some("Nothing was imported.".into()),
                    };
                    let shown = me.update(cx, |f, cx| {
                        (f.work, f.error) = (None, failed.clone());
                        cx.notify();
                    });
                    match (failed, result) {
                        (None, Ok(Ok(rows))) => {
                            if shown.is_ok() {
                                window.close_dialog(cx);
                            }
                            let rows = if rows == 1 { "1 row was".into() } else { format!("{} rows were", grouped(rows)) };
                            notice(format!("{rows} imported into {name}."), false, window, cx);
                            done(cx);
                        }
                        (Some(text), _) if shown.is_err() => notice(format!("Import into {name}: {text}"), true, window, cx),
                        _ => {}
                    }
                });
            })
            .detach();
        cx.notify();
    }

    fn line(&self, i: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (l, c) = (self.lines.get(i)?, self.scan.as_ref()?.columns.get(i)?);
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let busy = self.work.is_some();
        let known = self.column_of(l, cx);
        let ty = match &self.goal {
            Goal::Existing(_) => {
                let text = known.map_or("no such column".to_string(), |t| match () {
                    () if t.encrypted => format!("{}, encrypted", t.ty),
                    () if t.identity => format!("{}, identity", t.ty),
                    () => t.ty.clone(),
                });
                let color = if known.is_none() && l.take { danger } else { muted };
                div().truncate().text_color(color).child(text).into_any_element()
            }
            _ => Input::new(&l.ty).small().disabled(busy || !l.take).into_any_element(),
        };
        let mut examples = c.examples.join(" | ").replace(['\r', '\n', '\t'], " ");
        if c.empty > 0 {
            let rows = if c.empty == 1 { "1 row is empty".to_string() } else { format!("{} rows are empty", grouped(c.empty)) };
            examples = if examples.is_empty() { rows } else { format!("{examples} ({rows})") };
        }
        let take = Checkbox::new(("take", i)).label(c.name.clone()).checked(l.take).disabled(busy).on_click(cx.listener(
            move |f, on: &bool, _, cx| {
                f.lines[i].take = *on;
                cx.notify();
            },
        ));
        let row = div().flex().w_full().h(px(ROW)).items_center().gap_2().text_sm();
        Some(
            row.child(div().w(px(180.0)).flex_none().overflow_hidden().child(take))
                .child(div().w(px(180.0)).flex_none().child(Input::new(&l.name).small().disabled(busy || !l.take)))
                .child(div().w(px(150.0)).flex_none().child(ty))
                .child(div().flex_1().min_w_0().truncate().text_color(muted).child(examples))
                .into_any_element(),
        )
    }
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger, border) = (cx.theme().muted_foreground, cx.theme().danger, cx.theme().border);
        let busy = self.work.is_some();
        let choice = |id: &'static str, on: bool| {
            let b = Button::new(id).label(id).small().aria_selected(on).disabled(busy);
            if on { b.secondary() } else { b.ghost() }
        };
        let group = |title: &'static str| div().flex().items_center().gap_1().child(div().text_sm().text_color(muted).child(title));
        let format = self.scan.as_ref().map(|s| s.format);
        let separators = [("Comma", b','), ("Semicolon", b';'), ("Tab", b'\t'), ("Bar", b'|')].map(|(name, s)| {
            choice(name, format.is_some_and(|f| f.separator == s))
                .on_click(cx.listener(move |f, _, window, cx| f.set_format(|x| x.separator = s, window, cx)))
        });
        let mut options = div().flex().flex_wrap().items_center().gap_4().child(group("Separator").children(separators)).child(
            Checkbox::new("First line has the names")
                .label("First line has the names")
                .checked(format.is_some_and(|f| f.header))
                .disabled(busy || format.is_none())
                .on_click(cx.listener(|f, on: &bool, window, cx| f.set_format(|x| x.header = *on, window, cx))),
        );
        if let Some(scan) = &self.scan {
            let r = self.reading;
            if scan.has_fractions() {
                let commas = [("1.5", false), ("1,5", true)].map(|(name, comma)| {
                    let set = move |f: &mut Self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>| {
                        f.set_reading(Reading { decimal_comma: comma, ..f.reading }, window, cx)
                    };
                    choice(name, r.decimal_comma == comma).on_click(cx.listener(set))
                });
                options = options.child(group("Numbers").children(commas));
            }
            if scan.has_open_dates() {
                let orders = [("Day first", DateOrder::Day), ("Month first", DateOrder::Month)].map(|(name, order)| {
                    let set = move |f: &mut Self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>| {
                        f.set_reading(Reading { dates: order, ..f.reading }, window, cx)
                    };
                    choice(name, r.dates == order).on_click(cx.listener(set))
                });
                options = options.child(group("Dates").children(orders));
            }
        }
        let about_file = match (&self.scanning, &self.scan) {
            (Some(w), _) => format!("Reading the file, {}%...", w.percent.load(Relaxed)),
            (None, Some(s)) => {
                let rows = if s.rows == 1 { "1 row".into() } else { format!("{} rows", grouped(s.rows)) };
                let fit = if matches!(self.goal, Goal::New) { " The types fit every row." } else { "" };
                format!("{rows}, {} columns, {}.{fit}", s.columns.len(), s.format.encoding.name())
            }
            (None, None) => String::new(),
        };
        let open_dates = self.scan.as_ref().is_some_and(|s| s.has_open_dates()) && self.reading.dates == DateOrder::Unknown;
        let about_table = match &self.goal {
            Goal::Looking => "Looking for the table...".to_string(),
            Goal::New => format!("This makes a new table in {}.", self.database),
            Goal::Existing(_) => format!("This table exists in {}. The rows are added to it.", self.database),
            Goal::Unknown(_) => String::new(),
        };
        let wanted = self.wanted(cx);
        let head = |text: &'static str, w: f32| div().w(px(w)).flex_none().child(text);
        let list = uniform_list(
            "import-columns",
            self.lines.len(),
            cx.processor(|f: &mut Self, range: std::ops::Range<usize>, _, cx| range.filter_map(|i| f.line(i, cx)).collect::<Vec<_>>()),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let height = (self.lines.len() as f32 * ROW).clamp(ROW, ROW * 10.0);
        let error = self.error.clone().map(|e| {
            let lines = e.lines().map(|l| div().child(l.to_string())).collect::<Vec<_>>();
            div().text_sm().text_color(danger).children(lines)
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().when(self.place.production, |d| d.text_color(danger).font_weight(FontWeight::BOLD)).child(format!(
                "{}, {}",
                self.place.title(),
                self.database
            )))
            .child(options)
            .child(div().text_sm().text_color(muted).child(about_file))
            .when(open_dates, |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child("Some dates can be read in two ways, such as 03/04/2024. Choose which comes first, or they stay texts."),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().child("Table"))
                    .child(div().w(px(300.0)).child(Input::new(&self.table).small().disabled(busy)))
                    .child(div().flex_1().text_sm().text_color(muted).child(about_table)),
            )
            .when(!self.lines.is_empty(), |d| {
                d.child(
                    div()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .pb_1()
                                .text_xs()
                                .text_color(muted)
                                .child(head("In the file", 180.0))
                                .child(head("In the table", 180.0))
                                .child(head("Type", 150.0))
                                .child("First values"),
                        )
                        .child(div().h(px(height)).border_t_1().border_color(border).child(list)),
                )
            })
            .children(error)
            .children(wanted.as_ref().err().filter(|e| !e.is_empty()).map(|e| div().text_sm().text_color(danger).child(e.clone())))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .children(progress(self.work.as_ref(), cx))
                    .when(!busy, |d| d.child(div().flex_1().text_xs().text_color(muted).child("All rows are imported, or none.")))
                    .child(
                        Button::new("import-go")
                            .debug_selector(|| "import-go".into())
                            .icon(Icon::new(IconName::Upload))
                            .label("Import")
                            .primary()
                            .disabled(busy || wanted.is_err())
                            .on_click(cx.listener(|f, _, window, cx| f.go(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    // GPUI exports a macro of the same name through the glob above.
    use std::cell::RefCell;
    use std::prelude::v1::test;

    thread_local! {
        pub(super) static FORM: RefCell<Option<Entity<ImportForm>>> = const { RefCell::new(None) };
    }

    pub fn form() -> Entity<ImportForm> {
        FORM.with_borrow(|f| f.clone().unwrap())
    }

    impl ImportForm {
        /// Everything that is asked has been answered.
        pub fn is_ready(&self) -> bool {
            self.scanning.is_none() && self.work.is_none() && !matches!(self.goal, Goal::Looking)
        }
        /// `Name int` for each column that is taken.
        pub fn shown(&self, cx: &App) -> Vec<String> {
            let one = |l: &Line| {
                let ty = self.column_of(l, cx).map_or_else(|| l.ty.read(cx).value().to_string(), |c| c.ty.clone());
                format!("{} {ty}", l.name.read(cx).value())
            };
            self.lines.iter().filter(|l| l.take).map(one).collect()
        }
        pub fn table(&self, cx: &App) -> String {
            self.table.read(cx).value().to_string()
        }
        pub fn problem(&self, cx: &App) -> Option<String> {
            self.error.clone().or_else(|| self.wanted(cx).err())
        }
        pub fn set_table(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
            self.table.update(cx, |i, cx| i.set_value(name.to_string(), window, cx));
            self.look(window, cx);
        }
        pub fn set_line(&mut self, i: usize, name: &str, ty: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
            self.lines[i].take = !name.is_empty();
            self.lines[i].name.update(cx, |x, cx| x.set_value(name.to_string(), window, cx));
            if let Some(t) = ty {
                self.lines[i].ty.update(cx, |x, cx| x.set_value(t.to_string(), window, cx));
            }
            cx.notify();
        }
        pub fn read_dates(&mut self, dates: DateOrder, window: &mut Window, cx: &mut Context<Self>) {
            self.set_reading(Reading { dates, ..self.reading }, window, cx);
        }
        pub fn separate_by(&mut self, separator: u8, window: &mut Window, cx: &mut Context<Self>) {
            self.set_format(|f| f.separator = separator, window, cx);
        }
    }

    #[test]
    fn names_of_tables_are_read_as_written() {
        let s = |t| split_name(t).map(|(a, b)| format!("{a}|{b}"));
        assert_eq!(s("Orders").unwrap(), "dbo|Orders");
        assert_eq!(s(" sales . Orders ").unwrap(), "sales|Orders");
        assert_eq!(s("[my schema].[a.b]]c]").unwrap(), "my schema|a.b]c");
        for bad in ["", "a.b.c", ".a", "a.", "[a", "[].a"] {
            assert_eq!(s(bad), None, "{bad}");
        }
        assert_eq!(plain("Order ID"), plain("order_id"));
    }
}
