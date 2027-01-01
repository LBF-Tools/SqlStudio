//! Object Explorer: the servers in use and everything in their databases.
//!
//! The tree is flattened into rows, and only visible rows are drawn, so a
//! database with 50,000 objects costs no more than a small one.

use crate::ask::notice;
use crate::backup;
use crate::commands::*;
use crate::connect::Login;
use crate::generate;
use crate::grid::grouped;
use crate::picker::{self, Item};
use crate::shared::{Shared, with_field};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{Catalog, Database, Details, Hit, How, IndexKind, Kind, Object, Server, World, quote};
use session::Engine;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub const ROW: f32 = 26.0;
/// More results than anyone reads.
const MOST_HITS: usize = 500;
const TOP: u32 = 1000;

pub enum ExplorerEvent {
    /// A new tab with this text, in this database.
    Open { login: Box<Login>, database: String, text: String, run: bool },
    /// Edit the rows of a table.
    Edit { login: Box<Login>, server: Arc<Server>, database: String, object: Object },
    /// Change a table, or make a new one.
    Design { login: Box<Login>, server: Arc<Server>, database: String, object: Option<Object> },
    /// Which queries of a database took the most time.
    TopQueries { login: Box<Login>, server: Arc<Server>, database: String },
    /// The tables of a database as a picture, or one and its neighbours.
    Diagram { login: Box<Login>, server: Arc<Server>, database: String, table: Option<Object> },
    /// Who may do what in a database.
    Users { login: Box<Login>, server: Arc<Server>, database: String },
    /// How the objects of two databases differ. The login is for the second one.
    Compare { login: Box<Login>, first: meta::schemas::Place, second: meta::schemas::Place },
    /// More is known about a server than before.
    Names,
}

/// What a row stands for. Expanded rows are remembered by this, so it holds
/// names and numbers that survive a refresh, never places in a list.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Node {
    Server(u32),
    SystemDatabases(u32),
    Database(Place),
    Folder(Place, Folder),
    Object(Place, i32, Kind),
    Group(Place, i32, Group),
    /// A column, key, index or trigger, by its place among them.
    Part(Place, i32, Group, u32),
    /// Text that is no object: loading, an error, or a hint.
    Note(SharedString, bool),
}

/// A database on a server.
type Place = (u32, Rc<str>);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Folder {
    Tables,
    Views,
    Procedures,
    Functions,
    Types,
    Sequences,
    Synonyms,
    Triggers,
    Clr,
}

impl Folder {
    const ALL: [(Folder, &'static str, &'static [Kind]); 9] = [
        (Folder::Tables, "Tables", &[Kind::Table]),
        (Folder::Views, "Views", &[Kind::View]),
        (Folder::Procedures, "Procedures", &[Kind::Procedure]),
        (Folder::Functions, "Functions", &[Kind::ScalarFunction, Kind::TableFunction]),
        (Folder::Types, "Types", &[Kind::Type, Kind::TableType]),
        (Folder::Sequences, "Sequences", &[Kind::Sequence]),
        (Folder::Synonyms, "Synonyms", &[Kind::Synonym]),
        (Folder::Triggers, "Database triggers", &[Kind::DatabaseTrigger]),
        (Folder::Clr, ".NET objects", &[Kind::Clr]),
    ];

    fn kinds(self) -> &'static [Kind] {
        Self::ALL.iter().find(|f| f.0 == self).map_or(&[], |f| f.2)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Group {
    Columns,
    Keys,
    Constraints,
    Indexes,
    Triggers,
}

impl Group {
    const ALL: [(Group, &'static str); 5] = [
        (Group::Columns, "Columns"),
        (Group::Keys, "Keys"),
        (Group::Constraints, "Constraints"),
        (Group::Indexes, "Indexes"),
        (Group::Triggers, "Triggers"),
    ];
}

#[derive(Clone)]
struct Row {
    depth: u8,
    node: Node,
}

/// Something read in the background.
enum Load<T> {
    Waiting,
    Ready(T),
    Failed(String),
}

struct Known {
    login: Login,
    server: Arc<Server>,
    databases: Load<Vec<Database>>,
    /// Times the list is being read right now. Until then the old one stays.
    listing: u32,
    open: HashMap<Rc<str>, Opened>,
    /// SQL Server's own objects, for suggestions.
    system: Option<Arc<Catalog>>,
}

impl Known {
    fn is_recovering(&self) -> bool {
        matches!(&self.databases, Load::Ready(all) if all.iter().any(|d| d.closed.as_deref() == Some("recovering")))
    }
}

#[derive(Default)]
struct Opened {
    /// Names from last time are shown until the new ones are there.
    catalog: Option<Arc<Catalog>>,
    reading: bool,
    /// Asked for again while reading, because something changed meanwhile.
    again: bool,
    error: Option<String>,
    details: HashMap<i32, Load<Arc<Details>>>,
}

/// Which kinds a search shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Only {
    All,
    Folder(Folder),
    Columns,
}

pub struct Explorer {
    engine: Rc<Engine>,
    servers: Vec<(u32, Known)>,
    next: u32,
    expanded: HashSet<Node>,
    rows: Rc<Vec<Row>>,
    selected: Option<Node>,
    /// Where the open tab is. Commands about a database mean that one if none is selected.
    beside: Option<(Login, String)>,
    /// The selected search result. Several may be about the same object.
    selected_hit: usize,
    search: Entity<InputState>,
    only: Only,
    hits: Option<Rc<Vec<(Place, Hit)>>>,
    searching: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _events: [Subscription; 2],
    /// How often it was drawn.
    #[cfg(test)]
    pub drawn: usize,
}

impl EventEmitter<ExplorerEvent> for Explorer {}

/// Names on their way to the editor.
#[derive(Clone)]
pub struct Dragged(pub SharedString);

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(cx.theme().popover)
            .text_color(cx.theme().foreground)
            .text_xs()
            .max_w(px(400.0))
            .child(self.0.clone())
    }
}

