//! A small C preprocessor for Wallpaper Engine shaders (Linux build).
//!
//! The Windows build runs D3DPreprocess. Here the GLSL driver has its own preprocessor, but the
//! translator needs the code with every `#if` already resolved (to find declarations, hoist them
//! and match varyings across stages). So this resolves conditionals with the combo values and
//! the object-like `#define`s seen so far, strips comments and joins `\` continuations.
//! `#define`/`#undef` lines are kept for the driver (function-like macros are not expanded here).

use std::collections::{BTreeMap, HashMap};

/// Join line continuations and strip comments (keeping line structure).
fn clean(src: &str) -> String {
    let joined = src.replace("\\\r\n", "").replace("\\\n", "");
    let b: Vec<char> = joined.chars().collect();
    let mut out = String::with_capacity(joined.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == '/' && i + 1 < b.len() && b[i + 1] == '/' {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if b[i] == '/' && i + 1 < b.len() && b[i + 1] == '*' {
            i += 2;
            out.push(' ');
            while i < b.len() && !(b[i] == '*' && i + 1 < b.len() && b[i + 1] == '/') {
                if b[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(i64),
    Ident(String),
    Op(String),
}

fn tokenize(s: &str) -> Result<Vec<Tok>, String> {
    let b: Vec<char> = s.chars().collect();
    let mut t = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '.') {
                i += 1;
            }
            let lit: String = b[st..i].iter().collect();
            let lit = lit.trim_end_matches(['u', 'U', 'l', 'L']);
            let v = if let Some(h) = lit.strip_prefix("0x").or_else(|| lit.strip_prefix("0X")) {
                i64::from_str_radix(h, 16).map_err(|_| format!("bad number {lit}"))?
            } else if let Ok(v) = lit.parse::<i64>() {
                v
            } else {
                // Float literal in an #if: truncate like most preprocessors would reject; be lenient.
                lit.trim_end_matches(['f', 'F'])
                    .parse::<f64>()
                    .map(|f| f as i64)
                    .map_err(|_| format!("bad number {lit}"))?
            };
            t.push(Tok::Num(v));
        } else if c.is_ascii_alphabetic() || c == '_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '_') {
                i += 1;
            }
            t.push(Tok::Ident(b[st..i].iter().collect()));
        } else {
            let two: String = b[i..(i + 2).min(b.len())].iter().collect();
            if ["&&", "||", "==", "!=", "<=", ">=", "<<", ">>"].contains(&two.as_str()) {
                t.push(Tok::Op(two));
                i += 2;
            } else {
                t.push(Tok::Op(c.to_string()));
                i += 1;
            }
        }
    }
    Ok(t)
}

struct Pp {
    /// Object-like macros (name → replacement text). Function-like ones map to None.
    macros: HashMap<String, Option<String>>,
}

impl Pp {
    /// Replace `defined X` and macros; unknown identifiers become 0.
    fn expand(&self, toks: Vec<Tok>, depth: u32) -> Result<Vec<Tok>, String> {
        if depth > 32 {
            return Err("macro expansion too deep".into());
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < toks.len() {
            match &toks[i] {
                Tok::Ident(id) if id == "defined" => {
                    let (name, skip) = match (toks.get(i + 1), toks.get(i + 2), toks.get(i + 3)) {
                        (Some(Tok::Op(p)), Some(Tok::Ident(n)), Some(Tok::Op(q)))
                            if p == "(" && q == ")" =>
                        {
                            (n.clone(), 4)
                        }
                        (Some(Tok::Ident(n)), _, _) => (n.clone(), 2),
                        _ => return Err("bad defined()".into()),
                    };
                    out.push(Tok::Num(self.macros.contains_key(&name) as i64));
                    i += skip;
                }
                Tok::Ident(id) => {
                    match self.macros.get(id) {
                        Some(Some(body)) => {
                            let sub = tokenize(body)?;
                            out.extend(self.expand(sub, depth + 1)?);
                        }
                        _ => out.push(Tok::Num(0)),
                    }
                    i += 1;
                }
                t => {
                    out.push(t.clone());
                    i += 1;
                }
            }
        }
        Ok(out)
    }

    fn eval(&self, expr: &str) -> Result<bool, String> {
        let toks = self.expand(tokenize(expr)?, 0)?;
        let mut p = Parser { t: &toks, i: 0 };
        let v = p.ternary()?;
        if p.i != toks.len() {
            return Err(format!("trailing tokens in #if {expr}"));
        }
        Ok(v != 0)
    }
}

struct Parser<'a> {
    t: &'a [Tok],
    i: usize,
}

