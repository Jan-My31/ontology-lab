//! 动作表达式：条件与赋值共用一套小语言。
//!
//! 语法：`record.promised_date`、`params.new_date`、`today`、字符串/数字/布尔/null 字面量，
//! 比较 `== != < <= > >=`，逻辑 `&& || !`，算术 `+ - * /`，函数 `today()`、`daysBetween(a, b)`、
//! `len(x)`、`coalesce(a, b, ...)`，以及本体函数库里按 `name(...)` 调用的自定义函数。
//! 成员缺失按 `null` 处理，不报错。

use onto_core::FunctionDef;
use serde_json::{Map, Number, Value};
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct ExprError {
    pub message: String,
    pub position: usize,
}

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}（位置 {}）", self.message, self.position)
    }
}

impl std::error::Error for ExprError {}

#[derive(Debug, Clone, PartialEq)]
pub struct EvalError(pub String);

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for EvalError {}

/// 求值上下文：当前记录、动作参数与「今天」。
pub struct EvalContext<'a> {
    pub record: &'a Map<String, Value>,
    pub params: &'a Map<String, Value>,
    pub today: &'a str,
    /// 本体函数库：表达式里的 `name(...)` 会在这里按 `name` 查找。
    pub functions: &'a [FunctionDef],
}

/// 用户函数最大嵌套层数：静态校验会拦截递归，这里再兜底防运行时爆栈。
const MAX_FUNCTION_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Number(Number),
    Str(String),
    Op(String),
}

fn lex(src: &str) -> Result<Vec<(Token, usize)>, ExprError> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        if c.is_ascii_digit() {
            let mut j = i;
            let mut is_float = false;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '.') {
                if chars[j] == '.' {
                    if is_float {
                        return Err(ExprError {
                            message: "数字里出现多个小数点".into(),
                            position: j,
                        });
                    }
                    is_float = true;
                }
                j += 1;
            }
            let text: String = chars[start..j].iter().collect();
            let number = if is_float {
                text.parse::<f64>()
                    .ok()
                    .and_then(Number::from_f64)
                    .ok_or_else(|| ExprError {
                        message: format!("无法解析数字 {text}"),
                        position: start,
                    })?
            } else {
                text.parse::<i64>()
                    .map(Number::from)
                    .map_err(|_| ExprError {
                        message: format!("无法解析整数 {text}"),
                        position: start,
                    })?
            };
            out.push((Token::Number(number), start));
            i = j;
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            let mut j = i + 1;
            let mut s = String::new();
            let mut closed = false;
            while j < chars.len() {
                let ch = chars[j];
                if ch == '\\' {
                    j += 1;
                    let Some(esc) = chars.get(j) else {
                        break;
                    };
                    match esc {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        other => s.push(*other),
                    }
                } else if ch == quote {
                    closed = true;
                    j += 1;
                    break;
                } else {
                    s.push(ch);
                }
                j += 1;
            }
            if !closed {
                return Err(ExprError {
                    message: "字符串没有闭合".into(),
                    position: start,
                });
            }
            out.push((Token::Str(s), start));
            i = j;
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut j = i;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let text: String = chars[start..j].iter().collect();
            out.push((Token::Ident(text), start));
            i = j;
            continue;
        }
        let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
        if matches!(two.as_str(), "==" | "!=" | "<=" | ">=" | "&&" | "||") {
            out.push((Token::Op(two), start));
            i += 2;
            continue;
        }
        if matches!(
            c,
            '<' | '>' | '+' | '-' | '*' | '/' | '!' | '(' | ')' | ',' | '.'
        ) {
            out.push((Token::Op(c.to_string()), start));
            i += 1;
            continue;
        }
        return Err(ExprError {
            message: format!("无法识别的字符 {c:?}"),
            position: start,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Lit(Value),
    Ident(String),
    Member(Box<Node>, String),
    Call(String, Vec<Node>),
    Not(Box<Node>),
    Neg(Box<Node>),
    Binary(String, Box<Node>, Box<Node>),
}

/// 语法树。
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    root: Node,
}

