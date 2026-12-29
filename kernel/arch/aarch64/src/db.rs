//! ParsaOS native relational database (Milestone 27).
//!
//! A compact SQL engine for the accounting-software profile: tables
//! with typed-by-convention text cells, INSERT/SELECT/UPDATE/DELETE,
//! CREATE/DROP TABLE, WHERE with AND/OR and comparison operators,
//! ORDER BY, LIMIT and COUNT(*). Persian/UTF-8 identifiers and
//! strings work everywhere (the lexer is Unicode-aware). Data lives
//! in `Database` and is serialized to a simple escaped TSV format by
//! the shell into `/var/lib/parsadb/<table>.db`, so a `sync` makes it
//! survive reboots via ParsaFS. No_std + alloc, host-testable.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub struct Table {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

pub struct DbOutput {
    pub is_select: bool,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub message: String,
    pub touched: Option<String>,
    pub dropped: Option<String>,
}

pub struct Database {
    tables: BTreeMap<String, Table>,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Num(String),
    Punct(char),
    Op(String),
}

fn key(s: &str) -> String {
    s.to_ascii_lowercase()
}

fn tokenize(sql: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '\'' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        s.push('\'');
                        i += 2;
                        continue;
                    }
                    closed = true;
                    i += 1;
                    break;
                }
                s.push(chars[i]);
                i += 1;
            }
            if !closed {
                return Err("unterminated string literal".into());
            }
            out.push(Tok::Str(s));
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                s.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() {
                return Err("unterminated quoted identifier".into());
            }
            i += 1;
            out.push(Tok::Word(s));
            continue;
        }
        if c.is_ascii_digit()
            || (c == '-' && chars.get(i + 1).map(|x| x.is_ascii_digit()).unwrap_or(false))
        {
            let mut s = String::new();
            s.push(c);
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                s.push(chars[i]);
                i += 1;
            }
            out.push(Tok::Num(s));
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                s.push(chars[i]);
                i += 1;
            }
            out.push(Tok::Word(s));
            continue;
        }
        match c {
            '=' | '<' | '>' | '!' => {
                let next = chars.get(i + 1).copied();
                let two = match (c, next) {
                    ('<', Some('=')) => Some("<="),
                    ('>', Some('=')) => Some(">="),
                    ('<', Some('>')) => Some("<>"),
                    ('!', Some('=')) => Some("!="),
                    _ => None,
                };
                if let Some(op) = two {
                    out.push(Tok::Op(op.to_string()));
                    i += 2;
                } else {
                    out.push(Tok::Op(c.to_string()));
                    i += 1;
                }
            }
            ',' | '(' | ')' | '*' | ';' | '.' => {
                out.push(Tok::Punct(c));
                i += 1;
            }
            _ => return Err(format!("unexpected character '{}'", c)),
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn new(toks: Vec<Tok>) -> Self {
        Parser { toks, pos: 0 }
    }
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }
    fn is_word(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case(kw))
    }
    fn eat_word(&mut self, kw: &str) -> bool {
        if self.is_word(kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_word(&mut self, kw: &str) -> Result<(), String> {
        if self.eat_word(kw) {
            Ok(())
        } else {
            Err(format!("expected {}", kw))
        }
    }
    fn eat_punct(&mut self, c: char) -> bool {
        if matches!(self.peek(), Some(Tok::Punct(x)) if *x == c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_punct(&mut self, c: char) -> Result<(), String> {
        if self.eat_punct(c) {
            Ok(())
        } else {
            Err(format!("expected '{}'", c))
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Word(w)) => Ok(w),
            Some(Tok::Str(s)) => Ok(s),
            _ => Err("expected identifier".into()),
        }
    }
    fn value(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Str(s)) => Ok(s),
            Some(Tok::Num(n)) => Ok(n),
            Some(Tok::Word(w)) if w.eq_ignore_ascii_case("NULL") => Ok(String::new()),
            _ => Err("expected value".into()),
        }
    }
    fn done(&self) -> bool {
        self.pos >= self.toks.len()
            || matches!(self.peek(), Some(Tok::Punct(';')))
    }
}

#[derive(Clone)]
enum Cond {
    Cmp(String, String, String), // col, op, value
    And(Box<Cond>, Box<Cond>),
    Or(Box<Cond>, Box<Cond>),
}

