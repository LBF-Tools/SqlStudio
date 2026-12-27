//! Lays out JSON and XML for reading. Only white space between tokens changes.

/// Returns the text indented, and the language, if it looks like JSON or XML.
/// Text that turns out to be broken comes back as `None`.
pub fn pretty(text: &str) -> Option<(String, &'static str)> {
    match text.trim_start_matches('\u{feff}').trim_start().as_bytes().first()? {
        b'{' | b'[' => json(text).map(|t| (t, "JSON")),
        b'<' => xml(text).map(|t| (t, "XML")),
        _ => None,
    }
}

const TOO_DEEP: usize = 200;

fn json(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('\u{feff}');
    let b = s.as_bytes();
    let (mut o, mut open, mut i) = (String::with_capacity(s.len() * 2), vec![], 0);
    let line = |o: &mut String, depth: usize| {
        o.push('\n');
        o.extend(std::iter::repeat_n("  ", depth));
    };
    while i < b.len() {
        match b[i] {
            b'"' => {
                let start = i;
                i += 1;
                while *b.get(i)? != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                o.push_str(&s[start..=i]);
            }
            c @ (b'{' | b'[') => {
                o.push(c.into());
                let next = b[i + 1..].iter().position(|c| !c.is_ascii_whitespace())? + i + 1;
                if b[next] == c + 2 {
                    o.push(b[next].into()); // {} and [] stay on one line
                    i = next;
                } else {
                    open.push(c + 2);
                    if open.len() > TOO_DEEP {
                        return None;
                    }
                    line(&mut o, open.len());
                }
            }
            c @ (b'}' | b']') => {
                if open.pop()? != c {
                    return None;
                }
                line(&mut o, open.len());
                o.push(c.into());
            }
            b',' => {
                o.push(',');
                line(&mut o, open.len());
            }
            b':' => o.push_str(": "),
            c if c.is_ascii_whitespace() => {}
            _ => {
                let start = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && !b",:{}[]\"".contains(&b[i]) {
                    i += 1;
                }
                o.push_str(&s[start..i]);
                continue;
            }
        }
        i += 1;
    }
    open.is_empty().then_some(o)
}

fn xml(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('\u{feff}');
    let (mut o, mut depth, mut rest) = (String::with_capacity(s.len() * 2), 0usize, s);
    // An element holding text stays on its line, because white space there counts.
    let mut mixed: Vec<bool> = vec![];
    let mut after_text = false;
    while !rest.is_empty() {
        if !rest.starts_with('<') {
            let end = rest.find('<')?;
            let text = &rest[..end];
            if text.trim().is_empty() && !after_text && !rest[end..].starts_with("</") {
                rest = &rest[end..];
                continue;
            }
            if !text.trim().is_empty() {
                if let Some(m) = mixed.last_mut() {
                    *m = true;
                }
                after_text = true;
            }
            // White space alone before a closing tag is kept only in a leaf.
            if !text.trim().is_empty() || o.ends_with('>') && mixed.last() == Some(&false) && leaf(&o) {
                o.push_str(text);
                after_text = true;
            }
            rest = &rest[end..];
            continue;
        }
        let end = if rest.starts_with("<!--") {
            rest.find("-->")? + 3
        } else if rest.starts_with("<![CDATA[") {
            rest.find("]]>")? + 3
        } else if rest.starts_with("<?") {
            rest.find("?>")? + 2
        } else {
            tag_end(rest)?
        };
        let tag = &rest[..end];
        rest = &rest[end..];
        let inside_text = mixed.last() == Some(&true);
        let new_line = |o: &mut String, depth: usize| {
            if !o.is_empty() {
                o.push('\n');
                o.extend(std::iter::repeat_n("  ", depth));
            }
        };
        if tag.starts_with("<![CDATA[") {
            if let Some(m) = mixed.last_mut() {
                *m = true;
            }
            o.push_str(tag);
            after_text = true;
        } else if tag.starts_with("</") {
            depth = depth.checked_sub(1)?;
            let was_mixed = mixed.pop()?;
            if !was_mixed && !after_text && !leaf(&o) {
                new_line(&mut o, depth);
            }
            o.push_str(tag);
            after_text = false;
        } else {
            if !inside_text {
                new_line(&mut o, depth);
            }
            o.push_str(tag);
            after_text = false;
            if !(tag.ends_with("/>") || tag.starts_with("<!") || tag.starts_with("<?")) {
                depth += 1;
                // Children of an element with text are part of that text.
                mixed.push(inside_text);
                if depth > TOO_DEEP {
                    return None;
                }
            }
        }
    }
    (depth == 0).then_some(o)
}

/// True right after an opening tag.
fn leaf(o: &str) -> bool {
    o.rfind('<').is_some_and(|i| {
        let tag = &o[i..];
        tag.ends_with('>') && !tag.starts_with("</") && !tag.starts_with("<!") && !tag.starts_with("<?") && !tag.ends_with("/>")
    })
}

/// The length of a tag. A `>` inside an attribute value does not end it.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.bytes().enumerate() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (None, b'"' | b'\'') => quote = Some(c),
            (None, b'>') => return Some(i + 1),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_indented_and_unchanged() {
        let (got, kind) = pretty(r#"{"a":[1,2.50,{"b":"x, \"y\": {"}],"c":{},"d":[ ],"e":null}"#).unwrap();
        assert_eq!(kind, "JSON");
        let want = "{\n  \"a\": [\n    1,\n    2.50,\n    {\n      \"b\": \"x, \\\"y\\\": {\"\n    }\n  ],\n  \"c\": {},\n  \"d\": [],\n  \"e\": null\n}";
        assert_eq!(got, want);
    }

    #[test]
    fn xml_keeps_text_where_it_is() {
        let (got, _) = pretty(r#"<r a="1>0"><b>text <i>in</i> line</b><c/><d><e> </e></d><!-- note --></r>"#).unwrap();
        let want = "<r a=\"1>0\">\n  <b>text <i>in</i> line</b>\n  <c/>\n  <d>\n    <e> </e>\n  </d>\n  <!-- note -->\n</r>";
        assert_eq!(got, want);
        assert_eq!(pretty("<a/><b/>").unwrap().0, "<a/>\n<b/>", "FOR XML gives fragments");
        assert_eq!(pretty("<a>\r\n  <b/>\r\n</a>").unwrap().0, "<a>\n  <b/>\n</a>");
    }

    #[test]
    fn broken_text_is_left_alone() {
        for s in ["{\"a\": 1", "[1}", "{\"a", "<a><b></a>x", "<a", "plain", ""] {
            assert_eq!(pretty(s), None, "{s}");
        }
    }
}