impl Explorer {
    pub fn new(engine: Rc<Engine>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find objects and columns"));
        let events = cx.subscribe_in(&search, window, |e: &mut Self, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => e.find(cx),
            InputEvent::PressEnter { .. } => {
                // Go on with the keyboard in the list.
                window.focus(&e.focus, cx);
                e.step(0, cx);
            }
            _ => {}
        });
        let caret = with_field(&search, cx);
        Self {
            engine,
            servers: vec![],
            next: 0,
            expanded: HashSet::new(),
            rows: Rc::default(),
            selected: None,
            beside: None,
            selected_hit: 0,
            search,
            only: Only::All,
            hits: None,
            searching: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _events: [events, caret],
            #[cfg(test)]
            drawn: 0,
        }
    }

    // ---- Servers and databases -------------------------------------------------

    fn known(&self, id: u32) -> Option<&Known> {
        self.servers.iter().find(|s| s.0 == id).map(|s| &s.1)
    }
    fn known_mut(&mut self, id: u32) -> Option<&mut Known> {
        self.servers.iter_mut().find(|s| s.0 == id).map(|s| &mut s.1)
    }
    fn opened(&self, p: &Place) -> Option<&Opened> {
        self.known(p.0)?.open.get(&p.1)
    }
    fn catalog(&self, p: &Place) -> Option<&Arc<Catalog>> {
        self.opened(p)?.catalog.as_ref()
    }

    fn server_of(&self, login: &Login) -> Option<u32> {
        let same = |k: &Known| {
            let p = &k.login.profile;
            p.server.eq_ignore_ascii_case(&login.profile.server) && p.user == login.profile.user
        };
        self.servers.iter().find(|s| same(&s.1)).map(|s| s.0)
    }

    /// Called whenever a tab has connected. Its database is read at once, so
    /// that searching works without opening the tree first.
    pub fn connected(&mut self, login: &Login, database: &str, cx: &mut Context<Self>) {
        let id = self.server_of(login).unwrap_or_else(|| {
            let folder = cx.global::<Shared>().folder.join("names");
            let id = self.next;
            self.next += 1;
            let server = Server::new(login.options(""), Some(folder));
            self.servers.push((
                id,
                Known { login: login.clone(), server, databases: Load::Waiting, listing: 0, open: HashMap::new(), system: None },
            ));
            self.expanded.insert(Node::Server(id));
            self.read_databases(id, cx);
            id
        });
        if let Some(k) = self.known_mut(id) {
            // The production mark or the password may be new.
            k.login = login.clone();
        }
        if !database.is_empty() {
            self.open_database(&(id, database.into()), cx);
        }
        self.layout(cx);
    }

    /// Reads the names of a database again, because a script changed something.
    pub fn changed(&mut self, login: &Login, database: &str, cx: &mut Context<Self>) {
        if let Some(id) = self.server_of(login) {
            self.read_databases(id, cx);
            self.read_catalog(&(id, database.into()), cx);
        }
    }

    fn read_databases(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(k) = self.known_mut(id) else { return };
        k.listing += 1;
        let server = k.server.clone();
        let answer = self.engine.spawn(async move { server.databases().await });
        cx.spawn(async move |this, cx| {
            let Ok(list) = answer.await else { return };
            let _ = this.update(cx, |e, cx| {
                if let Some(k) = e.known_mut(id) {
                    k.listing -= 1;
                    match list {
                        Ok(l) => k.databases = Load::Ready(l),
                        // A list that is a little old is better than none.
                        Err(_) if matches!(k.databases, Load::Ready(_)) => {}
                        Err(e) => k.databases = Load::Failed(e.to_string()),
                    }
                    if k.is_recovering() {
                        e.read_databases_again(id, cx);
                    }
                    cx.emit(ExplorerEvent::Names);
                    e.layout(cx);
                }
            });
        })
        .detach();
    }

    /// A server that has just started opens its databases one after another.
    fn read_databases_again(&self, id: u32, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |e, cx| e.read_databases(id, cx));
        })
        .detach();
    }

    /// SQL Server's own views and procedures. The same for every database, so
    /// they are read once, after the user's own.
    fn read_system(&self, id: u32, cx: &mut Context<Self>) {
        let Some(k) = self.known(id) else { return };
        if k.system.is_some() {
            return;
        }
        let server = k.server.clone();
        let answer = self.engine.spawn(async move { server.system().await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(c)) = answer.await else { return };
            let _ = this.update(cx, |e, cx| {
                if let Some(k) = e.known_mut(id) {
                    k.system = Some(Arc::new(c));
                    cx.emit(ExplorerEvent::Names);
                }
            });
        })
        .detach();
    }

    /// Everything known that a script in this database could use.
    pub fn world(&self, login: &Login, database: &str) -> (World, Option<Arc<Server>>) {
        let Some(k) = self.server_of(login).and_then(|id| self.known(id)) else { return (World::default(), None) };
        let known = |o: &Opened| o.catalog.clone();
        let world = World {
            current: k.open.iter().find(|o| o.0.eq_ignore_ascii_case(database)).and_then(|o| known(o.1)),
            others: k.open.iter().filter_map(|(n, o)| Some((n.to_string(), known(o)?))).collect(),
            databases: if let Load::Ready(d) = &k.databases { d.iter().map(|d| d.name.clone()).collect() } else { vec![] },
            system: k.system.clone(),
        };
        (world, Some(k.server.clone()))
    }

    /// Reads another database, because a script names it.
    pub fn need(&mut self, login: &Login, database: &str, cx: &mut Context<Self>) {
        if let Some(id) = self.server_of(login) {
            self.open_database(&(id, database.into()), cx);
        }
    }

    /// Shows the text of an object in a new tab.
    pub fn show_definition(&mut self, login: &Login, database: &str, o: Object, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server_of(login) else { return };
        // A module can be changed right there.
        let what = if o.kind.is_module() { What::Alter } else { What::Create };
        self.script_object((id, database.into()), o, what, window, cx);
    }

    fn open_database(&mut self, p: &Place, cx: &mut Context<Self>) {
        if self.opened(p).is_none_or(|o| o.catalog.is_none() && !o.reading) {
            self.read_catalog(p, cx);
        }
    }

    /// Shows the names kept from last time, then those of now, then columns.
    fn read_catalog(&mut self, p: &Place, cx: &mut Context<Self>) {
        let Some(k) = self.known_mut(p.0) else { return };
        let server = k.server.clone();
        let o = k.open.entry(p.1.clone()).or_default();
        if o.reading {
            o.again = true;
            return;
        }
        (o.reading, o.error) = (true, None);
        let (old, database) = (o.catalog.clone(), p.1.to_string());
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel::<(Result<Arc<Catalog>, String>, bool)>();
        self.engine.spawn(async move {
            let old = match old {
                Some(o) => Some(o),
                None => {
                    let kept = server.remembered(&database).map(Arc::new);
                    if let Some(k) = &kept {
                        let _ = send.send((Ok(k.clone()), false));
                    }
                    kept
                }
            };
            let work = async {
                let mut c = server.names(&database, old.as_deref()).await?;
                if !c.has_columns {
                    let _ = send.send((Ok(Arc::new(c.clone())), false));
                    server.add_columns(&database, &mut c, old.as_deref()).await?;
                }
                Ok::<_, tds::Error>(Arc::new(c))
            };
            let _ = send.send((work.await.map_err(|e| e.to_string()), true));
        });
        let p = p.clone();
        cx.spawn(async move |this, cx| {
            while let Some((news, last)) = receive.recv().await {
                let _ = this.update(cx, |e, cx| e.catalog_arrived(&p, news, last, cx));
            }
            let _ = this.update(cx, |e, cx| {
                let Some(o) = e.known_mut(p.0).and_then(|k| k.open.get_mut(&p.1)) else { return };
                o.reading = false;
                if std::mem::take(&mut o.again) {
                    e.read_catalog(&p, cx);
                }
                e.layout(cx);
            });
        })
        .detach();
        self.layout(cx);
    }

    fn catalog_arrived(&mut self, p: &Place, news: Result<Arc<Catalog>, String>, last: bool, cx: &mut Context<Self>) {
        let Some(o) = self.known_mut(p.0).and_then(|k| k.open.get_mut(&p.1)) else { return };
        match news {
            Ok(c) => {
                // Freeing many thousands of names takes a while, so not here.
                let old = o.catalog.replace(c);
                cx.background_executor().spawn(async move { drop(old) }).detach();
            }
            Err(e) => o.error = Some(e),
        }
        cx.emit(ExplorerEvent::Names);
        // Tables that are open in the tree may have changed as well.
        let stale: Vec<i32> = if last { o.details.drain().map(|d| d.0).collect() } else { vec![] };
        for id in stale {
            let open = |n: &Node| matches!(n, Node::Object(q, i, _) if q == p && *i == id);
            if self.expanded.iter().any(open) {
                self.read_details(p, id, cx);
            }
        }
        if last {
            self.read_system(p.0, cx);
        }
        if self.hits.is_some() {
            self.find(cx);
        }
        self.layout(cx);
    }

    fn read_details(&mut self, p: &Place, id: i32, cx: &mut Context<Self>) {
        let Some(k) = self.known_mut(p.0) else { return };
        let (server, database) = (k.server.clone(), p.1.to_string());
        let Some(o) = k.open.get_mut(&p.1) else { return };
        o.details.insert(id, Load::Waiting);
        let answer = self.engine.spawn(async move { server.details(&database, id).await });
        let p = p.clone();
        cx.spawn(async move |this, cx| {
            let Ok(d) = answer.await else { return };
            let _ = this.update(cx, |e, cx| {
                if let Some(o) = e.known_mut(p.0).and_then(|k| k.open.get_mut(&p.1)) {
                    o.details.insert(id, d.map_or_else(|e| Load::Failed(e.to_string()), |d| Load::Ready(Arc::new(d))));
                    e.layout(cx);
                }
            });
        })
        .detach();
    }

    // ---- Rows --------------------------------------------------------------------

    fn layout(&mut self, cx: &mut Context<Self>) {
        let mut rows = vec![];
        for (id, k) in &self.servers {
            rows.push(Row { depth: 0, node: Node::Server(*id) });
            if !self.expanded.contains(&Node::Server(*id)) {
                continue;
            }
            match &k.databases {
                Load::Waiting => rows.push(note(1, "Loading...", false)),
                Load::Failed(e) => rows.push(note(1, e, true)),
                Load::Ready(list) => {
                    if list.iter().any(|d| d.system) {
                        rows.push(Row { depth: 1, node: Node::SystemDatabases(*id) });
                        if self.expanded.contains(&Node::SystemDatabases(*id)) {
                            list.iter().filter(|d| d.system).for_each(|d| self.database_rows(*id, k, d, 2, &mut rows));
                        }
                    }
                    list.iter().filter(|d| !d.system).for_each(|d| self.database_rows(*id, k, d, 1, &mut rows));
                }
            }
        }
        self.rows = Rc::new(rows);
        cx.notify();
    }

    fn database_rows(&self, id: u32, k: &Known, d: &Database, depth: u8, rows: &mut Vec<Row>) {
        let p: Place = (id, d.name.as_str().into());
        let node = Node::Database(p.clone());
        let open = self.expanded.contains(&node);
        rows.push(Row { depth, node });
        if !open || d.closed.is_some() {
            return;
        }
        let depth = depth + 1;
        let Some(o) = k.open.get(&p.1) else { return };
        if let Some(e) = &o.error {
            rows.push(note(depth, e, true));
        }
        let Some(c) = &o.catalog else {
            if o.reading {
                rows.push(note(depth, "Loading...", false));
            }
            return;
        };
        if !c.complete {
            rows.push(note(depth, "Some objects may be missing: this login lacks VIEW DEFINITION", false));
        }
        for (f, _, kinds) in Folder::ALL {
            let count: usize = kinds.iter().map(|k| c.of_kind(*k).len()).sum();
            // The usual folders are always there, so that an empty one says so.
            if count == 0 && matches!(f, Folder::Triggers | Folder::Clr | Folder::Sequences | Folder::Synonyms | Folder::Types) {
                continue;
            }
            let node = Node::Folder(p.clone(), f);
            let open = self.expanded.contains(&node);
            rows.push(Row { depth, node });
            if open {
                for o in kinds.iter().flat_map(|k| &c.objects()[c.of_kind(*k)]) {
                    self.object_rows(&p, o.id, o.kind, depth + 1, rows);
                }
            }
        }
    }

    fn object_rows(&self, p: &Place, id: i32, kind: Kind, depth: u8, rows: &mut Vec<Row>) {
        let node = Node::Object(p.clone(), id, kind);
        let open = kind.has_details() && self.expanded.contains(&node);
        rows.push(Row { depth, node });
        if !open {
            return;
        }
        match self.opened(p).and_then(|o| o.details.get(&id)) {
            None | Some(Load::Waiting) => rows.push(note(depth + 1, "Loading...", false)),
            Some(Load::Failed(e)) => rows.push(note(depth + 1, e, true)),
            Some(Load::Ready(d)) => {
                for (g, _) in Group::ALL {
                    let count = parts(d, g).len();
                    if count == 0 {
                        continue;
                    }
                    let node = Node::Group(p.clone(), id, g);
                    let open = self.expanded.contains(&node);
                    rows.push(Row { depth: depth + 1, node });
                    if open {
                        rows.extend((0..count as u32).map(|i| Row { depth: depth + 2, node: Node::Part(p.clone(), id, g, i) }));
                    }
                }
            }
        }
    }

    /// Opens or closes a row, and starts reading what it needs.
    fn toggle(&mut self, node: &Node, cx: &mut Context<Self>) {
        if !self.can_open(node) {
            return;
        }
        if !self.expanded.remove(node) {
            self.expanded.insert(node.clone());
            match node {
                Node::Database(p) => self.open_database(p, cx),
                Node::Object(p, id, _) if !self.opened(p).is_some_and(|o| matches!(o.details.get(id), Some(Load::Ready(_)))) => {
                    self.expanded.insert(Node::Group(p.clone(), *id, Group::Columns));
                    self.read_details(p, *id, cx);
                }
                _ => {}
            }
        }
        self.layout(cx);
    }

    fn can_open(&self, node: &Node) -> bool {
        match node {
            Node::Server(_) | Node::SystemDatabases(_) | Node::Folder(..) | Node::Group(..) => true,
            Node::Database(p) => self.database(p).is_none_or(|d| d.closed.is_none()),
            Node::Object(_, _, kind) => kind.has_details(),
            Node::Part(..) | Node::Note(..) => false,
        }
    }

    fn database(&self, p: &Place) -> Option<&Database> {
        match &self.known(p.0)?.databases {
            Load::Ready(l) => l.iter().find(|d| *d.name == *p.1),
            _ => None,
        }
    }

    fn object(&self, p: &Place, id: i32, kind: Kind) -> Option<&Object> {
        self.catalog(p)?.find(id, kind)
    }

    /// Shows an object in the tree, after a search.
    fn reveal(&mut self, p: &Place, id: i32, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        (self.hits, self.searching) = (None, None);
        self.expanded.insert(Node::Server(p.0));
        if self.database(p).is_some_and(|d| d.system) {
            self.expanded.insert(Node::SystemDatabases(p.0));
        }
        self.expanded.insert(Node::Database(p.clone()));
        if let Some(f) = Folder::ALL.iter().find(|f| f.2.contains(&kind)) {
            self.expanded.insert(Node::Folder(p.clone(), f.0));
        }
        let node = Node::Object(p.clone(), id, kind);
        self.selected = Some(node.clone());
        if kind.has_details() && !self.expanded.contains(&node) {
            self.toggle(&node, cx);
        }
        self.layout(cx);
        self.show_selected();
        window.focus(&self.focus, cx);
    }

    // ---- Search --------------------------------------------------------------------

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().to_string();
        if text.trim().is_empty() {
            (self.hits, self.searching) = (None, None);
            cx.notify();
            return;
        }
        let all: Vec<(Place, Arc<Catalog>)> = self
            .servers
            .iter()
            .flat_map(|(id, k)| k.open.iter().filter_map(move |(name, o)| Some(((*id, name.clone()), o.catalog.clone()?))))
            .collect();
        let (places, catalogs): (Vec<Place>, Vec<Arc<Catalog>>) = all.into_iter().unzip();
        let only = self.only;
        let work = cx.background_executor().spawn(async move {
            let kinds = if let Only::Folder(f) = only { Some(f.kinds()) } else { None };
            let one = |c: &Arc<Catalog>| {
                let mut hits = c.search(&text, kinds, !matches!(only, Only::Folder(_)), MOST_HITS);
                if only == Only::Columns {
                    hits = c.search(&text, None, true, usize::MAX).into_iter().filter(|h| h.column.is_some()).take(MOST_HITS).collect();
                }
                hits
            };
            catalogs.iter().map(one).collect::<Vec<_>>()
        });
        self.searching = Some(cx.spawn(async move |this, cx| {
            let found = work.await;
            let _ = this.update(cx, |e, cx| {
                let hits = places.into_iter().zip(found).flat_map(|(p, h)| h.into_iter().map(move |h| (p.clone(), h)));
                e.hits = Some(Rc::new(hits.collect()));
                e.scroll.scroll_to_item(0, ScrollStrategy::Top);
                e.selected_hit = 0;
                e.selected = e.hits.as_ref().and_then(|h| h.first()).and_then(|(p, h)| e.hit_node(p, *h));
                cx.notify();
            });
        }));
    }

    fn hit_node(&self, p: &Place, h: Hit) -> Option<Node> {
        let o = self.catalog(p)?.objects().get(h.object as usize)?;
        Some(Node::Object(p.clone(), o.id, o.kind))
    }

    // ---- Keyboard and mouse ----------------------------------------------------------

    fn count(&self) -> usize {
        self.hits.as_ref().map_or(self.rows.len(), |h| h.len())
    }

    fn node_at(&self, i: usize) -> Option<Node> {
        match &self.hits {
            Some(h) => h.get(i).and_then(|(p, h)| self.hit_node(p, *h)),
            None => self.rows.get(i).map(|r| r.node.clone()),
        }
    }

    fn selected_at(&self) -> Option<usize> {
        if self.hits.is_some() {
            return Some(self.selected_hit);
        }
        let node = self.selected.as_ref()?;
        (0..self.count()).find(|i| self.node_at(*i).as_ref() == Some(node))
    }

    fn show_selected(&self) {
        if let Some(i) = self.selected_at() {
            self.scroll.scroll_to_item(i, ScrollStrategy::Center);
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let last = self.count().saturating_sub(1);
        let at = self.selected_at().map_or(0, |i| i.saturating_add_signed(by).min(last));
        (self.selected, self.selected_hit) = (self.node_at(at), at);
        self.scroll.scroll_to_item(at, ScrollStrategy::Top);
        cx.notify();
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        if m.control || m.alt || m.shift {
            return;
        }
        const PAGE: isize = 20;
        match e.keystroke.key.as_str() {
            "up" => self.step(-1, cx),
            "down" => self.step(1, cx),
            "pageup" => self.step(-PAGE, cx),
            "pagedown" => self.step(PAGE, cx),
            "home" => self.step(isize::MIN, cx),
            "end" => self.step(isize::MAX, cx),
            "enter" => self.open_selected(window, cx),
            "escape" if self.hits.is_some() => {
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
                (self.hits, self.searching) = (None, None);
                cx.notify();
            }
            "right" | "left" if self.hits.is_none() => {
                let Some(node) = self.selected.clone() else { return };
                let (open, right) = (self.expanded.contains(&node), e.keystroke.key == "right");
                match (right, open) {
                    (true, false) if self.can_open(&node) => self.toggle(&node, cx),
                    (true, _) => self.step(1, cx),
                    (false, true) => self.toggle(&node, cx),
                    (false, false) => {
                        // To the row this one is in.
                        let Some(i) = self.selected_at() else { return };
                        let depth = self.rows[i].depth;
                        if let Some(up) = self.rows[..i].iter().rposition(|r| r.depth < depth) {
                            self.step(up as isize - i as isize, cx);
                        }
                    }
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected.clone() {
            Some(Node::Object(p, id, kind)) if self.hits.is_some() => self.reveal(&p, id, kind, window, cx),
            Some(n) => self.toggle(&n, cx),
            None => {}
        }
    }

    // ---- What rows show ---------------------------------------------------------------

    pub fn has_servers(&self) -> bool {
        !self.servers.is_empty()
    }

    /// A short sign for the kind, the text, and more in grey.
    fn shown(&self, node: &Node) -> (&'static str, SharedString, SharedString) {
        let count = |n: usize| SharedString::from(format!("({})", grouped(n as u64)));
        match node {
            Node::Server(id) => {
                let Some(k) = self.known(*id) else { return Default::default() };
                let user = k.login.profile.user.clone().unwrap_or_else(|| "Windows sign-in".into());
                ("", k.login.profile.server.clone().into(), user.into())
            }
            Node::SystemDatabases(_) => ("", "System databases".into(), "".into()),
            Node::Database(p) => {
                let closed = self.database(p).and_then(|d| d.closed.clone()).map(|c| format!("({c})"));
                let busy = self.opened(p).is_some_and(|o| o.reading);
                ("DB", p.1.to_string().into(), closed.or(busy.then(|| "reading...".into())).unwrap_or_default().into())
            }
            Node::Folder(p, f) => {
                let n = self.catalog(p).map_or(0, |c| f.kinds().iter().map(|k| c.of_kind(*k).len()).sum());
                ("", Folder::ALL.iter().find(|x| x.0 == *f).map_or("", |x| x.1).into(), count(n))
            }
            Node::Object(p, id, kind) => {
                let title = self.object(p, *id, *kind).map(Object::title).unwrap_or_default();
                let more = if *kind == Kind::TableFunction { "returns a table" } else { "" };
                (sign(*kind), title.into(), more.into())
            }
            Node::Group(p, id, g) => {
                let n = self.details(p, *id).map_or(0, |d| parts(d, *g).len());
                ("", Group::ALL.iter().find(|x| x.0 == *g).map_or("", |x| x.1).into(), count(n))
            }
            Node::Part(p, id, g, i) => {
                let part = self.details(p, *id).and_then(|d| parts(d, *g).into_iter().nth(*i as usize));
                let (name, more) = part.unwrap_or_default();
                ("", name.into(), more.into())
            }
            Node::Note(t, _) => ("", t.clone(), "".into()),
        }
    }

    fn details(&self, p: &Place, id: i32) -> Option<&Arc<Details>> {
        match self.opened(p)?.details.get(&id)? {
            Load::Ready(d) => Some(d),
            _ => None,
        }
    }

    /// The name of a row as it is written in SQL. The columns folder gives all
    /// columns, as in SSMS.
    fn sql_name(&self, node: &Node) -> Option<String> {
        match node {
            Node::Database(p) => Some(quote(&p.1)),
            Node::Object(p, id, kind) => self.object(p, *id, *kind).map(Object::quoted),
            Node::Group(p, id, Group::Columns) => {
                let d = self.details(p, *id)?;
                Some(d.columns.iter().map(|c| quote(&c.name)).collect::<Vec<_>>().join(", "))
            }
            Node::Part(p, id, g, i) => parts(self.details(p, *id)?, *g).into_iter().nth(*i as usize).map(|x| quote(&x.0)),
            _ => None,
        }
    }

    /// The database and object that a command is about.
    /// The open tab may have changed.
    pub fn stand_beside(&mut self, tab: Option<(Login, String)>) {
        self.beside = tab;
    }

    /// The database that a command is about: the selected one, or that of the open tab.
    /// Not if another server is selected, because then it is not clear which is meant.
    fn place(&self) -> Option<Place> {
        if let Some((p, _)) = self.target() {
            return Some(p);
        }
        let (login, database) = self.beside.as_ref()?;
        let id = self.server_of(login)?;
        let other = matches!(self.selected, Some(Node::Server(s) | Node::SystemDatabases(s)) if s != id);
        (!other && !database.is_empty()).then(|| (id, database.as_str().into()))
    }

    fn target(&self) -> Option<(Place, Option<Object>)> {
        Some(match self.selected.as_ref()? {
            Node::Database(p) | Node::Folder(p, _) => (p.clone(), None),
            Node::Object(p, id, kind) => (p.clone(), self.object(p, *id, *kind).cloned()),
            Node::Group(p, id, _) | Node::Part(p, id, _, _) => (p.clone(), self.catalog(p)?.object(*id).cloned()),
            _ => return None,
        })
    }

    // ---- Commands ----------------------------------------------------------------------

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.selected.clone() {
            Some(Node::Database(p) | Node::Folder(p, _) | Node::Object(p, ..) | Node::Group(p, ..) | Node::Part(p, ..)) => {
                self.read_catalog(&p, cx)
            }
            Some(Node::Server(id) | Node::SystemDatabases(id)) => {
                self.read_databases(id, cx);
                let open: Vec<Place> = self.known(id).map(|k| k.open.keys().map(|n| (id, n.clone())).collect()).unwrap_or_default();
                open.iter().for_each(|p| self.read_catalog(p, cx));
            }
            _ => {
                let all: Vec<u32> = self.servers.iter().map(|s| s.0).collect();
                all.into_iter().for_each(|id| self.read_databases(id, cx));
            }
        }
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        let id = match &self.selected {
            Some(Node::Server(id) | Node::SystemDatabases(id)) => *id,
            Some(Node::Database(p) | Node::Folder(p, _) | Node::Object(p, ..) | Node::Group(p, ..) | Node::Part(p, ..)) => p.0,
            _ => return,
        };
        self.servers.retain(|s| s.0 != id);
        self.selected = None;
        if self.hits.is_some() {
            self.find(cx);
        }
        self.layout(cx);
    }

    pub fn copy_name(&self, cx: &mut Context<Self>) {
        if let Some(name) = self.selected.as_ref().and_then(|n| self.sql_name(n)) {
            cx.write_to_clipboard(ClipboardItem::new_string(name));
        }
    }

    /// The server that a command is about while the keyboard is in the tree.
    pub fn server_at_hand(&self, window: &Window, cx: &App) -> Option<Login> {
        let id = match self.selected.as_ref().filter(|_| self.focus.contains_focused(window, cx))? {
            Node::Server(id) | Node::SystemDatabases(id) => *id,
            Node::Database(p) | Node::Folder(p, _) | Node::Object(p, ..) | Node::Group(p, ..) | Node::Part(p, ..) => p.0,
            _ => return None,
        };
        self.known(id).map(|k| k.login.clone())
    }

    pub fn query_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.place() {
            Some(p) => self.open_text(&p, String::new(), false, cx),
            None => no_database(window, cx),
        }
    }

    fn open_text(&self, p: &Place, text: String, run: bool, cx: &mut Context<Self>) {
        if let Some(k) = self.known(p.0) {
            cx.emit(ExplorerEvent::Open { login: Box::new(k.login.clone()), database: p.1.to_string(), text, run });
        }
    }

    /// Writes a statement or script for the selected object in a new tab.
    pub fn script(&mut self, what: What, window: &mut Window, cx: &mut Context<Self>) {
        let Some((p, Some(o))) = self.target() else {
            nothing(window, cx);
            return;
        };
        self.script_object(p, o, what, window, cx);
    }

    fn script_object(&mut self, p: Place, o: Object, what: What, window: &mut Window, cx: &mut Context<Self>) {
        let Some(k) = self.known(p.0) else { return };
        let fits = match what {
            What::Create | What::Drop => true,
            What::Alter => o.kind.is_module(),
            What::Execute => matches!(o.kind, Kind::Procedure | Kind::ScalarFunction | Kind::TableFunction),
            _ => matches!(o.kind, Kind::Table | Kind::View),
        };
        if !fits {
            notice(format!("That does not work for a {}.", o.kind.name()), false, window, cx);
            return;
        }
        let (server, database) = (k.server.clone(), p.1.to_string());
        let work = self.engine.spawn(async move {
            Ok::<_, tds::Error>(match what {
                What::Create => server.script(&database, &o, How::Create).await?,
                What::Alter => server.script(&database, &o, How::Alter).await?,
                What::Execute => server.execute(&database, &o).await?,
                What::Drop => format!("USE {}\nGO\n{}\n", quote(&database), Server::drop_object(&o)),
                What::Top | What::Select | What::Insert | What::Update | What::Delete => {
                    let d = server.details(&database, o.id).await?;
                    match what {
                        What::Insert => d.insert(),
                        What::Update => d.update(),
                        What::Delete => d.delete(),
                        _ => d.select_top(TOP),
                    }
                }
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(text) = work.await else { return };
            let _ = this.update_in(cx, |e, window, cx| match text {
                Ok(t) => e.open_text(&p, t, what == What::Top, cx),
                Err(e) => notice(format!("The script could not be made: {e}"), true, window, cx),
            });
        })
        .detach();
    }

    pub fn edit_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((p, Some(object))) = self.target() else {
            nothing(window, cx);
            return;
        };
        if object.kind != Kind::Table {
            notice(format!("The rows of a {} cannot be edited, only those of a table.", object.kind.name()), false, window, cx);
            return;
        }
        if let Some(k) = self.known(p.0) {
            cx.emit(ExplorerEvent::Edit { login: Box::new(k.login.clone()), server: k.server.clone(), database: p.1.to_string(), object });
        }
    }

    pub fn top_queries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.place() else { return no_database(window, cx) };
        if let Some(k) = self.known(p.0) {
            cx.emit(ExplorerEvent::TopQueries { login: Box::new(k.login.clone()), server: k.server.clone(), database: p.1.to_string() });
        }
    }

    /// Shows the tables around the chosen one, or all of the database.
    pub fn diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.place() else { return no_database(window, cx) };
        let table = self.target().and_then(|t| t.1).filter(|o| o.kind == Kind::Table);
        if let Some(k) = self.known(p.0) {
            cx.emit(ExplorerEvent::Diagram {
                login: Box::new(k.login.clone()),
                server: k.server.clone(),
                database: p.1.to_string(),
                table,
            });
        }
    }

    pub fn users(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.place() else { return no_database(window, cx) };
        if let Some(k) = self.known(p.0) {
            cx.emit(ExplorerEvent::Users { login: Box::new(k.login.clone()), server: k.server.clone(), database: p.1.to_string() });
        }
    }

    /// Lets somebody choose what to compare the chosen database with: any other one of
    /// the servers in the tree.
    pub fn compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.place() else { return no_database(window, cx) };
        let Some(k) = self.known(p.0) else { return };
        let first = meta::schemas::Place { server: k.server.clone(), database: p.1.to_string() };
        let mut items = vec![];
        for (id, k) in &self.servers {
            let Load::Ready(all) = &k.databases else { continue };
            for d in all.iter().filter(|d| d.closed.is_none() && (*id != p.0 || d.name != *p.1)) {
                items.push((
                    d.system,
                    Item { label: d.name.clone().into(), detail: k.login.profile.title().to_string().into(), value: (*id, d.name.clone()) },
                ));
            }
        }
        // Those of SQL Server itself are hardly ever meant.
        items.sort_by_key(|i| i.0);
        let me = cx.entity().downgrade();
        let choose = move |(id, database): (u32, String), _: &mut Window, cx: &mut App| {
            let first = first.clone();
            let _ = me.update(cx, |e, cx| {
                let Some(k) = e.known(id) else { return };
                let second = meta::schemas::Place { server: k.server.clone(), database };
                cx.emit(ExplorerEvent::Compare { login: Box::new(k.login.clone()), first, second });
            });
        };
        picker::open(
            "Compare with (connect to a server to see its databases here)",
            items.into_iter().map(|i| i.1).collect(),
            None,
            choose,
            window,
            cx,
        );
    }

    /// Opens the designer for the chosen table, or for a new one.
    pub fn design(&mut self, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.place() else { return no_database(window, cx) };
        let object = if new { None } else { self.target().and_then(|t| t.1) };
        if !new && object.as_ref().is_none_or(|o| o.kind != Kind::Table) {
            notice("Choose a table first. Other objects are changed with a script.".into(), false, window, cx);
            return;
        }
        if let Some(k) = self.known(p.0) {
            cx.emit(ExplorerEvent::Design {
                login: Box::new(k.login.clone()),
                server: k.server.clone(),
                database: p.1.to_string(),
                object,
            });
        }
    }

    pub fn generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.place() else { return no_database(window, cx) };
        let (Some(k), Some(c)) = (self.known(p.0), self.catalog(&p)) else {
            notice("The names of this database are not there yet. Open it first.".into(), false, window, cx);
            return;
        };
        let (server, catalog, me, engine) = (k.server.clone(), c.clone(), cx.entity().downgrade(), self.engine.clone());
        let database = p.1.to_string();
        generate::open(
            engine,
            server,
            database,
            catalog,
            move |text, cx| {
                let _ = me.update(cx, |e, cx| e.open_text(&p, text, false, cx));
            },
            window,
            cx,
        );
    }

    /// What the dialogs for backups need to know about a server.
    fn backup_place(&self, id: u32, cx: &mut Context<Self>) -> Option<backup::Place> {
        let k = self.known(id)?;
        let (to_tab, done) = (cx.entity().downgrade(), cx.entity().downgrade());
        Some(backup::Place {
            engine: self.engine.clone(),
            server: k.server.clone(),
            production: k.login.profile.production,
            to_tab: Rc::new(move |text, cx| {
                let _ = to_tab.update(cx, |e, cx| e.open_text(&(id, "master".into()), text, false, cx));
            }),
            done: Rc::new(move |cx| {
                let _ = done.update(cx, |e, cx| e.read_databases(id, cx));
            }),
        })
    }

    pub fn back_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.place() else { return no_database(window, cx) };
        if let Some(place) = self.backup_place(p.0, cx) {
            backup::back_up(place, p.1.to_string(), window, cx);
        }
    }

    /// Imports into the chosen table, or into a new one of the chosen database.
    pub fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.import_place(cx) {
            Some((place, database, table)) => crate::import::open(place, database, table, window, cx),
            None => no_database(window, cx),
        }
    }

    fn import_place(&self, cx: &mut Context<Self>) -> Option<(backup::Place, String, Option<String>)> {
        let (p, object) = (self.place()?, self.target().and_then(|t| t.1));
        let place = self.backup_place(p.0, cx)?;
        let (me, at) = (cx.entity().downgrade(), p.clone());
        let done = Rc::new(move |cx: &mut App| {
            let _ = me.update(cx, |e, cx| e.read_catalog(&at, cx));
        });
        let table = object.filter(|o| o.kind == Kind::Table).map(|o| format!("{}.{}", quote(&o.schema), quote(&o.name)));
        Some((backup::Place { done, ..place }, p.1.to_string(), table))
    }

    /// Goes on as if somebody had chosen this file.
    #[cfg(test)]
    pub fn import_file(&mut self, file: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        let (place, database, table) = self.import_place(cx).unwrap();
        crate::import::open_file(place, database, table, file.to_path_buf(), window, cx);
    }

    /// Databases as files: of the chosen database, or a new one on the chosen server.
    pub fn files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (id, database) = match (&self.selected, self.place()) {
            (Some(Node::Server(id) | Node::SystemDatabases(id)), _) => (*id, None),
            (_, Some(p)) => (p.0, Some(p.1.to_string())),
            _ => return no_database(window, cx),
        };
        if let Some(place) = self.backup_place(id, cx) {
            crate::dac_view::open(place, database, window, cx);
        }
    }

    pub fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = match &self.selected {
            Some(Node::Server(id) | Node::SystemDatabases(id)) => Some(*id),
            _ => self.place().map(|p| p.0),
        };
        match id.and_then(|id| self.backup_place(id, cx)) {
            Some(place) => backup::restore(place, window, cx),
            None => no_database(window, cx),
        }
    }

    #[cfg(test)]
    pub fn shown_rows(&self) -> Vec<String> {
        let line = |n: &Node, depth: u8| {
            let (_, name, more) = self.shown(n);
            format!("{}{name}{}{more}", "  ".repeat(depth.into()), if more.is_empty() { "" } else { " " })
        };
        match &self.hits {
            Some(_) => (0..self.count()).filter_map(|i| self.node_at(i)).map(|n| line(&n, 0)).collect(),
            None => self.rows.iter().map(|r| line(&r.node, r.depth)).collect(),
        }
    }

    #[cfg(test)]
    pub fn selected_row(&self) -> usize {
        self.selected_at().unwrap_or(0)
    }

    #[cfg(test)]
    pub fn is_reading(&self) -> bool {
        self.searching.as_ref().is_some_and(|s| !s.is_ready())
            || self.servers.iter().any(|(_, k)| {
                k.listing > 0
                    || k.is_recovering()
                    || k.open.values().any(|o| o.reading || o.details.values().any(|d| matches!(d, Load::Waiting)))
            })
    }

    #[cfg(test)]
    pub fn click(&mut self, name: &str, open: bool, cx: &mut Context<Self>) {
        let all: Vec<Node> = (0..self.count()).filter_map(|i| self.node_at(i)).collect();
        let node = all.into_iter().find(|n| self.shown(n).1 == name).unwrap_or_else(|| panic!("no {name} in {:#?}", self.shown_rows()));
        self.selected = Some(node.clone());
        if open {
            self.toggle(&node, cx);
        }
    }

    // ---- Drawing -----------------------------------------------------------------------

    fn row(&self, i: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (node, depth) = match &self.hits {
            Some(_) => (self.node_at(i)?, 0),
            None => self.rows.get(i).map(|r| (r.node.clone(), r.depth))?,
        };
        let (_, mut name, mut more) = self.shown(&node);
        if let Some((p, h)) = self.hits.as_ref().and_then(|h| h.get(i)) {
            more = p.1.to_string().into();
            if let (Some(c), Some(o)) = (h.column, self.catalog(p).and_then(|c| c.objects().get(h.object as usize)))
                && let Some(c) = self.catalog(p)?.columns(o.id).nth(c as usize)
            {
                name = format!("{}  {}", c.name, c.type_name).into();
                more = o.title().into();
            }
        }
        let t = cx.theme();
        let (muted, hover, pick, danger) = (t.muted_foreground, t.list_hover, t.selection, t.danger);
        let production = matches!(&node, Node::Server(id) if self.known(*id).is_some_and(|k| k.login.profile.production));
        let closed = matches!(&node, Node::Database(p) if self.database(p).is_some_and(|d| d.closed.is_some()));
        let selected = if self.hits.is_some() { self.selected_hit == i } else { self.selected.as_ref() == Some(&node) };
        let arrow = match (self.hits.is_none() && self.can_open(&node), self.expanded.contains(&node)) {
            (false, _) => None,
            (_, true) => Some(IconName::ChevronDown),
            (_, false) => Some(IconName::ChevronRight),
        };
        let picture = self.picture(&node, cx);
        let color = match &node {
            Node::Note(_, true) => danger,
            Node::Note(..) => muted,
            _ if production => danger,
            _ if closed => muted,
            _ => t.foreground,
        };
        let (a, b, dragged) = (node.clone(), node.clone(), self.sql_name(&node));
        let kind = match &node {
            Node::Server(_) => "Server ",
            Node::Database(_) => "Database ",
            Node::Object(_, _, k) => spoken_kind(*k),
            _ => "",
        };
        let spoken = format!("{kind}{name} {more}").trim_end().to_string();
        let opens = self.hits.is_none() && self.can_open(&node);
        let row = div()
            .id(i)
            .role(Role::TreeItem)
            .aria_label(spoken)
            .aria_level(usize::from(depth) + 1)
            .aria_selected(selected)
            .when(opens, |d| d.aria_expanded(self.expanded.contains(&node)))
            .when(selected, |d| d.aria_active_descendant())
            .flex()
            .items_center()
            .gap_1()
            .h(px(ROW))
            .w_full()
            .pl(px(6.0 + f32::from(depth) * 14.0))
            .pr_2()
            .text_color(color)
            .hover(|s| s.bg(hover))
            .when(selected, |d| d.bg(pick))
            .child(div().flex_none().w(px(14.0)).text_color(muted).children(arrow.map(|a| Icon::new(a).xsmall())))
            .children(picture.map(|(icon, color)| {
                let color = if closed { muted } else { color };
                div().flex_none().w(px(18.0)).text_color(color).child(Icon::new(icon).xsmall())
            }))
            .child(div().flex_initial().min_w_0().truncate().child(name))
            .child(div().flex_1().min_w(px(20.0)).truncate().text_xs().text_color(muted).child(more))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |e, _, window, cx| {
                    window.focus(&e.focus, cx);
                    (e.selected, e.selected_hit) = (Some(b.clone()), i);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |e, c: &ClickEvent, window, cx| {
                window.focus(&e.focus, cx);
                (e.selected, e.selected_hit) = (Some(a.clone()), i);
                // The arrow opens at once, the name with a double click.
                let on_arrow = c.position().x - e.scroll_left() < px(6.0 + f32::from(depth) * 14.0 + 16.0);
                if c.click_count() == 2 || on_arrow && c.click_count() == 1 {
                    e.open_selected(window, cx);
                }
                cx.notify();
            }));
        Some(match dragged {
            Some(d) => row.on_drag(Dragged(d.into()), |d, _, _, cx| cx.new(|_| d.clone())).into_any_element(),
            None => row.into_any_element(),
        })
    }

    /// What stands before a name. Each kind has a color of its own, so that one finds
    /// it without reading.
    fn picture(&self, node: &Node, cx: &App) -> Option<(IconName, Hsla)> {
        let t = cx.theme();
        let of_folder = |f: Folder| match f {
            Folder::Tables => (IconName::Table2, t.blue),
            Folder::Views => (IconName::Eye, t.cyan),
            Folder::Procedures => (IconName::ScrollText, t.magenta),
            Folder::Functions => (IconName::SquareFunction, t.yellow),
            Folder::Types => (IconName::Shapes, t.green),
            Folder::Sequences => (IconName::ListOrdered, t.green),
            Folder::Synonyms => (IconName::Link, t.muted_foreground),
            Folder::Triggers => (IconName::Zap, t.warning),
            Folder::Clr => (IconName::Binary, t.muted_foreground),
        };
        Some(match node {
            Node::Server(id) => {
                let p = &self.known(*id)?.login.profile;
                (IconName::Server, if p.production { t.danger } else { p.color.map_or(t.primary, |c| crate::connect::shade(c, cx)) })
            }
            Node::SystemDatabases(_) => (IconName::Folder, t.muted_foreground),
            Node::Database(_) => (IconName::Database, t.yellow),
            Node::Folder(_, f) => (of_folder(*f).0, t.muted_foreground),
            Node::Object(_, _, Kind::Trigger) => of_folder(Folder::Triggers),
            Node::Object(_, _, k) => of_folder(Folder::ALL.iter().find(|f| f.2.contains(k))?.0),
            Node::Group(_, _, g) => {
                let icon = match g {
                    Group::Columns => IconName::Columns3,
                    Group::Keys => IconName::KeyRound,
                    Group::Constraints => IconName::ShieldCheck,
                    Group::Indexes => IconName::ListOrdered,
                    Group::Triggers => IconName::Zap,
                };
                (icon, t.muted_foreground)
            }
            Node::Part(..) | Node::Note(..) => return None,
        })
    }

    /// Where the list starts in the window.
    fn scroll_left(&self) -> Pixels {
        self.scroll.0.borrow().base_handle.bounds().origin.x
    }
}

