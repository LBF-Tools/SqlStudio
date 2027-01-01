//! Tables and their foreign keys as a picture.
//!
//! Tables that belong together stand in columns: whatever others refer to is on
//! the left of them. Groups that have nothing to do with each other are packed
//! side by side. Everything is worked out from names that are known already.

use crate::catalog::{Catalog, Kind};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

/// The size of a table's card, and of the room around it. It is as wide as the names
/// in its column of tables need, within these two.
const NARROWEST: f32 = 230.0;
const WIDEST: f32 = 380.0;
/// On both sides of the text in a card, and between a column and its type.
pub const PAD: f32 = 9.0;
pub const TITLE: f32 = 12.5;
pub const NAME: f32 = 11.0;
pub const TYPE: f32 = 10.0;
/// How wide a letter is, for a font of size 1.
pub const LETTER: f32 = 0.54;
pub const HEAD: f32 = 28.0;
pub const ROW: f32 = 18.0;
const FOOT: f32 = 6.0;
/// Between two tables below each other.
const GAP: f32 = 22.0;
/// Between two columns of tables, without the lines there.
const AISLE: f32 = 44.0;
/// Between two lines side by side.
const LANE: f32 = 7.0;
const MARGIN: f32 = 24.0;

/// Which columns a table shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Shown {
    None,
    /// Those of primary and foreign keys.
    #[default]
    Keys,
    All,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CardRow {
    pub name: String,
    pub type_name: String,
    pub primary: bool,
    pub foreign: bool,
    pub nullable: bool,
}