impl Parser<'_> {
    fn peek_op(&self) -> Option<&str> {
        match self.t.get(self.i) {
            Some(Tok::Op(o)) => Some(o.as_str()),
            _ => None,
        }
    }
    fn eat(&mut self, op: &str) -> bool {
        if self.peek_op() == Some(op) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn ternary(&mut self) -> Result<i64, String> {
        let c = self.binary(0)?;
        if self.eat("?") {
            let a = self.ternary()?;
            if !self.eat(":") {
                return Err("expected ':'".into());
            }
            let b = self.ternary()?;
            return Ok(if c != 0 { a } else { b });
        }
        Ok(c)
    }
    fn prec(op: &str) -> Option<u8> {
        Some(match op {
            "||" => 1,
            "&&" => 2,
            "|" => 3,
            "^" => 4,
            "&" => 5,
            "==" | "!=" => 6,
            "<" | ">" | "<=" | ">=" => 7,
            "<<" | ">>" => 8,
            "+" | "-" => 9,
            "*" | "/" | "%" => 10,
            _ => return None,
        })
    }
    fn binary(&mut self, min: u8) -> Result<i64, String> {
        let mut l = self.unary()?;
        while let Some(op) = self.peek_op().map(str::to_string) {
            let Some(p) = Self::prec(&op) else { break };
            if p <= min {
                break;
            }
            self.i += 1;
            let r = self.binary(p)?;
            l = match op.as_str() {
                "||" => ((l != 0) || (r != 0)) as i64,
                "&&" => ((l != 0) && (r != 0)) as i64,
                "|" => l | r,
                "^" => l ^ r,
                "&" => l & r,
                "==" => (l == r) as i64,
                "!=" => (l != r) as i64,
                "<" => (l < r) as i64,
                ">" => (l > r) as i64,
                "<=" => (l <= r) as i64,
                ">=" => (l >= r) as i64,
                "<<" => l.wrapping_shl(r as u32),
                ">>" => l.wrapping_shr(r as u32),
                "+" => l.wrapping_add(r),
                "-" => l.wrapping_sub(r),
                "*" => l.wrapping_mul(r),
                "/" => {
                    if r == 0 {
                        return Err("division by zero in #if".into());
                    }
                    l / r
                }
                "%" => {
                    if r == 0 {
                        return Err("division by zero in #if".into());
                    }
                    l % r
                }
                _ => unreachable!(),
            };
        }
        Ok(l)
    }
    fn unary(&mut self) -> Result<i64, String> {
        if self.eat("!") {
            return Ok((self.unary()? == 0) as i64);
        }
        if self.eat("-") {
            return Ok(-self.unary()?);
        }
        if self.eat("+") {
            return self.unary();
        }
        if self.eat("~") {
            return Ok(!self.unary()?);
        }
        if self.eat("(") {
            let v = self.ternary()?;
            if !self.eat(")") {
                return Err("expected ')'".into());
            }
            return Ok(v);
        }
        match self.t.get(self.i) {
            Some(Tok::Num(n)) => {
                self.i += 1;
                Ok(*n)
            }
            t => Err(format!("unexpected {t:?} in #if")),
        }
    }
}

struct Frame {
    /// Some branch of this #if chain was already taken.
    taken: bool,
    /// The current branch is active (and every enclosing one is).
    active: bool,
    parent_active: bool,
}

