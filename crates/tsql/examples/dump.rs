//! Prints token and statement offsets for `tools/oracle`.
use tsql::{Kind, Token, lex, statements, whole_statements};
fn main() {
    let src = std::fs::read_to_string(std::env::args().nth(1).expect("file")).expect("UTF-8 text");
    let all = lex(&src);
    let mut out = String::new();
    for t in &all {
        out += &format!("T {} {}\n", t.start, t.end);
    }
    let code: Vec<Token> = all.into_iter().filter(|t| t.kind != Kind::Comment).collect();
    for s in statements(&src, &code) {
        out += &format!("S {}\n", code[s.start].start);
    }
    for w in whole_statements(&src) {
        out += &format!("W {} {}\n", w.start, w.end);
    }
    print!("{out}");
}
