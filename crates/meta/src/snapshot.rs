//! A catalog on disk, so that names are there at once on the next start.
//!
//! The file is a cache. Anything odd about it means reading the server again.

use crate::catalog::{Catalog, Column, Kind, Link, Object};
use std::io;
use std::path::Path;

/// Changes with the format.
const MAGIC: &[u8; 8] = b"catalog2";

/// Names of servers and databases are not valid file names, so use a hash.
pub(crate) fn file_name(parts: &[&str]) -> String {
    // FNV-1a: the same on every computer and in every version of the app.
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in parts.iter().flat_map(|p| p.to_lowercase().into_bytes().into_iter().chain([0])) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}.names")
}

pub(crate) fn write(path: &Path, c: &Catalog) -> io::Result<()> {
    let mut o = MAGIC.to_vec();
    let number = |o: &mut Vec<u8>, n: u32| o.extend(n.to_le_bytes());
    let text = |o: &mut Vec<u8>, t: &str| {
        o.extend((t.len() as u32).to_le_bytes());
        o.extend(t.as_bytes());
    };
    text(&mut o, &c.identity);
    o.push(c.complete.into());
    number(&mut o, c.objects.len() as u32);
    for x in &c.objects {
        number(&mut o, x.id as u32);
        number(&mut o, x.parent as u32);
        o.push(x.kind as u8);
        o.extend(x.modified.to_le_bytes());
        text(&mut o, &x.schema);
        text(&mut o, &x.name);
        // Types have numbers of their own, which are not those of objects.
        let columns = if x.kind.has_columns() { c.columns.of(x.id) } else { &[] };
        let parameters = if x.kind.has_parameters() { c.parameters.of(x.id) } else { &[] };
        for list in [columns, parameters] {
            number(&mut o, list.len() as u32);
            for column in list {
                number(&mut o, column.name);
                number(&mut o, column.type_name);
                o.push(column.flags);
            }
        }
    }
    number(&mut o, c.links.len() as u32);
    for l in &c.links {
        [l.from as u32, l.to as u32, l.pairs.len() as u32].into_iter().for_each(|n| number(&mut o, n));
        l.pairs.iter().flat_map(|p| [p.0, p.1]).for_each(|n| number(&mut o, n));
    }
    number(&mut o, c.texts.list.len() as u32);
    c.texts.list.iter().for_each(|t| text(&mut o, t));
    o.extend(MAGIC);
    profiles::write_safely(path, &o)
}

pub(crate) fn read(path: &Path) -> Option<Catalog> {
    let bytes = std::fs::read(path).ok()?;
    let mut r = Reader(bytes.strip_prefix(MAGIC)?);
    let mut c = Catalog { identity: r.text()?.into(), complete: r.byte()? != 0, has_columns: true, ..Default::default() };
    for _ in 0..r.number()? {
        let (id, parent) = (r.number()? as i32, r.number()? as i32);
        let kind = *Kind::ALL.get(usize::from(r.byte()?))?;
        let modified = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
        let (schema, name) = (r.text()?.into(), r.text()?.into());
        let mut list = || (0..r.number()?).map(|_| Some(Column { name: r.number()?, type_name: r.number()?, flags: r.byte()? })).collect();
        let (columns, parameters): (Option<Vec<Column>>, Option<Vec<Column>>) = (list(), list());
        if kind.has_columns() {
            c.columns.add(id, &columns?);
        }
        if kind.has_parameters() {
            c.parameters.add(id, &parameters?);
        }
        c.objects.push(Object { id, schema, name, kind, parent, modified });
    }
    for _ in 0..r.number()? {
        let (from, to) = (r.number()? as i32, r.number()? as i32);
        let pairs = (0..r.number()?).map(|_| Some((r.number()?, r.number()?))).collect::<Option<_>>()?;
        c.links.push(Link { from, to, pairs });
    }
    for _ in 0..r.number()? {
        c.texts.add(r.text()?);
    }
    let texts = c.texts.list.len() as u32;
    let sound = r.0 == MAGIC
        && c.columns.all.iter().chain(&c.parameters.all).all(|x| x.name < texts && x.type_name < texts)
        && c.links.iter().flat_map(|l| &l.pairs).all(|p| p.0 < texts && p.1 < texts);
    c.index();
    sound.then_some(c)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn number(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn text(&mut self) -> Option<&'a str> {
        let n = self.number()? as usize;
        std::str::from_utf8(self.take(n)?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comes_back_the_same_or_not_at_all() {
        let mut c = crate::catalog::tests::sample();
        // Reading gives the columns in the order of the objects.
        let old = c.clone();
        crate::server::keep(&mut c, &old, &Default::default());
        let path = std::env::temp_dir().join(format!("snapshot-test-{}.names", std::process::id()));
        write(&path, &c).unwrap();
        assert_eq!(read(&path).unwrap(), c);
        let whole = std::fs::read(&path).unwrap();
        for cut in [0, 7, 8, 40, whole.len() - 1] {
            std::fs::write(&path, &whole[..cut]).unwrap();
            assert_eq!(read(&path), None, "{cut}");
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read(&path), None);
    }

    #[test]
    fn every_database_has_its_own_file() {
        assert_eq!(file_name(&["SRV", "", "Shop"]), file_name(&["srv", "", "shop"]));
        assert_ne!(file_name(&["srv", "a", "b"]), file_name(&["srv", "", "ab"]));
    }
}
