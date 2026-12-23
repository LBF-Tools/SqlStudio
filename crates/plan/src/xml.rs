//! A small XML reader for plans.
//!
//! It keeps what it understood when a file ends too early or has a mistake in
//! it, because half a plan is still worth looking at.

use std::borrow::Cow;

#[derive(Clone, Copy, Debug)]
pub struct Element<'a> {
    pub name: &'a str,
    /// Where its `<` is.
    pub start: usize,
    pub parent: Option<u32>,
    attributes: (u32, u32),
    /// Text directly inside, if there is only text.
    pub text: &'a str,
}

/// All elements in the order they start, so parents come before children.
#[derive(Debug, Default)]
pub struct Document<'a> {
    pub elements: Vec<Element<'a>>,
    attributes: Vec<(&'a str, &'a str)>,
    /// The text stopped in the middle, or something in it is not XML.
    pub broken: bool,
}

impl<'a> Document<'a> {
    /// Reads a whole document.
    pub fn read(src: &'a str) -> Self {
        Self::read_from(src, 0)
    }

    /// Reads the one element that starts at `at`.
    pub fn read_from(src: &'a str, at: usize) -> Self {
        let mut d = Self::default();
        let mut open: Vec<u32> = vec![];
        let mut i = at;
        d.broken = loop {
            let Some(lt) = src[i..].find('<').map(|n| i + n) else { break !open.is_empty() };
            if let Some(top) = open.last() {
                let e = &mut d.elements[*top as usize];
                if e.text.is_empty() {
                    e.text = src[i..lt].trim();
                }
            }
            let rest = &src[lt..];
            let skip = |end: &str| rest.find(end).map(|n| lt + n + end.len());
            let special = if rest.starts_with("<!--") {
                Some(skip("-->"))
            } else if rest.starts_with("<![CDATA[") {
                Some(skip("]]>"))
            } else if rest.starts_with("<?") {
                Some(skip("?>"))
            } else if rest.starts_with("<!") {
                Some(skip(">"))
            } else {
                None
            };
            if let Some(end) = special {
                match end {
                    Some(e) => i = e,
                    None => break true,
                }
                continue;
            }
            if let Some(name) = rest.strip_prefix("</") {
                let Some(gt) = name.find('>') else { break true };
                let name = local(name[..gt].trim());
                // A missing end tag closes with its parent.
                let Some(at) = open.iter().rposition(|o| d.elements[*o as usize].name == name) else { break true };
                open.truncate(at);
                i = lt + 2 + gt + 1;
                if open.is_empty() {
                    break false;
                }
                continue;
            }
            let Some((end, empty)) = d.start_tag(src, lt, open.last().copied()) else { break true };
            i = end;
            if !empty {
                open.push(d.elements.len() as u32 - 1);
            } else if open.is_empty() {
                break false;
            }
        };
        d
    }

    /// Reads `<name a="b">`. Returns where it ends and whether it is `<name/>`.
    fn start_tag(&mut self, src: &'a str, lt: usize, parent: Option<u32>) -> Option<(usize, bool)> {
        let s = src.as_bytes();
        let mut i = lt + 1;
        let name_end = i + src[i..].find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
        let name = local(&src[i..name_end]);
        if name.is_empty() {
            return None;
        }
        let first = self.attributes.len();
        i = name_end;
        let empty = loop {
            i += src[i..].find(|c: char| !c.is_whitespace())?;
            match s[i] {
                b'>' => {
                    i += 1;
                    break false;
                }
                b'/' => {
                    i += 1;
                    if s.get(i) != Some(&b'>') {
                        self.attributes.truncate(first);
                        return None;
                    }
                    i += 1;
                    break true;
                }
                _ => {
                    let mut attribute = || {
                        let eq = i + src[i..].find('=')?;
                        let key = src[i..eq].trim();
                        let open = eq + 1 + src[eq + 1..].find(|c: char| !c.is_whitespace())?;
                        let quote = char::from(s[open]);
                        if quote != '"' && quote != '\'' {
                            return None;
                        }
                        let close = open + 1 + src[open + 1..].find(quote)?;
                        i = close + 1;
                        Some((local(key), &src[open + 1..close]))
                    };
                    match attribute() {
                        Some(a) => self.attributes.push(a),
                        None => {
                            self.attributes.truncate(first);
                            return None;
                        }
                    }
                }
            }
        };
        self.elements.push(Element { name, start: lt, parent, attributes: (first as u32, self.attributes.len() as u32), text: "" });
        Some((i, empty))
    }