struct Parser {
    tokens: Vec<(Token, usize)>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos).map(|(t, _)| t)
    }

    fn peek_op(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Token::Op(o)) if o == op)
    }

    fn error(&self, message: impl Into<String>) -> ExprError {
        ExprError {
            message: message.into(),
            position: self
                .tokens
                .get(self.pos)
                .map(|(_, p)| *p)
                .or_else(|| self.tokens.last().map(|(_, p)| *p + 1))
                .unwrap_or(0),
        }
    }

    fn next(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.pos).map(|(t, _)| t.clone());
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn expect_op(&mut self, op: &str) -> Result<(), ExprError> {
        if self.peek_op(op) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(format!("这里需要 {op}")))
        }
    }

    fn parse_binary(&mut self, level: usize) -> Result<Node, ExprError> {
        const LEVELS: [&[&str]; 4] = [
            &["||"],
            &["&&"],
            &["==", "!=", "<", "<=", ">", ">="],
            &["+", "-"],
        ];
        if level >= LEVELS.len() {
            return self.parse_mul();
        }
        let mut left = self.parse_binary(level + 1)?;
        while let Some(Token::Op(op)) = self.peek().cloned() {
            if !LEVELS[level].contains(&op.as_str()) {
                break;
            }
            self.pos += 1;
            let right = self.parse_binary(level + 1)?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<Node, ExprError> {
        let mut left = self.parse_unary()?;
        while let Some(Token::Op(op)) = self.peek().cloned() {
            if op != "*" && op != "/" {
                break;
            }
            self.pos += 1;
            let right = self.parse_unary()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Node, ExprError> {
        if self.peek_op("!") {
            self.pos += 1;
            return Ok(Node::Not(Box::new(self.parse_unary()?)));
        }
        if self.peek_op("-") {
            self.pos += 1;
            return Ok(Node::Neg(Box::new(self.parse_unary()?)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Node, ExprError> {
        match self.next() {
            Some(Token::Number(n)) => Ok(Node::Lit(Value::Number(n))),
            Some(Token::Str(s)) => Ok(Node::Lit(Value::String(s))),
            Some(Token::Ident(name)) => {
                if name == "true" {
                    return Ok(Node::Lit(Value::Bool(true)));
                }
                if name == "false" {
                    return Ok(Node::Lit(Value::Bool(false)));
                }
                if name == "null" {
                    return Ok(Node::Lit(Value::Null));
                }
                if self.peek_op("(") {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !self.peek_op(")") {
                        loop {
                            args.push(self.parse_binary(0)?);
                            if self.peek_op(",") {
                                self.pos += 1;
                                continue;
                            }
                            break;
                        }
                    }
                    self.expect_op(")")?;
                    return Ok(Node::Call(name, args));
                }
                let mut node = Node::Ident(name);
                while self.peek_op(".") {
                    self.pos += 1;
                    match self.next() {
                        Some(Token::Ident(field)) => {
                            node = Node::Member(Box::new(node), field);
                        }
                        _ => return Err(self.error("`.” 后面需要属性名")),
                    }
                }
                Ok(node)
            }
            Some(Token::Op(op)) if op == "(" => {
                let inner = self.parse_binary(0)?;
                self.expect_op(")")?;
                Ok(inner)
            }
            Some(other) => Err(self.error(format!("这里不该出现 {other:?}"))),
            None => Err(self.error("表达式不完整")),
        }
    }
}

/// 解析表达式；空表达式报错。
pub fn parse(src: &str) -> Result<Expr, ExprError> {
    if src.trim().is_empty() {
        return Err(ExprError {
            message: "表达式为空".into(),
            position: 0,
        });
    }
    let tokens = lex(src)?;
    let mut parser = Parser { tokens, pos: 0 };
    let root = parser.parse_binary(0)?;
    if parser.pos < parser.tokens.len() {
        return Err(parser.error("表达式末尾有多余内容"));
    }
    Ok(Expr { root })
}

/// 只检查语法，不解析。
pub fn check_syntax(src: &str) -> Result<(), ExprError> {
    parse(src).map(|_| ())
}

/// 值是否为真：null / false / 0 / 空串 / 空数组 / 空对象为假。
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// 相等：数字按数值比（1 与 1.0 相等），其余按 JSON 结构。
pub fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

/// `daysBetween(from, to)`：`to - from` 的天数，只认 `YYYY-MM-DD` 前缀。
pub fn days_between(from: &str, to: &str) -> Result<i64, EvalError> {
    let a = parse_date(from).ok_or_else(|| EvalError(format!("不是日期：{from}")))?;
    let b = parse_date(to).ok_or_else(|| EvalError(format!("不是日期：{to}")))?;
    Ok(days_from_civil(b) - days_from_civil(a))
}

fn parse_date(s: &str) -> Option<(i64, i64, i64)> {
    let head: String = s.chars().take(10).collect();
    let mut parts = head.split('-');
    let y = parts.next()?.parse().ok()?;
    let m = parts.next()?.parse().ok()?;
    let d = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

/// Howard Hinnant 的 civil→days。
fn days_from_civil((y, m, d): (i64, i64, i64)) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

impl Expr {
    /// 求值。`record` / `params` / `today` / 函数库由上下文提供。
    pub fn eval(&self, ctx: &EvalContext) -> Result<Value, EvalError> {
        eval_node(&self.root, ctx, 0)
    }

    fn eval_at(&self, ctx: &EvalContext, depth: usize) -> Result<Value, EvalError> {
        eval_node(&self.root, ctx, depth)
    }

    /// 表达式中出现的顶层标识符（成员链取根；函数调用名不算），按字典序去重。
    pub fn root_identifiers(&self) -> Vec<String> {
        let mut out = BTreeSet::new();
        collect_roots(&self.root, &mut out);
        out.into_iter().collect()
    }

    /// 表达式中出现的函数调用 `(名字, 实参个数)`，含嵌套调用、按出现顺序。
    pub fn calls(&self) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        collect_calls(&self.root, &mut out);
        out
    }
}

fn collect_roots(node: &Node, out: &mut BTreeSet<String>) {
    match node {
        Node::Lit(_) => {}
        Node::Ident(name) => {
            out.insert(name.clone());
        }
        Node::Member(base, _) => collect_roots(base, out),
        Node::Call(_, args) => {
            for a in args {
                collect_roots(a, out);
            }
        }
        Node::Not(inner) | Node::Neg(inner) => collect_roots(inner, out),
        Node::Binary(_, l, r) => {
            collect_roots(l, out);
            collect_roots(r, out);
        }
    }
}

fn collect_calls(node: &Node, out: &mut Vec<(String, usize)>) {
    match node {
        Node::Call(name, args) => {
            out.push((name.clone(), args.len()));
            for a in args {
                collect_calls(a, out);
            }
        }
        Node::Member(base, _) => collect_calls(base, out),
        Node::Not(inner) | Node::Neg(inner) => collect_calls(inner, out),
        Node::Binary(_, l, r) => {
            collect_calls(l, out);
            collect_calls(r, out);
        }
        Node::Lit(_) | Node::Ident(_) => {}
    }
}

fn eval_node(node: &Node, ctx: &EvalContext, depth: usize) -> Result<Value, EvalError> {
    match node {
        Node::Lit(v) => Ok(v.clone()),
        Node::Ident(name) => match name.as_str() {
            "record" => Ok(Value::Object(ctx.record.clone())),
            "params" => Ok(Value::Object(ctx.params.clone())),
            "today" => Ok(Value::String(ctx.today.to_string())),
            other => Err(EvalError(format!("未知标识符 {other}"))),
        },
        Node::Member(base, field) => {
            let v = eval_node(base, ctx, depth)?;
            Ok(match v {
                Value::Object(map) => map.get(field).cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            })
        }
        Node::Not(inner) => Ok(Value::Bool(!truthy(&eval_node(inner, ctx, depth)?))),
        Node::Neg(inner) => match eval_node(inner, ctx, depth)? {
            Value::Number(n) => {
                let f = n.as_f64().unwrap_or(0.0);
                Ok(number(f - f * 2.0))
            }
            other => Err(EvalError(format!("不能对 {other} 取负"))),
        },
        Node::Call(name, args) => {
            if name == "today" && args.is_empty() {
                return Ok(Value::String(ctx.today.to_string()));
            }
            let vals: Result<Vec<Value>, _> =
                args.iter().map(|a| eval_node(a, ctx, depth)).collect();
            let vals = vals?;
            match name.as_str() {
                "today" | "daysBetween" | "len" | "coalesce" => call_builtin(name, &vals),
                _ => call_user(name, &vals, ctx, depth),
            }
        }
        Node::Binary(op, l, r) => eval_binary(op, l, r, ctx, depth),
    }
}

fn number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9e15 {
        Value::Number(Number::from(f as i64))
    } else {
        Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

fn call_builtin(name: &str, args: &[Value]) -> Result<Value, EvalError> {
    match name {
        "today" => Err(EvalError("today 不需要参数".into())),
        "daysBetween" => {
            if args.len() != 2 {
                return Err(EvalError("daysBetween 需要两个日期参数".into()));
            }
            let from = args[0]
                .as_str()
                .ok_or_else(|| EvalError("daysBetween 的第一个参数不是日期字符串".into()))?;
            let to = args[1]
                .as_str()
                .ok_or_else(|| EvalError("daysBetween 的第二个参数不是日期字符串".into()))?;
            Ok(Value::Number(Number::from(days_between(from, to)?)))
        }
        "len" => {
            if args.len() != 1 {
                return Err(EvalError("len 需要一个参数".into()));
            }
            let n = match &args[0] {
                Value::String(s) => s.chars().count(),
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                Value::Null => 0,
                other => return Err(EvalError(format!("len 不支持 {other}"))),
            };
            Ok(Value::Number(Number::from(n as i64)))
        }
        "coalesce" => Ok(args
            .iter()
            .find(|v| !v.is_null() && !matches!(v, Value::String(s) if s.is_empty()))
            .cloned()
            .unwrap_or(Value::Null)),
        other => Err(EvalError(format!("未知函数 {other}"))),
    }
}

/// 调用本体函数库里的函数：实参已求值，绑定到函数自己的 `params` 后对函数体求值。
/// 函数体看不到调用方的 `record`，只读自己的参数、`today`、内置函数与其他函数。
fn call_user(
    name: &str,
    args: &[Value],
    ctx: &EvalContext,
    depth: usize,
) -> Result<Value, EvalError> {
    if depth >= MAX_FUNCTION_DEPTH {
        return Err(EvalError(format!(
            "函数调用超过 {MAX_FUNCTION_DEPTH} 层（疑似递归）"
        )));
    }
    let Some(f) = ctx.functions.iter().find(|f| f.name == name) else {
        return Err(EvalError(format!("未知函数 {name}")));
    };
    if args.len() != f.params.len() {
        return Err(EvalError(format!(
            "函数 {name} 需要 {} 个参数，收到 {}",
            f.params.len(),
            args.len()
        )));
    }
    let mut bound = Map::new();
    for (p, v) in f.params.iter().zip(args) {
        bound.insert(p.name.clone(), v.clone());
    }
    let body = parse(&f.expression)
        .map_err(|e| EvalError(format!("函数 {name} 的函数体无法解析：{e}")))?;
    let empty = Map::new();
    let inner = EvalContext {
        record: &empty,
        params: &bound,
        today: ctx.today,
        functions: ctx.functions,
    };
    body.eval_at(&inner, depth + 1)
}

fn eval_binary(
    op: &str,
    l: &Node,
    r: &Node,
    ctx: &EvalContext,
    depth: usize,
) -> Result<Value, EvalError> {
    match op {
        "&&" => {
            if !truthy(&eval_node(l, ctx, depth)?) {
                return Ok(Value::Bool(false));
            }
            Ok(Value::Bool(truthy(&eval_node(r, ctx, depth)?)))
        }
        "||" => {
            if truthy(&eval_node(l, ctx, depth)?) {
                return Ok(Value::Bool(true));
            }
            Ok(Value::Bool(truthy(&eval_node(r, ctx, depth)?)))
        }
        "==" => Ok(Value::Bool(values_equal(
            &eval_node(l, ctx, depth)?,
            &eval_node(r, ctx, depth)?,
        ))),
        "!=" => Ok(Value::Bool(!values_equal(
            &eval_node(l, ctx, depth)?,
            &eval_node(r, ctx, depth)?,
        ))),
        "<" | "<=" | ">" | ">=" => {
            let a = eval_node(l, ctx, depth)?;
            let b = eval_node(r, ctx, depth)?;
            let ord = compare(&a, &b)?;
            let result = match op {
                "<" => ord.is_lt(),
                "<=" => ord.is_le(),
                ">" => ord.is_gt(),
                _ => ord.is_ge(),
            };
            Ok(Value::Bool(result))
        }
        "+" | "-" | "*" | "/" => {
            let a = eval_node(l, ctx, depth)?;
            let b = eval_node(r, ctx, depth)?;
            if op == "+"
                && let (Value::String(x), _) = (&a, &b)
            {
                return Ok(Value::String(format!("{x}{}", display(&b))));
            }
            let x = a
                .as_f64()
                .ok_or_else(|| EvalError(format!("{op} 需要数字，收到 {a}")))?;
            let y = b
                .as_f64()
                .ok_or_else(|| EvalError(format!("{op} 需要数字，收到 {b}")))?;
            let result = match op {
                "+" => x + y,
                "-" => x - y,
                "*" => x * y,
                _ => {
                    if y == 0.0 {
                        return Err(EvalError("除数为 0".into()));
                    }
                    x / y
                }
            };
            Ok(number(result))
        }
        other => Err(EvalError(format!("未知运算符 {other}"))),
    }
}

fn compare(a: &Value, b: &Value) -> Result<std::cmp::Ordering, EvalError> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .partial_cmp(&y.as_f64())
            .ok_or_else(|| EvalError("数字无法比较".into())),
        (Value::String(x), Value::String(y)) => Ok(x.cmp(y)),
        _ => Err(EvalError(format!("{a} 与 {b} 不能比较大小"))),
    }
}

fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