impl Cond {
    fn eval(&self, table: &Table, row: &[String]) -> bool {
        match self {
            Cond::Cmp(col, op, val) => {
                let Some(idx) = col_index(table, col) else { return false };
                let a = &row[idx];
                let ord = cmp_values(a, val);
                match op.as_str() {
                    "=" | "==" => ord == 0,
                    "!=" | "<>" => ord != 0,
                    "<" => ord < 0,
                    "<=" => ord <= 0,
                    ">" => ord > 0,
                    ">=" => ord >= 0,
                    _ => false,
                }
            }
            Cond::And(a, b) => a.eval(table, row) && b.eval(table, row),
            Cond::Or(a, b) => a.eval(table, row) || b.eval(table, row),
        }
    }
}

fn cmp_values(a: &str, b: &str) -> i32 {
    if let (Ok(x), Ok(y)) = (a.parse::<i64>(), b.parse::<i64>()) {
        return if x < y { -1 } else if x > y { 1 } else { 0 };
    }
    match a.cmp(b) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

fn col_index(table: &Table, name: &str) -> Option<usize> {
    let want = key(name);
    table.columns.iter().position(|c| key(c) == want)
}

fn parse_cond(p: &mut Parser) -> Result<Cond, String> {
    let mut left = parse_and(p)?;
    while p.eat_word("OR") {
        let right = parse_and(p)?;
        left = Cond::Or(Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_and(p: &mut Parser) -> Result<Cond, String> {
    let mut left = parse_cmp(p)?;
    while p.eat_word("AND") {
        let right = parse_cmp(p)?;
        left = Cond::And(Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_cmp(p: &mut Parser) -> Result<Cond, String> {
    if p.eat_punct('(') {
        let c = parse_cond(p)?;
        p.expect_punct(')')?;
        return Ok(c);
    }
    let mut col = p.ident()?;
    // allow table.column
    if p.eat_punct('.') {
        col = p.ident()?;
    }
    let op = match p.next() {
        Some(Tok::Op(o)) => o,
        Some(Tok::Punct('=')) => "=".to_string(),
        _ => return Err("expected comparison operator in WHERE".into()),
    };
    if !matches!(op.as_str(), "=" | "==" | "!=" | "<>" | "<" | "<=" | ">" | ">=") {
        return Err(format!("unsupported operator {}", op));
    }
    let val = p.value()?;
    Ok(Cond::Cmp(col, op, val))
}

impl Database {
    pub fn new() -> Self {
        Database { tables: BTreeMap::new() }
    }

    pub fn table_list(&self) -> Vec<(String, usize, usize)> {
        self.tables
            .values()
            .map(|t| (t.name.clone(), t.columns.len(), t.rows.len()))
            .collect()
    }

    pub fn execute(&mut self, sql: &str) -> Result<DbOutput, String> {
        let toks = tokenize(sql)?;
        if toks.is_empty() {
            return Err("empty statement".into());
        }
        let mut p = Parser::new(toks);
        let out = if p.eat_word("CREATE") {
            self.exec_create(&mut p)?
        } else if p.eat_word("INSERT") {
            self.exec_insert(&mut p)?
        } else if p.eat_word("SELECT") {
            self.exec_select(&mut p)?
        } else if p.eat_word("UPDATE") {
            self.exec_update(&mut p)?
        } else if p.eat_word("DELETE") {
            self.exec_delete(&mut p)?
        } else if p.eat_word("DROP") {
            self.exec_drop(&mut p)?
        } else {
            return Err(format!("unsupported statement (expected CREATE/INSERT/SELECT/UPDATE/DELETE/DROP)"));
        };
        if !p.done() {
            return Err("trailing tokens after statement".into());
        }
        Ok(out)
    }

    fn exec_create(&mut self, p: &mut Parser) -> Result<DbOutput, String> {
        p.expect_word("TABLE")?;
        let name = p.ident()?;
        let k = key(&name);
        if self.tables.contains_key(&k) {
            return Err(format!("table {} already exists", name));
        }
        p.expect_punct('(')?;
        let mut columns = Vec::new();
        loop {
            let col = p.ident()?;
            if columns.iter().any(|c: &String| key(c) == key(&col)) {
                return Err(format!("duplicate column {}", col));
            }
            columns.push(col);
            // skip type and constraints until ',' or ')' at depth 0
            let mut depth = 0i32;
            loop {
                match p.peek() {
                    Some(Tok::Punct('(')) => {
                        depth += 1;
                        p.pos += 1;
                    }
                    Some(Tok::Punct(')')) if depth > 0 => {
                        depth -= 1;
                        p.pos += 1;
                    }
                    Some(Tok::Punct(',')) if depth == 0 => {
                        p.pos += 1;
                        break;
                    }
                    Some(Tok::Punct(')')) => {
                        p.pos += 1;
                        break;
                    }
                    None => return Err("unterminated CREATE TABLE".into()),
                    _ => p.pos += 1,
                }
            }
            if p.toks.get(p.pos.wrapping_sub(1)) == Some(&Tok::Punct(')')) {
                break;
            }
        }
        if columns.is_empty() {
            return Err("table needs at least one column".into());
        }
        let display = name.clone();
        self.tables.insert(k.clone(), Table { name, columns, rows: Vec::new() });
        Ok(DbOutput {
            is_select: false,
            columns: Vec::new(),
            rows: Vec::new(),
            message: format!("table {} created", display),
            touched: Some(k),
            dropped: None,
        })
    }

    fn exec_insert(&mut self, p: &mut Parser) -> Result<DbOutput, String> {
        p.expect_word("INTO")?;
        let name = p.ident()?;
        let k = key(&name);
        let Some(table) = self.tables.get(&k) else {
            return Err(format!("no such table: {}", name));
        };
        let mut target_cols: Option<Vec<usize>> = None;
        if p.eat_punct('(') {
            let mut cols = Vec::new();
            loop {
                let c = p.ident()?;
                let idx = col_index(table, &c).ok_or_else(|| format!("no such column: {}", c))?;
                cols.push(idx);
                if !p.eat_punct(',') {
                    break;
                }
            }
            p.expect_punct(')')?;
            target_cols = Some(cols);
        }
        p.expect_word("VALUES")?;
        let mut new_rows = Vec::new();
        loop {
            p.expect_punct('(')?;
            let mut vals = Vec::new();
            loop {
                vals.push(p.value()?);
                if !p.eat_punct(',') {
                    break;
                }
            }
            p.expect_punct(')')?;
            let ncols = table.columns.len();
            let mut row = vec![String::new(); ncols];
            match &target_cols {
                Some(cols) => {
                    if cols.len() != vals.len() {
                        return Err(format!("expected {} values, got {}", cols.len(), vals.len()));
                    }
                    for (i, &ci) in cols.iter().enumerate() {
                        row[ci] = vals[i].clone();
                    }
                }
                None => {
                    if vals.len() != ncols {
                        return Err(format!("expected {} values, got {}", ncols, vals.len()));
                    }
                    row = vals;
                }
            }
            new_rows.push(row);
            if !p.eat_punct(',') {
                break;
            }
        }
        let count = new_rows.len();
        let table = self.tables.get_mut(&k).unwrap();
        table.rows.extend(new_rows);
        Ok(DbOutput {
            is_select: false,
            columns: Vec::new(),
            rows: Vec::new(),
            message: format!("{} row{} inserted into {}", count, if count == 1 { "" } else { "s" }, name),
            touched: Some(k),
            dropped: None,
        })
    }

    fn exec_select(&mut self, p: &mut Parser) -> Result<DbOutput, String> {
        // select list
        enum Item {
            Star,
            Col(String),
            CountStar,
        }
        let mut items = Vec::new();
        if p.eat_punct('*') {
            items.push(Item::Star);
        } else {
            loop {
                if p.is_word("COUNT") {
                    p.pos += 1;
                    p.expect_punct('(')?;
                    p.expect_punct('*')?;
                    p.expect_punct(')')?;
                    items.push(Item::CountStar);
                } else {
                    let mut c = p.ident()?;
                    if p.eat_punct('.') {
                        c = p.ident()?;
                    }
                    items.push(Item::Col(c));
                }
                if !p.eat_punct(',') {
                    break;
                }
            }
        }
        p.expect_word("FROM")?;
        let name = p.ident()?;
        let k = key(&name);
        let Some(table) = self.tables.get(&k) else {
            return Err(format!("no such table: {}", name));
        };
        let mut cond: Option<Cond> = None;
        if p.eat_word("WHERE") {
            cond = Some(parse_cond(p)?);
        }
        let mut order: Option<(usize, bool)> = None;
        if p.eat_word("ORDER") {
            p.expect_word("BY")?;
            let c = p.ident()?;
            let idx = col_index(table, &c).ok_or_else(|| format!("no such column: {}", c))?;
            let desc = p.eat_word("DESC");
            if !desc {
                p.eat_word("ASC");
            }
            order = Some((idx, desc));
        }
        let mut limit: Option<usize> = None;
        if p.eat_word("LIMIT") {
            match p.next() {
                Some(Tok::Num(n)) => {
                    limit = Some(n.parse::<usize>().map_err(|_| "bad LIMIT".to_string())?)
                }
                _ => return Err("LIMIT needs a number".into()),
            }
        }
        if let Some(c) = &cond {
            if let Cond::Cmp(col, _, _) = c {
                if col_index(table, col).is_none() {
                    return Err(format!("no such column: {}", col));
                }
            }
        }
        let mut matched: Vec<&Vec<String>> = table
            .rows
            .iter()
            .filter(|r| cond.as_ref().map(|c| c.eval(table, r)).unwrap_or(true))
            .collect();
        if let Some((idx, desc)) = order {
            matched.sort_by(|a, b| {
                let o = cmp_values(&a[idx], &b[idx]).cmp(&0);
                if desc { o.reverse() } else { o }
            });
        }
        if let Some(n) = limit {
            matched.truncate(n);
        }
        // COUNT(*) collapses to a single cell
        if items.len() == 1 && matches!(items[0], Item::CountStar) {
            return Ok(DbOutput {
                is_select: true,
                columns: vec!["count".to_string()],
                rows: vec![vec![matched.len().to_string()]],
                message: String::new(),
                touched: None,
                dropped: None,
            });
        }
        let mut columns = Vec::new();
        let mut proj: Vec<Option<usize>> = Vec::new(); // None = star
        for it in &items {
            match it {
                Item::Star => proj.push(None),
                Item::Col(c) => {
                    let idx = col_index(table, c).ok_or_else(|| format!("no such column: {}", c))?;
                    columns.push(table.columns[idx].clone());
                    proj.push(Some(idx));
                }
                Item::CountStar => return Err("COUNT(*) cannot be mixed with columns".into()),
            }
        }
        if proj.iter().any(|x| x.is_none()) {
            columns = table.columns.clone();
        }
        let mut rows = Vec::new();
        for r in matched {
            let mut out_row = Vec::new();
            for pi in &proj {
                match pi {
                    None => out_row.extend(r.iter().cloned()),
                    Some(i) => out_row.push(r[*i].clone()),
                }
            }
            rows.push(out_row);
        }
        Ok(DbOutput {
            is_select: true,
            columns,
            rows,
            message: String::new(),
            touched: None,
            dropped: None,
        })
    }

    fn exec_update(&mut self, p: &mut Parser) -> Result<DbOutput, String> {
        let name = p.ident()?;
        let k = key(&name);
        let Some(table) = self.tables.get(&k) else {
            return Err(format!("no such table: {}", name));
        };
        p.expect_word("SET")?;
        let mut sets: Vec<(usize, String)> = Vec::new();
        loop {
            let c = p.ident()?;
            let idx = col_index(table, &c).ok_or_else(|| format!("no such column: {}", c))?;
            if !(p.eat_punct('=') || matches!(p.peek(), Some(Tok::Op(o)) if o == "=")) {
                return Err("expected = in SET".into());
            }
            if matches!(p.peek(), Some(Tok::Op(o)) if o == "=") {
                p.pos += 1;
            }
            let v = p.value()?;
            sets.push((idx, v));
            if !p.eat_punct(',') {
                break;
            }
        }
        let mut cond: Option<Cond> = None;
        if p.eat_word("WHERE") {
            cond = Some(parse_cond(p)?);
        }
        let table = self.tables.get_mut(&k).unwrap();
        let tmp = Table { name: table.name.clone(), columns: table.columns.clone(), rows: Vec::new() };
        let mut count = 0usize;
        for row in table.rows.iter_mut() {
            if cond.as_ref().map(|c| c.eval(&tmp, row)).unwrap_or(true) {
                for (idx, v) in &sets {
                    row[*idx] = v.clone();
                }
                count += 1;
            }
        }
        Ok(DbOutput {
            is_select: false,
            columns: Vec::new(),
            rows: Vec::new(),
            message: format!("{} row{} updated in {}", count, if count == 1 { "" } else { "s" }, name),
            touched: Some(k),
            dropped: None,
        })
    }

    fn exec_delete(&mut self, p: &mut Parser) -> Result<DbOutput, String> {
        p.expect_word("FROM")?;
        let name = p.ident()?;
        let k = key(&name);
        if !self.tables.contains_key(&k) {
            return Err(format!("no such table: {}", name));
        }
        let mut cond: Option<Cond> = None;
        if p.eat_word("WHERE") {
            cond = Some(parse_cond(p)?);
        }
        let table = self.tables.get_mut(&k).unwrap();
        let before = table.rows.len();
        if let Some(c) = &cond {
            let cols = table.columns.clone();
            let tmp = Table { name: table.name.clone(), columns: cols, rows: Vec::new() };
            table.rows.retain(|r| !c.eval(&tmp, r));
        } else {
            table.rows.clear();
        }
        let removed = before - table.rows.len();
        Ok(DbOutput {
            is_select: false,
            columns: Vec::new(),
            rows: Vec::new(),
            message: format!("{} row{} deleted from {}", removed, if removed == 1 { "" } else { "s" }, name),
            touched: Some(k),
            dropped: None,
        })
    }

    fn exec_drop(&mut self, p: &mut Parser) -> Result<DbOutput, String> {
        p.expect_word("TABLE")?;
        let name = p.ident()?;
        let k = key(&name);
        if self.tables.remove(&k).is_none() {
            return Err(format!("no such table: {}", name));
        }
        Ok(DbOutput {
            is_select: false,
            columns: Vec::new(),
            rows: Vec::new(),
            message: format!("table {} dropped", name),
            touched: None,
            dropped: Some(k),
        })
    }

    // --- serialization: PARSADB1 escaped TSV ---

    pub fn serialize(&self, table_key: &str) -> Option<Vec<u8>> {
        let t = self.tables.get(table_key)?;
        let mut out = String::from("PARSADB1\n");
        out.push_str("table\t");
        out.push_str(&escape(&t.name));
        out.push('\n');
        out.push_str("cols");
        for c in &t.columns {
            out.push('\t');
            out.push_str(&escape(c));
        }
        out.push('\n');
        for r in &t.rows {
            out.push_str("row");
            for v in r {
                out.push('\t');
                out.push_str(&escape(v));
            }
            out.push('\n');
        }
        Some(out.into_bytes())
    }

    pub fn load(&mut self, bytes: &[u8]) -> Result<(), String> {
        let text = core::str::from_utf8(bytes).map_err(|_| "table file is not UTF-8".to_string())?;
        let mut lines = text.lines();
        if lines.next() != Some("PARSADB1") {
            return Err("bad table file magic".into());
        }
        let name_line = lines.next().ok_or("truncated table file")?;
        let name_fields: Vec<&str> = name_line.split('\t').collect();
        if name_fields.first() != Some(&"table") || name_fields.len() < 2 {
            return Err("bad table header".into());
        }
        let name = unescape(name_fields[1]);
        let cols_line = lines.next().ok_or("missing columns")?;
        let col_fields: Vec<&str> = cols_line.split('\t').collect();
        if col_fields.first() != Some(&"cols") || col_fields.len() < 2 {
            return Err("bad columns line".into());
        }
        let columns: Vec<String> = col_fields[1..].iter().map(|s| unescape(s)).collect();
        let mut rows = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.first() != Some(&"row") || fields.len() != columns.len() + 1 {
                return Err("bad row in table file".into());
            }
            rows.push(fields[1..].iter().map(|s| unescape(s)).collect());
        }
        self.tables.insert(key(&name), Table { name, columns, rows });
        Ok(())
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Split a SQL script into statements on ';' outside string literals.
pub fn split_statements(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if in_str && chars.peek() == Some(&'\'') {
                cur.push(c);
                cur.push(chars.next().unwrap());
                continue;
            }
            in_str = !in_str;
            cur.push(c);
        } else if c == '-' && !in_str && chars.peek() == Some(&'-') {
            while let Some(&n) = chars.peek() {
                if n == '\n' {
                    break;
                }
                chars.next();
            }
        } else if c == ';' && !in_str {
            if !cur.trim().is_empty() {
                out.push(cur.trim().to_string());
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crud_and_persian() {
        let mut db = Database::new();
        db.execute("CREATE TABLE products (id INTEGER, name TEXT, price INT)").unwrap();
        let o = db
            .execute("INSERT INTO products VALUES (1, 'دفتر حساب', 120000), (2, 'خودکار', 2500), (3, 'Pen', 500)")
            .unwrap();
        assert!(o.message.contains("3 rows inserted"));
        let o = db.execute("SELECT name, price FROM products WHERE price >= 2500 ORDER BY price DESC").unwrap();
        assert!(o.is_select);
        assert_eq!(o.columns, vec!["name", "price"]);
        assert_eq!(o.rows[0], vec!["دفتر حساب", "120000"]);
        assert_eq!(o.rows[1], vec!["خودکار", "2500"]);
        let o = db.execute("SELECT COUNT(*) FROM products WHERE price > 1000").unwrap();
        assert_eq!(o.rows, vec![vec!["2".to_string()]]);
        let o = db.execute("UPDATE products SET price = 3000 WHERE name = 'خودکار'").unwrap();
        assert!(o.message.contains("1 row updated"));
        let o = db.execute("SELECT price FROM products WHERE id = 2").unwrap();
        assert_eq!(o.rows, vec![vec!["3000".to_string()]]);
        let o = db.execute("DELETE FROM products WHERE price < 1000").unwrap();
        assert!(o.message.contains("1 row deleted"));
        let o = db.execute("SELECT * FROM products ORDER BY id LIMIT 1").unwrap();
        assert_eq!(o.rows.len(), 1);
        assert_eq!(o.rows[0][1], "دفتر حساب");
    }

    #[test]
    fn errors_and_where_ops() {
        let mut db = Database::new();
        assert!(db.execute("SELECT * FROM nope").is_err());
        db.execute("CREATE TABLE t (a TEXT, b INT)").unwrap();
        assert!(db.execute("CREATE TABLE t (a TEXT)").is_err());
        db.execute("INSERT INTO t VALUES ('x', 10), ('y', 20)").unwrap();
        assert!(db.execute("INSERT INTO t VALUES ('z')").is_err());
        let o = db.execute("SELECT a FROM t WHERE a != 'x' AND b = 20").unwrap();
        assert_eq!(o.rows, vec![vec!["y".to_string()]]);
        let o = db.execute("SELECT a FROM t WHERE a = 'x' OR b > 15").unwrap();
        assert_eq!(o.rows.len(), 2);
        let o = db.execute("SELECT * FROM t WHERE b <> 20").unwrap();
        assert_eq!(o.rows.len(), 1);
        assert!(db.execute("SELECT nope FROM t").is_err());
        assert!(db.execute("BOGUS").is_err());
    }

    #[test]
    fn serialize_roundtrip_escapes() {
        let mut db = Database::new();
        db.execute("CREATE TABLE t (a TEXT, b TEXT)").unwrap();
        db.execute("INSERT INTO t VALUES ('line1\nline2', 'tab\there\\slash'), ('', 'خالی')").unwrap();
        let bytes = db.serialize("t").unwrap();
        let mut db2 = Database::new();
        db2.load(&bytes).unwrap();
        let o = db2.execute("SELECT * FROM t ORDER BY a").unwrap();
        assert_eq!(o.rows.len(), 2);
        assert_eq!(o.rows[0][1], "خالی");
        assert_eq!(o.rows[1][0], "line1\nline2");
        assert_eq!(o.rows[1][1], "tab\there\\slash");
        assert!(db2.load(b"junk").is_err());
    }

    #[test]
    fn statement_splitter() {
        let stmts = split_statements("INSERT INTO t VALUES ('a;b'); SELECT * FROM t;  -- x\n");
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].contains("'a;b'"));
    }
}