/// What one can do with a row of the tree. What is used most comes first and has a
/// picture; the scripts are behind one line.
fn menu_of(
    node: Option<Node>,
    target: Option<Option<Object>>,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(node) = node else { return menu };
    if let Node::Server(_) = node {
        return menu
            .menu_with_icon("Activity", IconName::Activity, Box::new(ShowActivity))
            .menu_with_icon("Watch its queries", IconName::Radio, Box::new(ShowTrace))
            .menu_with_icon("Jobs of SQL Server Agent", IconName::CalendarClock, Box::new(ShowJobs))
            .menu_with_icon("Logins and server roles", IconName::Users, Box::new(ShowLogins))
            .separator()
            .menu("Restore a database...", Box::new(RestoreBackup))
            .menu("Database files (DACPAC, BACPAC)...", Box::new(DatabaseFiles))
            .separator()
            .menu_with_icon("Refresh", IconName::RefreshCw, Box::new(RefreshExplorer))
            .menu_with_icon("Remove from the list", IconName::Close, Box::new(Disconnect));
    }
    let Some(object) = target else { return menu.menu_with_icon("Refresh", IconName::RefreshCw, Box::new(RefreshExplorer)) };
    let mut menu = menu;
    if let Some(o) = object {
        let kind = o.kind;
        let rows = matches!(kind, Kind::Table | Kind::View);
        if rows {
            menu = menu.menu_with_icon("Select top 1000 rows", IconName::Play, Box::new(SelectTop));
        }
        if kind == Kind::Table {
            menu = menu
                .menu_with_icon("Edit rows...", IconName::Rows3, Box::new(EditRows))
                .menu_with_icon("Design...", IconName::Columns3, Box::new(DesignTable))
                .menu_with_icon("Diagram", IconName::Workflow, Box::new(ShowDiagram))
                .menu_with_icon("Import a text file (CSV)...", IconName::Upload, Box::new(ImportFile));
        }
        if kind.is_module() {
            menu = menu.menu_with_icon("Change (script as ALTER)", IconName::FileCode, Box::new(ScriptAlter));
        }
        let runs = matches!(kind, Kind::Procedure | Kind::ScalarFunction | Kind::TableFunction);
        if runs {
            menu = menu.menu_with_icon("Run (script as EXEC)", IconName::Play, Box::new(ScriptExecute));
        }
        menu = menu.separator().submenu_with_icon(Some(Icon::new(IconName::FileCode)), "Script as", window, cx, move |menu, _, _| {
            let menu = menu.menu("CREATE", Box::new(ScriptCreate)).menu("DROP", Box::new(ScriptDrop));
            if !rows {
                return menu;
            }
            menu.separator()
                .menu("SELECT", Box::new(ScriptSelect))
                .menu("INSERT", Box::new(ScriptInsert))
                .menu("UPDATE", Box::new(ScriptUpdate))
                .menu("DELETE", Box::new(ScriptDelete))
        });
        menu = menu.menu("Copy name", Box::new(CopyName));
    } else {
        menu = menu.menu_with_icon("New query", IconName::Plus, Box::new(QueryHere));
        if let Node::Database(_) | Node::Folder(_, Folder::Tables) = &node {
            menu = menu
                .menu_with_icon("New table...", IconName::Table2, Box::new(NewTable))
                .menu_with_icon("Diagram", IconName::Workflow, Box::new(ShowDiagram))
                .menu_with_icon("Import a text file (CSV)...", IconName::Upload, Box::new(ImportFile));
        }
        menu = menu.menu_with_icon("Script many objects...", IconName::FileCode, Box::new(GenerateScripts)).separator();
        if let Node::Database(_) = &node {
            menu = menu
                .menu_with_icon("Queries that took the most time", IconName::Timer, Box::new(TopQueries))
                .menu_with_icon("Users, roles and permissions", IconName::Users, Box::new(ShowUsers))
                .menu_with_icon("Compare with another database...", IconName::ArrowLeftRight, Box::new(CompareSchemas))
                .separator()
                .submenu_with_icon(Some(Icon::new(IconName::Archive)), "Back up and restore", window, cx, |menu, _, _| {
                    menu.menu("Back up...", Box::new(BackUp))
                        .menu("Restore...", Box::new(RestoreBackup))
                        .menu("Database files (DACPAC, BACPAC)...", Box::new(DatabaseFiles))
                })
                .separator();
        }
    }
    menu.menu_with_icon("Refresh", IconName::RefreshCw, Box::new(RefreshExplorer))
}