impl CardRow {
    pub fn type_words(&self) -> String {
        if self.nullable { format!("{} null", self.type_name) } else { self.type_name.clone() }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Card {
    pub id: i32,
    pub title: String,
    pub rows: Vec<CardRow>,
    /// Columns that are not shown.
    pub hidden: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Card {
    /// The room that the type of a column gets. Its name has the rest.
    pub fn type_room(&self, r: &CardRow) -> f32 {
        long(&r.type_words(), TYPE).min(self.w * 0.38)
    }
}

/// About how wide a text is.
fn long(t: &str, size: f32) -> f32 {
    (t.chars().count() as f32 * size * LETTER).ceil()
}

/// A foreign key.
#[derive(Clone, PartialEq, Debug)]
pub struct Line {
    /// The card that refers to the other one.
    pub from: usize,
    pub to: usize,
    /// `CustomerId = Id`, for each pair of columns.
    pub columns: Vec<(String, String)>,
    /// A row does not need the other table.
    pub optional: bool,
    /// Corners, from `from` to `to`.
    pub points: Vec<(f32, f32)>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Diagram {
    pub cards: Vec<Card>,
    pub lines: Vec<Line>,
    pub width: f32,
    pub height: f32,
}

/// Tables a diagram begins with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tables {
    /// All that refer to others, or are referred to.
    Related,
    All,
    /// One, and those that are so many foreign keys away at most.
    Around(i32, usize),
}

impl Diagram {
    pub fn of(c: &Catalog, tables: Tables, shown: Shown) -> Self {
        let is_table = |id: i32| c.object(id).is_some_and(|o| o.kind == Kind::Table);
        let links: Vec<_> = c.links.iter().filter(|l| is_table(l.from) && is_table(l.to)).collect();
        let wanted: HashSet<i32> = match tables {
            Tables::All => c.objects()[c.of_kind(Kind::Table)].iter().map(|o| o.id).collect(),
            Tables::Related => links.iter().flat_map(|l| [l.from, l.to]).collect(),
            Tables::Around(id, far) => around(id, far, links.iter().map(|l| (l.from, l.to))),
        };
        // In the order of their names, so that the same tables give the same picture.
        let chosen: Vec<_> = c.objects()[c.of_kind(Kind::Table)].iter().filter(|o| wanted.contains(&o.id)).collect();
        let place: HashMap<i32, usize> = chosen.iter().enumerate().map(|(i, o)| (o.id, i)).collect();
        let text = |n: u32| c.texts.list[n as usize].to_string();
        let mut lines: Vec<Line> = vec![];
        let mut foreign: HashSet<(i32, u32)> = HashSet::new();
        for l in links {
            let (Some(from), Some(to)) = (place.get(&l.from), place.get(&l.to)) else { continue };
            foreign.extend(l.pairs.iter().map(|p| (l.from, p.0)));
            let empty = |p: &(u32, u32)| c.columns.of(l.from).iter().any(|k| k.name == p.0 && k.flags & crate::catalog::NULLABLE != 0);
            lines.push(Line {
                from: *from,
                to: *to,
                columns: l.pairs.iter().map(|p| (text(p.0), text(p.1))).collect(),
                optional: l.pairs.iter().any(empty),
                points: vec![],
            });
        }
        let card = |o: &&crate::Object| {
            let all = c.columns.of(o.id);
            let rows: Vec<CardRow> = all
                .iter()
                .zip(c.columns(o.id))
                .map(|(raw, i)| CardRow {
                    name: i.name.into(),
                    type_name: i.type_name.into(),
                    primary: i.primary_key,
                    foreign: foreign.contains(&(o.id, raw.name)),
                    nullable: i.nullable,
                })
                .filter(|r| shown == Shown::All || shown == Shown::Keys && (r.primary || r.foreign))
                .collect();
            let foot = if rows.is_empty() { 0.0 } else { FOOT };
            let title = o.title();
            let w = rows.iter().map(|r| long(&r.name, NAME) + PAD + long(&r.type_words(), TYPE)).fold(long(&title, TITLE), f32::max);
            Card {
                id: o.id,
                title,
                hidden: all.len() - rows.len(),
                x: 0.0,
                y: 0.0,
                w: (w + PAD * 2.0).clamp(NARROWEST, WIDEST),
                h: HEAD + rows.len() as f32 * ROW + foot,
                rows,
            }
        };
        let mut d = Self { cards: chosen.iter().map(card).collect(), lines, width: 0.0, height: 0.0 };
        d.arrange();
        d
    }

    fn arrange(&mut self) {
        let mut groups: Vec<Group> = groups(self.cards.len(), &self.lines).into_iter().map(|g| self.group(g)).collect();
        // The largest first. What stands alone comes last and by name.
        groups.sort_by(|a, b| {
            (b.cards.len() > 1).cmp(&(a.cards.len() > 1)).then(if a.cards.len() > 1 {
                b.height.total_cmp(&a.height)
            } else {
                std::cmp::Ordering::Equal
            })
        });
        let area: f32 = groups.iter().map(|g| (g.width + GAP * 2.0) * (g.height + GAP * 2.0)).sum();
        // About the shape of a screen, and never narrower than the widest.
        let wide = groups.iter().map(|g| g.width).fold((area * 1.6).sqrt(), f32::max);
        let (mut x, mut y, mut tall) = (0.0f32, 0.0f32, 0.0f32);
        for g in groups {
            if x > 0.0 && x + g.width > wide {
                (x, y, tall) = (0.0, y + tall + GAP * 2.0, 0.0);
            }
            for i in &g.cards {
                self.cards[*i].x += MARGIN + x;
                self.cards[*i].y += MARGIN + y;
            }
            for i in &g.lines {
                self.lines[*i].points.iter_mut().for_each(|p| *p = (p.0 + MARGIN + x, p.1 + MARGIN + y));
            }
            self.width = self.width.max(x + g.width + MARGIN * 2.0);
            tall = tall.max(g.height);
            self.height = self.height.max(y + tall + MARGIN * 2.0);
            x += g.width + GAP * 2.0;
        }
    }

    /// Arranges tables that belong together, starting at 0, 0.
    fn group(&mut self, cards: Vec<usize>) -> Group {
        let inside: HashSet<usize> = cards.iter().copied().collect();
        let lines: Vec<usize> = (0..self.lines.len()).filter(|i| inside.contains(&self.lines[*i].from)).collect();
        let pairs: Vec<(usize, usize)> = lines.iter().map(|i| (self.lines[*i].from, self.lines[*i].to)).filter(|(f, t)| f != t).collect();
        let columns = columns(&cards, &pairs);
        let mut near: HashMap<usize, Vec<usize>> = HashMap::new();
        for (f, t) in &pairs {
            near.entry(*f).or_default().push(*t);
            near.entry(*t).or_default().push(*f);
        }
        let mut columns: Vec<Vec<usize>> = columns;
        for c in &columns {
            let w = c.iter().map(|i| self.cards[*i].w).fold(0.0, f32::max);
            c.iter().for_each(|i| self.cards[*i].w = w);
            stack(&mut self.cards, c, |_| None);
        }
        // Each table goes to the middle of those it belongs to, again and again,
        // from the left and from the right.
        for round in 0..12 {
            let order: Vec<usize> = if round % 2 == 0 { (0..columns.len()).collect() } else { (0..columns.len()).rev().collect() };
            for c in order {
                let middle = |cards: &[Card], i: usize| {
                    let n = near.get(&i)?;
                    Some(n.iter().map(|o| cards[*o].y + cards[*o].h / 2.0).sum::<f32>() / n.len() as f32)
                };
                let want: HashMap<usize, f32> = columns[c].iter().filter_map(|i| Some((*i, middle(&self.cards, *i)?))).collect();
                // The last rounds only move, so that it comes to rest.
                if round < 8 {
                    columns[c].sort_by(|a, b| want.get(a).unwrap_or(&0.0).total_cmp(want.get(b).unwrap_or(&0.0)));
                }
                stack(&mut self.cards, &columns[c], |i| want.get(&i).copied());
            }
        }
        let top = cards.iter().map(|i| self.cards[*i].y).fold(f32::MAX, f32::min);
        cards.iter().for_each(|i| self.cards[*i].y -= top);
        self.route(&columns, &lines);
        let right = |d: &Self| {
            cards
                .iter()
                .map(|i| d.cards[*i].x + d.cards[*i].w)
                .chain(lines.iter().flat_map(|i| d.lines[*i].points.iter().map(|p| p.0)))
                .fold(0.0, f32::max)
        };
        let height = cards.iter().map(|i| self.cards[*i].y + self.cards[*i].h).fold(0.0, f32::max);
        Group { width: right(self), height, cards, lines }
    }

    /// Puts the columns side by side, with room for the lines between them, and
    /// gives every line its corners.
    fn route(&mut self, columns: &[Vec<usize>], lines: &[usize]) {
        let column: HashMap<usize, usize> = columns.iter().enumerate().flat_map(|(n, c)| c.iter().map(move |i| (*i, n))).collect();
        // A line runs up or down in the room on one side of the table it starts at:
        // on the left if it goes to the left, otherwise on the right.
        // Those that end at the same place share a lane: three hundred tables that refer
        // to one would need three hundred otherwise.
        let mut shared: Vec<HashMap<(usize, u32), Vec<usize>>> = vec![HashMap::new(); columns.len() + 1];
        for i in lines {
            let l = &self.lines[*i];
            let (f, t) = (column[&l.from], column[&l.to]);
            let end = (l.to, self.anchor(l, false).to_bits());
            shared[if t < f { f } else { f.max(t) + 1 }].entry(end).or_default().push(*i);
        }
        let mut lanes: Vec<Vec<Vec<usize>>> = shared.into_iter().map(|s| s.into_values().collect()).collect();
        let mut x = 0.0;
        let mut starts = vec![0.0; columns.len() + 1];
        for (n, c) in columns.iter().enumerate() {
            if n > 0 {
                x += AISLE + lanes[n].len() as f32 * LANE;
            }
            starts[n] = x;
            c.iter().for_each(|i| self.cards[*i].x = x);
            x += c.iter().map(|i| self.cards[*i].w).fold(0.0, f32::max);
        }
        starts[columns.len()] = x + AISLE + lanes[columns.len()].len() as f32 * LANE;
        for (n, lane) in lanes.iter_mut().enumerate() {
            // Those that go far up take the lanes on the outside, which crosses less.
            let rise = |i: &usize| self.anchor(&self.lines[*i], false) - self.anchor(&self.lines[*i], true);
            lane.sort_by_cached_key(|all| ((all.iter().map(rise).sum::<f32>() / all.len() as f32 * 16.0) as i64, all[0]));
            let right = starts[n] - AISLE / 2.0;
            for (k, i) in lane.iter().enumerate().flat_map(|(k, all)| all.iter().map(move |i| (k, i))) {
                let l = &self.lines[*i];
                let (f, t) = (&self.cards[l.from], &self.cards[l.to]);
                let (y1, y2) = (self.anchor(l, true), self.anchor(l, false));
                let middle = right - k as f32 * LANE;
                let points = if column[&l.to] < column[&l.from] {
                    vec![(f.x, y1), (middle, y1), (middle, y2), (t.x + t.w, y2)]
                } else {
                    vec![(f.x + f.w, y1), (middle, y1), (middle, y2), (t.x + t.w, y2)]
                };
                self.lines[*i].points = points;
            }
        }
    }

    /// The height at which a line meets a table: at its column if that is shown.
    fn anchor(&self, l: &Line, start: bool) -> f32 {
        let (card, name) = if start {
            (&self.cards[l.from], l.columns.first().map(|p| &p.0))
        } else {
            (&self.cards[l.to], l.columns.first().map(|p| &p.1))
        };
        let row = card.rows.iter().position(|r| Some(&r.name) == name);
        card.y + row.map_or(HEAD / 2.0, |r| HEAD + (r as f32 + 0.5) * ROW)
    }

    /// The card under a point.
    pub fn card_at(&self, x: f32, y: f32) -> Option<usize> {
        self.cards.iter().position(|c| x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + c.h)
    }

    /// The picture for a browser or a document.
    pub fn to_svg(&self) -> String {
        let clean = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        let cut = |t: &str, room: f32, size: f32| {
            let most = (room / (size * LETTER) + 0.01) as usize;
            if t.chars().count() > most { t.chars().take(most.saturating_sub(1)).collect::<String>() + "…" } else { t.into() }
        };
        let mut s = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{0}\" height=\"{1}\" viewBox=\"0 0 {0} {1}\" font-family=\"Segoe UI, sans-serif\" font-size=\"11\">\n<rect width=\"100%\" height=\"100%\" fill=\"#fff\"/>\n",
            self.width, self.height
        );
        for l in &self.lines {
            let points: Vec<String> = l.points.iter().map(|p| format!("{},{}", p.0, p.1)).collect();
            let dash = if l.optional { " stroke-dasharray=\"5 3\"" } else { "" };
            let _ = writeln!(s, "<polyline points=\"{}\" fill=\"none\" stroke=\"#8a94a6\"{dash}/>", points.join(" "));
            if let Some((x, y)) = l.points.last() {
                let _ = writeln!(s, "<circle cx=\"{x}\" cy=\"{y}\" r=\"3.5\" fill=\"#8a94a6\"/>");
            }
        }
        for c in &self.cards {
            let _ = writeln!(
                s,
                "<g transform=\"translate({} {})\"><rect width=\"{}\" height=\"{}\" rx=\"5\" fill=\"#f8fafc\" stroke=\"#64748b\"/><text x=\"{PAD}\" y=\"18\" font-size=\"{TITLE}\" font-weight=\"600\">{}</text>",
                c.x,
                c.y,
                c.w,
                c.h,
                clean(&cut(&c.title, c.w - PAD * 2.0, TITLE))
            );
            for (i, r) in c.rows.iter().enumerate() {
                let y = HEAD + i as f32 * ROW + 12.5;
                let weight = if r.primary { " font-weight=\"600\"" } else { "" };
                let _ = writeln!(
                    s,
                    "<text x=\"{PAD}\" y=\"{y}\"{weight}>{}</text><text x=\"{}\" y=\"{y}\" text-anchor=\"end\" font-size=\"{TYPE}\" fill=\"#64748b\">{}</text>",
                    clean(&cut(&r.name, c.w - PAD * 3.0 - c.type_room(r), NAME)),
                    c.w - PAD,
                    clean(&cut(&r.type_words(), c.type_room(r), TYPE))
                );
            }
            s.push_str("</g>\n");
        }
        s + "</svg>\n"
    }
}

struct Group {
    cards: Vec<usize>,
    lines: Vec<usize>,
    width: f32,
    height: f32,
}

/// Everything that can be reached in so many steps.
fn around(id: i32, far: usize, links: impl Iterator<Item = (i32, i32)>) -> HashSet<i32> {
    let mut near: HashMap<i32, Vec<i32>> = HashMap::new();
    for (a, b) in links {
        near.entry(a).or_default().push(b);
        near.entry(b).or_default().push(a);
    }
    let (mut seen, mut next) = (HashSet::from([id]), VecDeque::from([(id, 0)]));
    while let Some((i, steps)) = next.pop_front() {
        for o in near.get(&i).into_iter().flatten().filter(|_| steps < far) {
            if seen.insert(*o) {
                next.push_back((*o, steps + 1));
            }
        }
    }
    seen
}

/// Cards that are connected, each group in order.
fn groups(count: usize, lines: &[Line]) -> Vec<Vec<usize>> {
    let mut near = vec![vec![]; count];
    for l in lines {
        near[l.from].push(l.to);
        near[l.to].push(l.from);
    }
    let (mut seen, mut out) = (vec![false; count], vec![]);
    for first in 0..count {
        if std::mem::replace(&mut seen[first], true) {
            continue;
        }
        let (mut group, mut next) = (vec![], vec![first]);
        while let Some(i) = next.pop() {
            group.push(i);
            next.extend(near[i].iter().copied().filter(|o| !std::mem::replace(&mut seen[*o], true)));
        }
        group.sort_unstable();
        out.push(group);
    }
    out
}

/// Which column each table stands in: right of everything that it refers to. In a
/// circle, one of the keys has to go the other way.
fn columns(cards: &[usize], pairs: &[(usize, usize)]) -> Vec<Vec<usize>> {
    let mut to: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut from: HashMap<usize, Vec<usize>> = HashMap::new();
    for (f, t) in pairs {
        to.entry(*f).or_default().push(*t);
        from.entry(*t).or_default().push(*f);
    }
    // Depth first, without recursion: a chain can have thousands of tables.
    let mut depth: HashMap<usize, usize> = HashMap::new();
    let mut open: HashSet<usize> = HashSet::new();
    let none = vec![];
    for first in cards {
        let mut path = vec![(*first, 0usize)];
        while let Some((i, n)) = path.last_mut() {
            let (i, targets) = (*i, to.get(&*i).unwrap_or(&none));
            if *n == 0 && (depth.contains_key(&i) || !open.insert(i)) {
                path.pop();
                continue;
            }
            match targets.get(*n) {
                Some(t) => {
                    *n += 1;
                    if !depth.contains_key(t) && !open.contains(t) {
                        path.push((*t, 0));
                    }
                }
                None => {
                    // One that is still open is in a circle with this one.
                    let d = targets.iter().filter_map(|t| depth.get(t)).max().map_or(0, |d| d + 1);
                    depth.insert(i, d);
                    open.remove(&i);
                    path.pop();
                }
            }
        }
    }
    // What refers to nothing stands right beside the first that needs it.
    for i in cards.iter().filter(|i| !to.contains_key(i)) {
        if let Some(d) = from.get(i).and_then(|f| f.iter().map(|f| depth[f]).min()) {
            depth.insert(*i, d.saturating_sub(1));
        }
    }
    let most = cards.iter().map(|i| depth[i]).max().unwrap_or(0);
    let mut out = vec![vec![]; most + 1];
    cards.iter().for_each(|i| out[depth[i]].push(*i));
    out.retain(|c| !c.is_empty());
    out
}

/// Puts cards below each other in this order, each as near as possible to where
/// it wants its middle.
fn stack(cards: &mut [Card], order: &[usize], want: impl Fn(usize) -> Option<f32>) {
    // Where each would like the column to begin. Those who disagree about the
    // order meet in the middle.
    let mut blocks: Vec<(f32, f32, usize)> = vec![];
    let mut above = 0.0;
    for i in order {
        let h = cards[*i].h;
        let w = want(*i).map_or(cards[*i].y, |m| m - h / 2.0) - above;
        blocks.push((w, 1.0, 1));
        above += h + GAP;
        while let [.., a, b] = blocks.as_slice()
            && a.0 > b.0
        {
            let joined = ((a.0 * a.1 + b.0 * b.1) / (a.1 + b.1), a.1 + b.1, a.2 + b.2);
            blocks.truncate(blocks.len() - 2);
            blocks.push(joined);
        }
    }
    let begins = blocks.iter().flat_map(|b| std::iter::repeat_n(b.0, b.2));
    let mut above = 0.0;
    for (i, begin) in order.iter().zip(begins) {
        cards[*i].y = begin + above;
        above += cards[*i].h + GAP;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, Link, NULLABLE, Object, PRIMARY};

    /// Tables `T1` and so on, each with an `Id` and a column for each key.
    fn catalog(count: i32, keys: &[(i32, i32)]) -> Catalog {
        let mut c = Catalog::default();
        for id in 1..=count {
            c.objects.push(Object {
                id,
                schema: "dbo".into(),
                name: format!("T{id:04}").into(),
                kind: Kind::Table,
                parent: 0,
                modified: 0,
            });
        }
        c.index();
        let (id, int) = (c.texts.add("Id"), c.texts.add("int"));
        for t in 1..=count {
            let mut all = vec![Column { name: id, type_name: int, flags: PRIMARY }];
            for (_, to) in keys.iter().filter(|k| k.0 == t) {
                let name = c.texts.add(&format!("T{to}Id"));
                all.push(Column { name, type_name: int, flags: if to % 2 == 0 { NULLABLE } else { 0 } });
                c.links.push(Link { from: t, to: *to, pairs: vec![(name, id)] });
            }
            all.push(Column { name: c.texts.add("Note"), type_name: int, flags: NULLABLE });
            c.columns.add(t, &all);
        }
        c
    }

    /// Nothing lies on anything else, and everything is inside of the picture.
    fn check(d: &Diagram) {
        for (i, a) in d.cards.iter().enumerate() {
            assert!(a.x >= 0.0 && a.y >= 0.0 && a.x + a.w <= d.width && a.y + a.h <= d.height, "{a:?} in {} x {}", d.width, d.height);
            for b in &d.cards[i + 1..] {
                let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y + 0.01 || b.y + b.h <= a.y + 0.01;
                assert!(apart, "{} lies on {}", a.title, b.title);
            }
        }
        for l in &d.lines {
            assert_eq!(l.points.len(), 4);
            assert!(l.points.iter().all(|p| p.0 >= 0.0 && p.1 >= 0.0 && p.0 <= d.width && p.1 <= d.height), "{l:?}");
        }
    }

    #[test]
    fn what_others_refer_to_is_on_the_left() {
        // Lines of orders of customers in countries, and products.
        let c = catalog(6, &[(4, 3), (3, 2), (2, 1), (4, 5)]);
        let d = Diagram::of(&c, Tables::Related, Shown::Keys);
        check(&d);
        assert_eq!((d.cards.len(), d.lines.len()), (5, 4), "T6 stands alone");
        let x: Vec<f32> = d.cards.iter().map(|c| c.x).collect();
        assert!(x[0] < x[1] && x[1] < x[2] && x[2] < x[3], "{x:?}");
        assert_eq!(x[4], x[2], "right beside the one that needs it");
        assert_eq!(d.cards[3].rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Id", "T3Id", "T5Id"]);
        assert_eq!((d.cards[3].hidden, d.cards[3].rows[1].foreign, d.cards[3].rows[0].primary), (1, true, true));
        // It ends at the column that is meant.
        let l = d.lines.iter().find(|l| l.from == 3 && l.to == 2).unwrap();
        assert_eq!(l.points[0], (d.cards[3].x, d.cards[3].y + HEAD + 1.5 * ROW));
        assert_eq!(l.points[3], (d.cards[2].x + d.cards[2].w, d.cards[2].y + HEAD + 0.5 * ROW));
        assert!(!l.optional && d.lines.iter().any(|l| l.to == 1 && l.optional));
        // With all of them there is one more, and all columns.
        let d = Diagram::of(&c, Tables::All, Shown::All);
        check(&d);
        assert_eq!((d.cards.len(), d.cards[3].rows.len()), (6, 4));
        assert_eq!(d.card_at(d.cards[5].x + 5.0, d.cards[5].y + 5.0), Some(5));
        assert_eq!(d.card_at(0.0, 0.0), None);
    }

    #[test]
    fn many_keys_to_one_table_share_a_line() {
        let keys: Vec<(i32, i32)> = (2..=301).map(|i| (i, 1)).collect();
        let d = Diagram::of(&catalog(301, &keys), Tables::Related, Shown::Keys);
        check(&d);
        assert!(d.lines.iter().all(|l| l.points[1].0 == d.lines[0].points[1].0));
        assert!(d.width < 700.0, "{}", d.width);
        // Two keys to different tables keep their own.
        let d = Diagram::of(&catalog(3, &[(3, 1), (3, 2)]), Tables::Related, Shown::Keys);
        assert_ne!(d.lines[0].points[1].0, d.lines[1].points[1].0);
    }

    #[test]
    fn a_card_is_as_wide_as_its_names() {
        let mut c = catalog(3, &[(2, 1), (3, 1)]);
        c.objects[1].name = "StudentAssessmentRegistrationBatteryPart".into();
        let d = Diagram::of(&c, Tables::Related, Shown::Keys);
        check(&d);
        assert_eq!(d.cards[0].w, NARROWEST);
        assert!(d.cards[1].w > NARROWEST && d.cards[1].w <= WIDEST && d.cards[1].w == d.cards[2].w, "the same in a column");
        assert!(d.to_svg().contains("dbo.StudentAssessmentRegistrationBatteryPart<"), "not cut off");
        c.objects[1].name = "A".repeat(128).into();
        let d = Diagram::of(&c, Tables::Related, Shown::Keys);
        assert_eq!(d.cards[1].w, WIDEST);
        assert!(d.to_svg().contains("AAA…<"));
    }

    #[test]
    fn circles_and_keys_to_itself_are_no_problem() {
        let c = catalog(4, &[(1, 1), (1, 2), (2, 3), (3, 1), (4, 1), (4, 1)]);
        for shown in [Shown::None, Shown::Keys, Shown::All] {
            let d = Diagram::of(&c, Tables::Related, shown);
            check(&d);
            assert_eq!((d.cards.len(), d.lines.len()), (4, 6));
        }
        assert_eq!(Diagram::of(&Catalog::default(), Tables::All, Shown::All), Diagram::default());
    }

    #[test]
    fn only_the_neighbours_of_a_table() {
        let c = catalog(6, &[(2, 1), (3, 2), (4, 3), (5, 2)]);
        let names = |far| Diagram::of(&c, Tables::Around(2, far), Shown::None).cards.iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!((names(0), names(1), names(2)), (vec![2], vec![1, 2, 3, 5], vec![1, 2, 3, 4, 5]));
        assert_eq!(Diagram::of(&c, Tables::Around(6, 1), Shown::None).cards.len(), 1);
    }

    #[test]
    fn large_databases_are_quick() {
        // A long chain, a star, and keys all over the place.
        let mut keys: Vec<(i32, i32)> = (2..=2000).map(|i| (i, i - 1)).collect();
        keys.extend((2001..=3000).map(|i| (i, 1)));
        keys.extend((3001..=5000).map(|i| (i, 3001 + (i * 7919) % 1999)));
        let c = catalog(5000, &keys);
        let begun = std::time::Instant::now();
        let d = Diagram::of(&c, Tables::Related, Shown::Keys);
        let took = begun.elapsed();
        assert_eq!(d.cards.len(), 5000);
        assert!(took.as_secs() < 10, "{took:?}");
    }

    /// A design of somebody else, one line for each `table`, `column` and `key`, with tabs.
    #[test]
    #[ignore = "needs TEST_DESIGN, a file"]
    fn a_real_design() {
        let text = std::fs::read_to_string(std::env::var("TEST_DESIGN").unwrap()).unwrap();
        let (mut c, mut tables) = (Catalog::default(), Vec::<Vec<Column>>::new());
        for l in text.lines().map(|l| l.split('\t').collect::<Vec<_>>()) {
            match l[..] {
                ["table", schema, name] => {
                    tables.push(vec![]);
                    let (id, schema, name) = (tables.len() as i32, schema.into(), name.into());
                    c.objects.push(Object { id, schema, name, kind: Kind::Table, parent: 0, modified: 0 });
                }
                ["column", name, type_name, flags] => {
                    let flags = [("p", PRIMARY), ("n", NULLABLE)].iter().find(|f| f.0 == flags).map_or(0, |f| f.1);
                    let (name, type_name) = (c.texts.add(name), c.texts.add(type_name));
                    tables.last_mut().unwrap().push(Column { name, type_name, flags });
                }
                ["key", from, to, pairs] => {
                    let pairs = pairs.split(',').map(|p| p.split_once('=').unwrap());
                    let pairs = pairs.map(|(a, b)| (c.texts.add(a), c.texts.add(b))).collect();
                    c.links.push(Link { from: from.parse().unwrap(), to: to.parse().unwrap(), pairs });
                }
                _ => panic!("{l:?}"),
            }
        }
        tables.iter().enumerate().for_each(|(i, t)| c.columns.add(i as i32 + 1, t));
        c.index();
        let busiest = (1..=tables.len() as i32).max_by_key(|i| c.links.iter().filter(|l| l.from == *i).count()).unwrap();
        for tables in [Tables::Related, Tables::Around(busiest, 1), Tables::Around(busiest, 2)] {
            for shown in [Shown::None, Shown::Keys, Shown::All] {
                let begun = std::time::Instant::now();
                let d = Diagram::of(&c, tables, shown);
                let took = begun.elapsed();
                check(&d);
                let (n, keys) = (d.cards.len(), d.lines.len());
                println!("{tables:?} {shown:?}: {n} tables, {keys} keys, {:.0} x {:.0}, {took:.1?}", d.width, d.height);
                if let Ok(to) = std::env::var("TEST_DESIGN_TO") {
                    std::fs::write(format!("{to}/{tables:?}-{shown:?}.svg"), d.to_svg()).unwrap();
                }
            }
        }
    }

    #[test]
    fn a_picture_for_documents() {
        let mut c = catalog(2, &[(2, 1)]);
        c.objects[0].name = "A<&>\"".into();
        let svg = Diagram::of(&c, Tables::All, Shown::Keys).to_svg();
        assert!(svg.starts_with("<svg ") && svg.trim_end().ends_with("</svg>"));
        assert!(svg.contains("dbo.A&lt;&amp;&gt;&quot;") && svg.matches("<polyline").count() == 1);
        assert_eq!((svg.matches("<g ").count(), svg.matches("</g>").count()), (2, 2));
    }
}