    pub fn attributes(&self, e: usize) -> impl Iterator<Item = (&'a str, Cow<'a, str>)> + '_ {
        let (a, b) = self.elements[e].attributes;
        self.attributes[a as usize..b as usize].iter().map(|(k, v)| (*k, unescape(v)))
    }

    pub fn get(&self, e: usize, name: &str) -> Option<Cow<'a, str>> {
        let (a, b) = self.elements[e].attributes;
        self.attributes[a as usize..b as usize].iter().find(|x| x.0 == name).map(|x| unescape(x.1))
    }

    pub fn children(&self, e: usize) -> impl Iterator<Item = usize> + '_ {
        // They come after it, up to the first element that is not below it.
        (e + 1..self.elements.len())
            .take_while(move |i| self.elements[*i].parent.is_some_and(|p| p as usize >= e))
            .filter(move |i| self.elements[*i].parent == Some(e as u32))
    }

    pub fn child(&self, e: usize, name: &str) -> Option<usize> {
        self.children(e).find(|c| self.elements[*c].name == name)
    }
}

/// The name without its namespace.
fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

pub fn unescape(t: &str) -> Cow<'_, str> {
    if !t.contains('&') {
        return Cow::Borrowed(t);
    }
    let mut out = String::with_capacity(t.len());
    let mut rest = t;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let known = rest.find(';').filter(|e| *e < 12).and_then(|e| {
            let name = &rest[1..e];
            let c = match name {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let n = name.strip_prefix('#')?;
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16),
                        None => n.parse(),
                    };
                    char::from_u32(code.ok()?)?
                }
            };
            Some((c, e + 1))
        });
        let (c, used) = known.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[used..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(d: &Document) -> Vec<String> {
        d.elements.iter().map(|e| format!("{}{}", e.parent.map(|p| format!("{p}.")).unwrap_or_default(), e.name)).collect()
    }

    #[test]
    fn reads_elements_and_attributes() {
        let d = Document::read(
            "<?xml version='1.0'?><!-- <x> --><p:a n = '1&lt;2 &#65;&#x42; & &bad;' xmlns=\"u\"><b/><c>hi</c><![CDATA[<z>]]><b k=\"v>\"/></p:a>",
        );
        assert!(!d.broken);
        assert_eq!(names(&d), ["a", "0.b", "0.c", "0.b"]);
        assert_eq!(d.get(0, "n").as_deref(), Some("1<2 AB & &bad;"));
        assert_eq!(d.elements[2].text, "hi");
        assert_eq!(d.get(3, "k").as_deref(), Some("v>"));
        assert_eq!(d.children(0).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(d.child(0, "c"), Some(2));
    }

    #[test]
    fn keeps_what_came_before_a_mistake() {
        for (text, want) in [
            ("<a><b/><c x=\"1", 2),
            ("<a><b></a>", 2),
            ("<a><b/></x>", 2),
            ("<a><b/><c d></a>", 2),
            ("no xml", 0),
            ("", 0),
            ("<", 0),
            ("<a", 0),
            ("<é ü=\"ö\"><ß", 1),
        ] {
            assert_eq!(Document::read(text).elements.len(), want, "{text}");
        }
        assert!(Document::read("<a><b/>").broken);
    }
}