/// What to write about an object.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum What {
    Top,
    Create,
    Alter,
    Drop,
    Select,
    Insert,
    Update,
    Delete,
    Execute,
}

fn nothing(window: &mut Window, cx: &mut App) {
    notice("Choose a table, view or another object in the list of servers first.".into(), false, window, cx);
}

fn no_database(window: &mut Window, cx: &mut App) {
    notice("Choose a database in the list of servers first.".into(), false, window, cx);
}

fn note(depth: u8, text: &str, error: bool) -> Row {
    Row { depth, node: Node::Note(text.to_string().into(), error) }
}

fn sign(k: Kind) -> &'static str {
    match k {
        Kind::Table => "TB",
        Kind::View => "VW",
        Kind::Procedure => "SP",
        Kind::ScalarFunction | Kind::TableFunction => "FN",
        Kind::Clr => "NET",
        Kind::Trigger | Kind::DatabaseTrigger => "TR",
        Kind::TableType | Kind::Type => "TY",
        Kind::Sequence => "SQ",
        Kind::Synonym => "SY",
    }
}

/// Names in a group of a table, each with something about it.
fn parts(d: &Details, g: Group) -> Vec<(String, String)> {
    let key = |name: &str| d.indexes.iter().any(|i| i.kind == IndexKind::PrimaryKey && i.keys.iter().any(|k| k.0 == name));
    let columns = |list: &[(String, bool)]| list.iter().map(|k| k.0.as_str()).collect::<Vec<_>>().join(", ");
    match g {
        Group::Columns => d
            .columns
            .iter()
            .map(|c| {
                let mut more = vec![];
                if key(&c.name) {
                    more.push("key".to_string());
                }
                more.push(if c.computed.is_some() { "computed".into() } else { c.type_name.clone() });
                if c.identity.is_some() {
                    more.push("identity".into());
                }
                more.push(if c.nullable { "null".into() } else { "not null".into() });
                (c.name.clone(), more.join(", "))
            })
            .collect(),
        Group::Keys => {
            let keys = d.indexes.iter().filter(|i| i.kind != IndexKind::Index);
            let keys = keys.map(|i| {
                let what = if i.kind == IndexKind::PrimaryKey { "primary" } else { "unique" };
                (i.name.clone(), format!("{what}: {}", columns(&i.keys)))
            });
            keys.chain(d.foreign_keys.iter().map(|f| (f.name.clone(), format!("{} to {}", f.columns.join(", "), f.target)))).collect()
        }
        Group::Constraints => {
            let defaults = d.columns.iter().filter_map(|c| c.default.as_ref().map(|t| (c, t)));
            let defaults =
                defaults.map(|(c, t)| (if t.name.is_empty() { format!("default of {}", c.name) } else { t.name.clone() }, t.text.clone()));
            d.checks.iter().map(|c| (c.name.clone(), c.text.clone())).chain(defaults).collect()
        }
        Group::Indexes => {
            let own = d.indexes.iter().filter(|i| i.kind == IndexKind::Index);
            own.map(|i| {
                let mut more = vec![];
                more.extend(i.unique.then_some("unique"));
                more.push(if i.clustered { "clustered" } else { "nonclustered" });
                more.extend(i.columnstore.then_some("columnstore"));
                let list = columns(&i.keys);
                (i.name.clone(), if list.is_empty() { more.join(" ") } else { format!("{}: {list}", more.join(" ")) })
            })
            .collect()
        }
        Group::Triggers => {
            d.triggers.iter().map(|t| (t.name.clone(), if t.disabled { "disabled".into() } else { String::new() })).collect()
        }
    }
}