/// Resolve conditionals. `defines` are the combo values; `GLSL` is defined as 1.
pub fn preprocess(src: &str, defines: &BTreeMap<String, i32>) -> Result<String, String> {
    let mut pp = Pp {
        macros: HashMap::new(),
    };
    pp.macros.insert("GLSL".into(), Some("1".into()));
    for (k, v) in defines {
        pp.macros.insert(k.clone(), Some(v.to_string()));
    }
    let mut out = String::new();
    for (k, v) in defines {
        out.push_str(&format!("#define {k} {v}\n"));
    }
    let mut stack: Vec<Frame> = Vec::new();
    let active = |stack: &Vec<Frame>| stack.last().is_none_or(|f| f.active);
    for (ln, line) in clean(src).lines().enumerate() {
        let t = line.trim_start();
        let Some(dir) = t.strip_prefix('#') else {
            if active(&stack) {
                out.push_str(line);
            }
            out.push('\n');
            continue;
        };
        let dir = dir.trim_start();
        let (kw, rest) = dir
            .split_once(|c: char| c.is_whitespace() || c == '(')
            .map(|(k, _)| (k, dir[k.len()..].trim()))
            .unwrap_or((dir.trim(), ""));
        let err = |e: String| format!("line {}: {e}", ln + 1);
        match kw {
            "if" | "ifdef" | "ifndef" => {
                let pa = active(&stack);
                let cond = if !pa {
                    false
                } else {
                    match kw {
                        "if" => pp.eval(rest).map_err(err)?,
                        "ifdef" => pp
                            .macros
                            .contains_key(rest.split_whitespace().next().unwrap_or("")),
                        _ => !pp
                            .macros
                            .contains_key(rest.split_whitespace().next().unwrap_or("")),
                    }
                };
                stack.push(Frame {
                    taken: cond,
                    active: cond,
                    parent_active: pa,
                });
            }
            "elif" => {
                let f = stack
                    .last_mut()
                    .ok_or_else(|| err("#elif without #if".into()))?;
                if f.taken || !f.parent_active {
                    f.active = false;
                } else {
                    let c = pp.eval(rest).map_err(err)?;
                    let f = stack.last_mut().unwrap();
                    f.active = c;
                    f.taken = c;
                }
            }
            "else" => {
                let f = stack
                    .last_mut()
                    .ok_or_else(|| err("#else without #if".into()))?;
                f.active = f.parent_active && !f.taken;
                f.taken = true;
            }
            "endif" => {
                stack
                    .pop()
                    .ok_or_else(|| err("#endif without #if".into()))?;
            }
            _ if !active(&stack) => {}
            "define" => {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if name.is_empty() {
                    return Err(err("bad #define".into()));
                }
                let after = &rest[name.len()..];
                let body = if after.starts_with('(') {
                    None
                } else {
                    Some(after.trim().to_string())
                };
                pp.macros.insert(name, body);
                out.push_str(&format!("#define {rest}"));
            }
            "undef" => {
                pp.macros.remove(rest.trim());
                out.push_str(&format!("#undef {rest}"));
            }
            "error" => return Err(err(format!("#error {rest}"))),
            // #version/#extension/#pragma/#line/#include(already inlined): dropped.
            _ => {}
        }
        out.push('\n');
    }
    if !stack.is_empty() {
        return Err("unterminated #if".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pp(src: &str, defs: &[(&str, i32)]) -> String {
        let d = defs.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        preprocess(src, &d).unwrap()
    }

    #[test]
    fn conditionals() {
        let src = "#if MODE == 1\nA\n#elif MODE == 2 && defined(X)\nB\n#else\nC\n#endif\n";
        assert!(pp(src, &[("MODE", 1)]).contains("A\n"));
        assert!(pp(src, &[("MODE", 2), ("X", 0)]).contains("B\n"));
        assert!(pp(src, &[("MODE", 2)]).contains("C\n"));
        let o = pp(src, &[("MODE", 3)]);
        assert!(!o.contains("A\n") && !o.contains("B\n") && o.contains("C\n"));
    }

    #[test]
    fn nested_and_defines() {
        let src = "#define K 3 // c\n#ifdef K\n#if K * 2 > 5 ? 1 : 0\nYES /* x */\n#else\nNO\n#endif\n#endif\n#ifndef Z\nZ0\n#endif";
        let o = pp(src, &[]);
        assert!(o.contains("YES") && !o.contains("NO") && o.contains("Z0"));
        assert!(o.contains("#define K 3"));
        assert!(!o.contains("// c"));
    }

    #[test]
    fn inactive_parent_blocks_else() {
        let src = "#if 0\n#if 0\nA\n#else\nB\n#endif\n#endif\nC";
        let o = pp(src, &[]);
        assert!(!o.contains('A') && !o.contains('B') && o.contains('C'));
    }

    #[test]
    fn precedence() {
        let p = Pp {
            macros: HashMap::new(),
        };
        assert!(p.eval("1 + 2 * 3 == 7").unwrap());
        assert!(p.eval("!(1 && 0) || 0").unwrap());
        assert!(p.eval("(1 << 3) == 8").unwrap());
        assert!(!p.eval("UNKNOWN").unwrap());
        assert!(p.eval("10 - 2 - 3 == 5").unwrap());
    }
}