fn spoken_kind(k: Kind) -> &'static str {
    match k {
        Kind::Table => "Table ",
        Kind::View => "View ",
        Kind::Procedure => "Procedure ",
        Kind::ScalarFunction | Kind::TableFunction => "Function ",
        Kind::Clr => ".NET object ",
        Kind::Trigger | Kind::DatabaseTrigger => "Trigger ",
        Kind::TableType => "Table type ",
        Kind::Type => "Type ",
        Kind::Sequence => "Sequence ",
        Kind::Synonym => "Synonym ",
    }
}

impl Render for Explorer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.drawn += 1;
        }
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let count = self.count();
        let list = uniform_list(
            "objects",
            count,
            cx.processor(|e: &mut Self, range: std::ops::Range<usize>, _, cx| range.filter_map(|i| e.row(i, cx)).collect::<Vec<_>>()),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let me = cx.entity().downgrade();
        let choice = |id: &'static str, only: Only, cx: &mut Context<Self>| {
            let b = Button::new(id).label(id).xsmall().aria_selected(self.only == only);
            let b = if self.only == only { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |e, _, _, cx| {
                e.only = only;
                e.find(cx);
            }))
        };
        let choices = self.hits.is_some().then(|| {
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .pt_1()
                .child(choice("All", Only::All, cx))
                .child(choice("Tables", Only::Folder(Folder::Tables), cx))
                .child(choice("Views", Only::Folder(Folder::Views), cx))
                .child(choice("Procedures", Only::Folder(Folder::Procedures), cx))
                .child(choice("Functions", Only::Folder(Folder::Functions), cx))
                .child(choice("Columns", Only::Columns, cx))
        });
        let act = |id: &'static str, icon: IconName, tip: &'static str, action: fn() -> Box<dyn Action>| {
            Button::new(id).icon(Icon::new(icon)).accessibility_label(tip).tooltip(tip).xsmall().ghost().on_click(cx.listener(
                move |e, _, window, cx| {
                    window.focus(&e.focus, cx);
                    window.dispatch_action(action(), cx);
                },
            ))
        };
        let head = div()
            .flex()
            .items_center()
            .gap_1()
            .pb_2()
            .child(div().flex_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child("SERVERS"))
            .child(act("tree-refresh", IconName::RefreshCw, "Read everything again (F5)", || Box::new(RefreshExplorer)))
            .child(act("tree-connect", IconName::Plus, "Connect to a server (Ctrl+Shift+N)", || Box::new(NewConnection)));
        let empty = if self.servers.is_empty() {
            Some("Servers appear here when a tab connects.")
        } else if self.hits.is_some() && count == 0 {
            Some("Nothing found in the databases that are open here.")
        } else {
            None
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(border)
            .bg(cx.theme().sidebar)
            .child(
                div()
                    .flex_none()
                    .p_2()
                    .child(head)
                    .child(Input::new(&self.search).small().prefix(Icon::new(IconName::Search).xsmall().text_color(muted)))
                    .children(choices),
            )
            .children(empty.map(|t| div().p_3().text_color(muted).child(t)))
            .child(
                div()
                    .id("explorer")
                    .role(Role::Tree)
                    .aria_label("Objects")
                    .debug_selector(|| "explorer-list".into())
                    .flex_1()
                    .min_h_0()
                    .key_context("Explorer")
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(|e, k: &KeyDownEvent, window, cx| e.key(k, window, cx)))
                    .child(list)
                    .context_menu(move |menu, window, cx| {
                        let Some(e) = me.upgrade() else { return menu };
                        let e = e.read(cx);
                        let (focus, node, target) = (e.focus.clone(), e.selected.clone(), e.target().map(|t| t.1));
                        menu_of(node, target, menu.action_context(focus), window, cx)
                    }),
            )
    }
}
